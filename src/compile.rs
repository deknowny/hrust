//! Code generation: typed AST -> register bytecode.

use std::collections::HashMap;

use crate::ast::*;
use crate::bytecode::*;
use crate::check::*;
use crate::diag::{Diag, Pos};
use crate::natives;
use crate::types::{Con, FloatTy, IntTy, Ty};
use crate::vm::NativeFn;

#[derive(Clone, Copy, Debug)]
enum Slot {
    Reg(Reg),
    /// captured by mutable reference: the register holds a `&mut` to the outer slot
    RefCap(Reg),
}

enum PlaceC {
    Local(Reg),
    Ref(Reg),
}

struct LoopCx {
    /// number of drop scopes open when the loop started
    drop_depth: usize,
    label: Option<String>,
    result: Option<Reg>,
    breaks: Vec<usize>,
    continues: Vec<usize>,
    cont_target: Option<usize>,
}

#[derive(Default)]
struct FnState {
    code: Vec<Op>,
    spans: Vec<Pos>,
    next: u32,
    max: u32,
    locals: HashMap<LocalId, Slot>,
    loops: Vec<LoopCx>,
    pos: Pos,
    fuel_at: Option<usize>,
    /// register whose value is discarded (expression statement): skip unit stores into it
    discard: Option<Reg>,
    /// open scopes with registers owning `Rc`/cells, released at scope exit
    drops: Vec<Vec<Reg>>,
    /// the `let` local last registered for drop in each register (drop-order trace)
    drop_lids: HashMap<Reg, LocalId>,
    /// temporary scrutinee of the last `if let` / `while let` condition that owns Rc/cells
    cond_temp: Option<Reg>,
    /// temporaries owning Rc/cells to release after the current instruction group
    temp_drops: Vec<Reg>,
    /// pattern bindings currently take ownership (register them for scope-end drops)
    owning_bind: bool,
}

pub struct Compiler<'a> {
    ck: &'a Checked,
    funcs: Vec<Function>,
    consts: Vec<Constant>,
    fmts: Vec<FmtDesc>,
    types: Vec<Ty>,
    type_ids: HashMap<Ty, u32>,
    natives: Vec<(String, NativeFn)>,
    native_ids: HashMap<String, u32>,
    wrappers: HashMap<String, u32>,
    st: FnState,
    /// monomorphized user types: templates first (same ids), then instances
    adts: Vec<AdtDef>,
    mono_adts: HashMap<(AdtId, Vec<Ty>), u32>,
    /// generic parameters of the function being compiled -> concrete types (checker form)
    subst: HashMap<ParamId, Ty>,
    instances: HashMap<(FnId, Vec<Ty>), u32>,
    work: Vec<(FnId, Vec<Ty>, u32)>,
    /// runtime tags of `dyn` values: (concrete type, holds a `&mut`)
    dyn_tags: Vec<(Ty, bool)>,
    dispatchers: Vec<((TraitId, String), u32)>,
    dispatch_dirty: bool,
    iter_wrappers: HashMap<u32, u32>,
    /// scope-end drops of user locals (non-generic functions, outside closures),
    /// for the cross-check against MIR `StorageDead` order
    drop_trace: Vec<(FnId, LocalId)>,
    cur_fn: Option<FnId>,
    /// `&mut` bindings of lowered `iter_mut` loops whose register holds the
    /// element itself (P3), not a reference to it
    alias: Vec<LocalId>,
    /// nesting of inlined method bodies
    inline_depth: u32,
    /// free functions being inlined (innermost last): never inlined into themselves
    inline_fns: Vec<FnId>,
    /// `return` inside an inlined function: (result register, drop depth at
    /// entry, jumps to the end of the inlined body)
    inline_ret: Vec<(Reg, usize, Vec<usize>)>,
}

type CResult<T> = Result<T, Diag>;

fn prim_of(t: &Ty) -> Option<Prim> {
    Some(match t {
        Ty::Int(i) => i.code() as Prim,
        Ty::Float(FloatTy::F32) => P_F32,
        Ty::Float(FloatTy::F64) => P_F64,
        Ty::Char => P_CHAR,
        Ty::Bool => P_BOOL,
        _ => return None,
    })
}

fn bin_int_op(op: BinOp) -> Option<IntOp> {
    Some(match op {
        BinOp::Add => IntOp::Add,
        BinOp::Sub => IntOp::Sub,
        BinOp::Mul => IntOp::Mul,
        BinOp::Div => IntOp::Div,
        BinOp::Rem => IntOp::Rem,
        BinOp::BitAnd => IntOp::And,
        BinOp::BitOr => IntOp::Or,
        BinOp::BitXor => IntOp::Xor,
        BinOp::Shl => IntOp::Shl,
        BinOp::Shr => IntOp::Shr,
        _ => return None,
    })
}

fn cmp_op(op: BinOp) -> Option<CmpOp> {
    Some(match op {
        BinOp::Eq => CmpOp::Eq,
        BinOp::Ne => CmpOp::Ne,
        BinOp::Lt => CmpOp::Lt,
        BinOp::Le => CmpOp::Le,
        BinOp::Gt => CmpOp::Gt,
        BinOp::Ge => CmpOp::Ge,
        _ => return None,
    })
}

fn jump_target(op: &Op) -> Option<u32> {
    match op {
        Op::Jmp(t)
        | Op::JmpIf(_, t)
        | Op::JmpIfNot(_, t)
        | Op::IterNext(_, _, t)
        | Op::JmpICmpNot(_, _, _, _, t)
        | Op::JmpICmpKNot(_, _, _, _, t)
        | Op::JmpFCmp(_, _, _, _, t)
        | Op::JmpFCmpK(_, _, _, _, t)
        | Op::JmpCCmp(_, _, _, _, t)
        | Op::JmpCCmpK(_, _, _, _, t)
        | Op::JmpLenNot(_, _, _, t) => Some(*t),
        _ => None,
    }
}

fn set_jump_target(op: &mut Op, v: u32) {
    match op {
        Op::Jmp(t)
        | Op::JmpIf(_, t)
        | Op::JmpIfNot(_, t)
        | Op::IterNext(_, _, t)
        | Op::JmpICmpNot(_, _, _, _, t)
        | Op::JmpICmpKNot(_, _, _, _, t)
        | Op::JmpFCmp(_, _, _, _, t)
        | Op::JmpFCmpK(_, _, _, _, t)
        | Op::JmpCCmp(_, _, _, _, t)
        | Op::JmpCCmpK(_, _, _, _, t)
        | Op::JmpLenNot(_, _, _, t) => *t = v,
        _ => {}
    }
}

/// Keep fuel checkpoints only at function entry and loop headers (targets of
/// backward jumps); each charges the instructions up to the next checkpoint.
/// Every cycle in the code passes a loop header, so fuel still bounds execution.
fn fuel_compact(code: Vec<Op>, spans: Vec<Pos>) -> (Vec<Op>, Vec<Pos>) {
    let n = code.len();
    let mut is_loop_head = vec![false; n + 1];
    for (i, op) in code.iter().enumerate() {
        if let Some(t) = jump_target(op) {
            if (t as usize) <= i {
                is_loop_head[t as usize] = true;
            }
        }
    }
    let keep: Vec<bool> = code.iter().enumerate().map(|(i, op)| !matches!(op, Op::Fuel(_)) || i == 0 || is_loop_head[i]).collect();
    // map old index -> new index of the first kept op at or after it
    let mut next = 0u32;
    let mut kept_before = vec![0u32; n + 1];
    for i in 0..n {
        kept_before[i] = next;
        if keep[i] {
            next += 1;
        }
    }
    kept_before[n] = next;
    let map = kept_before;
    let mut out = Vec::with_capacity(next as usize);
    let mut out_spans = Vec::with_capacity(next as usize);
    for i in 0..n {
        if keep[i] {
            let mut op = code[i];
            if let Some(t) = jump_target(&op) {
                set_jump_target(&mut op, map[t as usize]);
            }
            out.push(op);
            out_spans.push(spans[i]);
        }
    }
    // jump threading: a jump to a return is the return itself
    for i in 0..out.len() {
        if let Op::Jmp(t) = out[i] {
            if let Some(Op::Ret(r)) = out.get(t as usize) {
                out[i] = Op::Ret(*r);
            }
        }
    }
    // recount: each checkpoint charges the instructions up to the next one
    let fuel_idx: Vec<usize> = out.iter().enumerate().filter(|(_, o)| matches!(o, Op::Fuel(_))).map(|(i, _)| i).collect();
    for (k, &i) in fuel_idx.iter().enumerate() {
        let end = fuel_idx.get(k + 1).cloned().unwrap_or(out.len());
        out[i] = Op::Fuel((end - i) as u32);
    }
    (out, out_spans)
}

/// Does the pattern bind anything by value (moving out of the scrutinee)?
fn binds_by_value(p: &Pat) -> bool {
    match &p.kind {
        PatKind::Ident { by_ref: ByRef::No, sub, .. } => sub.as_ref().map(|s| binds_by_value(s)).unwrap_or(true),
        PatKind::Ident { sub: Some(s), .. } => binds_by_value(s),
        PatKind::Tuple(ps) | PatKind::Slice(ps) | PatKind::Or(ps) | PatKind::TupleStruct(_, ps) => ps.iter().any(binds_by_value),
        PatKind::Struct(_, fs, _) => fs.iter().any(|f| binds_by_value(&f.1)),
        _ => false,
    }
}

fn has_ref_mut_binding(p: &Pat) -> bool {
    match &p.kind {
        PatKind::Ident { by_ref: ByRef::RefMut, .. } => true,
        PatKind::Ident { sub: Some(s), .. } => has_ref_mut_binding(s),
        PatKind::Tuple(ps) | PatKind::Slice(ps) | PatKind::Or(ps) | PatKind::TupleStruct(_, ps) => ps.iter().any(has_ref_mut_binding),
        PatKind::Struct(_, fs, _) => fs.iter().any(|f| has_ref_mut_binding(&f.1)),
        PatKind::Ref(p, _) => has_ref_mut_binding(p),
        _ => false,
    }
}

/// Where rustc reports an index out of bounds: the whole expression for the
/// built-in index of a slice or array, the bracket for `Vec`'s `Index` impl.
fn index_pos(base: &Ty, expr: Pos, bracket: Pos) -> Pos {
    match base {
        Ty::App(Con::Slice, _) | Ty::Array(..) => expr,
        _ => bracket,
    }
}

impl<'a> Compiler<'a> {
    pub fn new(ck: &'a Checked) -> Compiler<'a> {
        Compiler {
            ck,
            funcs: vec![],
            consts: vec![],
            fmts: vec![],
            types: vec![],
            type_ids: HashMap::new(),
            natives: vec![],
            native_ids: HashMap::new(),
            wrappers: HashMap::new(),
            st: FnState::default(),
            adts: ck.adts.clone(),
            mono_adts: HashMap::new(),
            subst: HashMap::new(),
            instances: HashMap::new(),
            work: vec![],
            dyn_tags: vec![],
            dispatchers: vec![],
            dispatch_dirty: false,
            iter_wrappers: HashMap::new(),
            alias: vec![],
            inline_depth: 0,
            inline_fns: Vec::new(),
            inline_ret: Vec::new(),
            drop_trace: vec![],
            cur_fn: None,
        }
    }

    pub fn compile(self, file: &str) -> CResult<crate::bytecode::Program> {
        self.compile_traced(file).map(|x| x.0)
    }

    /// Compile and return the scope-end drop trace (user locals per function).
    pub fn compile_traced(mut self, file: &str) -> CResult<(crate::bytecode::Program, Vec<(FnId, LocalId)>)> {
        for f in &self.ck.fns {
            self.funcs.push(Function {
                name: f.name.clone(),
                nparams: f.params.len() as u32,
                nregs: 0,
                code: vec![],
                spans: vec![],
                heap_regs: None,
                scalar_params: 0,
                scalar_ret: false,
            });
        }
        for i in 0..self.ck.fns.len() {
            let f = &self.ck.fns[i];
            if f.generics.is_empty() && f.has_body {
                self.compile_fn(i as u32, i as u32, vec![])?;
            }
        }
        loop {
            while let Some((f, args, idx)) = self.work.pop() {
                self.compile_fn(f, idx, args)?;
            }
            if !self.dispatch_dirty {
                break;
            }
            self.dispatch_dirty = false;
            self.build_dispatchers()?;
        }
        let main = self.ck.main;
        let mret = self.ck.fns[main as usize].ret.clone();
        let (main_returns_result, main_err_ty) = match &mret {
            Ty::App(Con::Result, a) => (true, self.tyid(&a[1])),
            _ => (false, 0),
        };
        let trace = std::mem::take(&mut self.drop_trace);
        Ok((
            crate::bytecode::Program {
                funcs: self.funcs,
                consts: self.consts,
                fmts: self.fmts,
                types: self.types,
                natives: self.natives,
                adts: self.adts,
                main,
                main_returns_result,
                main_err_ty,
                file: file.to_string(),
                files: {
                    let mut fs = self.ck.files.clone();
                    if fs.is_empty() {
                        fs.push(file.to_string());
                    } else {
                        fs[0] = file.to_string();
                    }
                    fs
                },
                sources: self.ck.sources.clone(),
            },
            trace,
        ))
    }

    // ------------------------------------------------------------ helpers

    fn tyid(&mut self, t: &Ty) -> u32 {
        if let Some(&i) = self.type_ids.get(t) {
            return i;
        }
        let i = self.types.len() as u32;
        self.types.push(t.clone());
        self.type_ids.insert(t.clone(), i);
        i
    }

    fn nat(&mut self, key: &str, pos: Pos) -> CResult<u32> {
        let lookup_key = if key.starts_with("cast.int:") {
            "cast.int:"
        } else if key.starts_with("host.call:") {
            "host.call:"
        } else if key.starts_with("cast.int_float:") {
            "cast.int_float:"
        } else {
            key
        };
        if let Some(&i) = self.native_ids.get(lookup_key) {
            return Ok(i);
        }
        let f = match natives::lookup(key) {
            Some(f) => f,
            None => return Err(Diag::new("H900", format!("internal: built-in `{}` has no implementation", key), pos)),
        };
        let i = self.natives.len() as u32;
        self.natives.push((lookup_key.to_string(), f));
        self.native_ids.insert(lookup_key.to_string(), i);
        Ok(i)
    }

    fn aux(&mut self, key: &str, aux: &Aux) -> u32 {
        // host functions: the index into `Host::fns`
        if let Some(i) = key.strip_prefix("host.call:") {
            return i.parse().unwrap_or(u32::MAX);
        }
        if let Some(rest) = key.strip_prefix("cast.int:").or_else(|| key.strip_prefix("cast.int_float:")) {
            let mut it = rest.split(':');
            let a: u32 = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
            let b: u32 = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
            return (a << 8) | b;
        }
        match aux {
            Aux::None => 0,
            // `any.cmp` & co. compare by the type (`u64` above `i64::MAX`)
            Aux::Int(i) if key.starts_with("any.") => self.tyid(&Ty::Int(*i)),
            Aux::Int(i) => i.code(),
            Aux::Float(FloatTy::F32) => 0,
            Aux::Float(FloatTy::F64) => 1,
            Aux::Ty(t) => {
                let t = &self.rt(t);
                if key.starts_with("int.") {
                    if let Ty::Int(i) = t {
                        return i.code();
                    }
                }
                if key.starts_with("float.") {
                    if let Ty::Float(f) = t {
                        return if *f == FloatTy::F32 { 0 } else { 1 };
                    }
                }
                self.tyid(t)
            }
        }
    }

    /// Runtime type of a node in the current instance.
    fn ty(&mut self, id: NodeId) -> Ty {
        match self.ck.t.ty.get(&id) {
            Some(t) => {
                let t = t.clone();
                self.rt(&t)
            }
            None => Ty::unit(),
        }
    }

    /// Checker type with the current instance's parameters substituted.
    fn concrete(&self, t: &Ty) -> Ty {
        subst(t, &self.subst)
    }

    /// Runtime type: parameters substituted, generic user types monomorphized.
    fn rt(&mut self, t: &Ty) -> Ty {
        let c = self.concrete(t);
        self.lower(&c)
    }

    fn lower(&mut self, t: &Ty) -> Ty {
        match t {
            Ty::Inst(a, args) => Ty::Adt(self.mono_adt(*a, args)),
            Ty::Dyn(_) | Ty::Param(_) => Ty::Tuple(vec![Ty::unit(), Ty::Int(IntTy::I64)]),
            Ty::Ref(m, i) => Ty::Ref(*m, Box::new(self.lower(i))),
            Ty::Tuple(ts) => Ty::Tuple(ts.iter().map(|x| self.lower(x)).collect()),
            Ty::Array(e, n) => Ty::Array(Box::new(self.lower(e)), *n),
            Ty::App(c, ts) => Ty::App(*c, ts.iter().map(|x| self.lower(x)).collect()),
            Ty::Fn(ps, r) => Ty::Fn(ps.iter().map(|x| self.lower(x)).collect(), Box::new(self.lower(r))),
            _ => t.clone(),
        }
    }

    /// Runtime id of a generic user type instance (concrete checker-form args).
    fn mono_adt(&mut self, a: AdtId, args: &[Ty]) -> u32 {
        let key = (a, args.to_vec());
        if let Some(&id) = self.mono_adts.get(&key) {
            return id;
        }
        let id = self.adts.len() as u32;
        let mut def = self.ck.adts[a as usize].clone();
        def.generics.clear();
        def.display = None;
        def.debug = None;
        def.default_fn = None;
        def.from.clear();
        self.adts.push(def);
        self.mono_adts.insert(key, id);
        let m: HashMap<ParamId, Ty> = self.ck.adts[a as usize].generics.iter().cloned().zip(args.iter().cloned()).collect();
        for vi in 0..self.adts[id as usize].variants.len() {
            for fi in 0..self.adts[id as usize].variants[vi].fields.len() {
                let ft = subst(&self.ck.adts[a as usize].variants[vi].fields[fi].1, &m);
                let lt = self.lower(&ft);
                self.adts[id as usize].variants[vi].fields[fi].1 = lt;
            }
        }
        let inst = Ty::Inst(a, args.to_vec());
        for (tr, meth) in [("Display", "fmt"), ("Default", "default")] {
            if let Some((ii, iargs)) = find_impl(&self.ck.impls, &TraitRef::Std(tr.into()), &inst) {
                if let Some(&f) = self.ck.impls[ii as usize].methods.get(meth) {
                    let fi = self.instance(f, iargs);
                    if tr == "Display" {
                        self.adts[id as usize].display = Some(fi);
                    } else {
                        self.adts[id as usize].default_fn = Some(fi);
                    }
                }
            }
        }
        id
    }

    /// Function index of an instance of `f` (concrete checker-form args).
    fn instance(&mut self, f: FnId, args: Vec<Ty>) -> u32 {
        if self.ck.fns[f as usize].generics.is_empty() {
            return f;
        }
        let key = (f, args.clone());
        if let Some(&i) = self.instances.get(&key) {
            return i;
        }
        let fd = &self.ck.fns[f as usize];
        let i = self.new_func(format!("{}<{}>", fd.name, args.len()), fd.params.len() as u32);
        self.instances.insert(key, i);
        self.work.push((f, args, i));
        i
    }

    /// Function index for a reference to `f` at `node` (generic: the node's instance).
    fn fn_at(&mut self, f: FnId, node: NodeId) -> u32 {
        if self.ck.fns[f as usize].generics.is_empty() {
            return f;
        }
        let args: Vec<Ty> = self.ck.t.inst.get(&node).cloned().unwrap_or_default().iter().map(|t| self.concrete(t)).collect();
        self.instance(f, args)
    }

    /// Resolve trait method `name` of trait `tid` for concrete `self_ty`.
    fn trait_method(&mut self, tid: TraitId, name: &str, self_ty: &Ty, method_args: &[Ty], pos: Pos) -> CResult<u32> {
        let tr = TraitRef::User(tid);
        let st = crate::check::strip_all(self_ty);
        // `impl Tr for &X` and `impl Tr for X` are told apart by the reference
        // on `Self` (rustc); impls see types without references
        let mref = match self_ty {
            Ty::Ref(m, _) => Some(*m),
            _ => None,
        };
        let exact = self.ck.impls.iter().enumerate().find_map(|(i, im)| {
            if im.trait_.as_ref() != Some(&tr) || im.self_ref != mref || matches!(im.self_ty, Ty::Param(_)) {
                return None;
            }
            let mut b = HashMap::new();
            crate::check::match_ty(&im.self_ty, &st, &mut b).then(|| {
                let args = im.generics.iter().map(|g| b.get(g).cloned().unwrap_or_else(Ty::unit)).collect();
                (i as u32, args)
            })
        });
        let found = exact.or_else(|| find_impl(&self.ck.impls, &tr, &st)).or_else(|| {
            // blanket impls `impl<T: ..> Tr for T` match any type
            self.ck.impls.iter().position(|im| im.trait_.as_ref() == Some(&tr) && matches!(im.self_ty, Ty::Param(_))).map(|ii| {
                let args = vec![st.clone()];
                (ii as u32, args)
            })
        });
        let (ii, iargs) = match found {
            Some(x) => x,
            None => return Err(Diag::new("H900", format!("internal: no impl of trait for `{:?}`", st), pos)),
        };
        // `method_args` = the trait's own generic arguments, then the method's
        let ntrait = self.ck.traits[tid as usize].generics.len();
        let own = &method_args[ntrait.min(method_args.len())..];
        if let Some(&f) = self.ck.impls[ii as usize].methods.get(name) {
            let mut args = iargs;
            args.extend(own.iter().cloned());
            return Ok(self.instance(f, args));
        }
        let targs: Vec<Ty> = if method_args.len() >= ntrait {
            method_args[..ntrait].to_vec()
        } else {
            let im = &self.ck.impls[ii as usize];
            let m: HashMap<ParamId, Ty> = im.generics.iter().cloned().zip(iargs.iter().cloned()).collect();
            im.trait_args.iter().map(|t| subst(t, &m)).collect()
        };
        let decl = match self.ck.traits[tid as usize].methods.iter().find(|m| m.name == name) {
            Some(m) => m.fn_id,
            None => return Err(Diag::new("H900", "internal: unknown trait method", pos)),
        };
        // a default method of `impl Tr for &X` sees `Self = &X`
        let self_arg = match (mref, self.ck.impls[ii as usize].self_ref) {
            (Some(m), Some(_)) => Ty::Ref(m, Box::new(st)),
            _ => st,
        };
        let mut args = vec![self_arg];
        args.extend(targs);
        args.extend(own.iter().cloned());
        Ok(self.instance(decl, args))
    }

    /// The operator method recorded on an operator expression.
    fn op_fn(&mut self, e: &Expr) -> CResult<u32> {
        match self.ck.t.res.get(&e.id).cloned() {
            Some(Res::Method { target, .. }) => Ok(self.target_fn(&target, e.id, e.pos)?.unwrap()),
            _ => Err(Diag::new("H900", "internal: unresolved operator", e.pos)),
        }
    }

    /// `IndexMut::index_mut` for the indexed value's type and the index type
    /// (`impl IndexMut<usize>` next to `impl IndexMut<&str>`).
    fn index_mut_fn(&mut self, b: &Expr, i: &Expr, pos: Pos) -> CResult<u32> {
        let bt = self.ck.t.ty.get(&b.id).cloned().unwrap_or_else(Ty::unit);
        let bt = self.concrete(&bt);
        let it = self.ck.t.ty.get(&i.id).cloned().unwrap_or_else(Ty::unit);
        let it = crate::check::strip_all(&self.concrete(&it));
        let tr = TraitRef::Std("IndexMut".into());
        let mut found = None;
        for im in self.ck.impls.iter() {
            if im.trait_.as_ref() != Some(&tr) {
                continue;
            }
            let mut binds = HashMap::new();
            if !crate::check::match_ty(&im.self_ty, &bt, &mut binds) {
                continue;
            }
            let f = match im.methods.get("index_mut") {
                Some(&f) => f,
                None => continue,
            };
            let p1 = self.ck.fns[f as usize].params.get(1).map(crate::check::strip_all);
            let ok = match &p1 {
                Some(p) => crate::check::match_ty(p, &it, &mut binds),
                None => true,
            };
            if ok || found.is_none() {
                let args: Vec<Ty> = im.generics.iter().map(|g| binds.get(g).cloned().unwrap_or_else(Ty::unit)).collect();
                found = Some((f, args));
                if ok {
                    break;
                }
            }
        }
        match found {
            Some((f, args)) => Ok(self.instance(f, args)),
            None => Err(Diag::new("H006", "cannot assign through an index: the type does not implement `IndexMut`", pos)),
        }
    }

    /// Function index of a method call target at `node`.
    fn target_fn(&mut self, target: &MethodTarget, node: NodeId, pos: Pos) -> CResult<Option<u32>> {
        Ok(match target {
            MethodTarget::User(f) => Some(self.fn_at(*f, node)),
            MethodTarget::Trait(tid, name) => {
                let args: Vec<Ty> = self.ck.t.inst.get(&node).cloned().unwrap_or_default().iter().map(|t| self.concrete(t)).collect();
                Some(self.trait_method(*tid, name, &args[0], &args[1..], pos)?)
            }
            MethodTarget::Dyn(tid, name) => Some(self.dispatcher(*tid, name, node)),
            MethodTarget::Native(..) => None,
        })
    }

    fn dispatcher(&mut self, tid: TraitId, name: &str, node: NodeId) -> u32 {
        let key = (tid, name.to_string());
        if let Some((_, f)) = self.dispatchers.iter().find(|d| d.0 == key) {
            return *f;
        }
        let decl = self.ck.traits[tid as usize].methods.iter().find(|m| m.name == name).map(|m| m.fn_id).unwrap_or(0);
        let n = self.ck.fns[decl as usize].params.len() as u32;
        let _ = node;
        let f = self.new_func(format!("<dyn {}::{}>", self.ck.traits[tid as usize].name, name), n);
        self.dispatchers.push((key, f));
        self.dispatch_dirty = true;
        f
    }

    /// (Re)build the bodies of `dyn` dispatchers over all tags known so far.
    fn build_dispatchers(&mut self) -> CResult<()> {
        let ds = self.dispatchers.clone();
        for ((tid, name), f) in ds {
            let decl = self.ck.traits[tid as usize].methods.iter().find(|m| m.name == name).map(|m| m.fn_id).unwrap_or(0);
            let sk = self.ck.fns[decl as usize].self_kind.unwrap_or(SelfKind::Ref);
            let n = self.ck.fns[decl as usize].params.len() as u32;
            let pos = self.ck.traits[tid as usize].pos;
            let tags = self.dyn_tags.clone();
            let mut targets = Vec::new();
            for (k, (src, mut_ref)) in tags.iter().enumerate() {
                let implements = find_impl(&self.ck.impls, &TraitRef::User(tid), src).is_some()
                    || self.ck.impls.iter().any(|im| im.trait_ == Some(TraitRef::User(tid)) && matches!(im.self_ty, Ty::Param(_)));
                if implements {
                    let fi = self.trait_method(tid, &name, src, &[], pos)?;
                    targets.push((k, *mut_ref, fi));
                }
            }
            let saved = self.begin_fn(n, pos);
            let tag = self.alloc();
            self.emit(Op::Field(tag, 0, 1));
            for (k, mut_ref, fi) in targets {
                let j = self.emit(Op::JmpICmpKNot(CmpOp::Eq, IntTy::I64, tag, k as i32, 0));
                let base = self.alloc_n(n.max(1));
                match (sk, mut_ref) {
                    (SelfKind::RefMut, false) => self.emit(Op::RefField(base, 0, 0)),
                    (SelfKind::RefMut, true) => self.emit(Op::Field(base, 0, 0)),
                    (_, false) => self.emit(Op::Field(base, 0, 0)),
                    (_, true) => {
                        self.emit(Op::Field(base, 0, 0));
                        self.emit(Op::Load(base, base))
                    }
                };
                for i in 1..n {
                    self.emit(Op::Move(base + i, i));
                }
                let d = self.alloc();
                self.emit(Op::Call(fi, base, n, d));
                self.emit(Op::Ret(d));
                let l = self.label();
                self.patch(j, l);
            }
            self.emit(Op::Unreachable);
            self.end_fn(f, saved);
        }
        Ok(())
    }

    fn dyn_tag(&mut self, src: Ty, mut_ref: bool) -> u32 {
        if let Some(i) = self.dyn_tags.iter().position(|t| t.0 == src && t.1 == mut_ref) {
            return i as u32;
        }
        self.dyn_tags.push((src, mut_ref));
        self.dispatch_dirty = true;
        self.dyn_tags.len() as u32 - 1
    }

    /// Apply a coercion recorded on node `id` to the value in `dst`.
    fn coerce(&mut self, id: NodeId, dst: Reg, pos: Pos) -> CResult<()> {
        let c = match self.ck.t.coerce.get(&id) {
            Some(c) => c.clone(),
            None => return Ok(()),
        };
        match c {
            Coerce::Dyn { src, mut_ref, .. } => {
                let src = self.concrete(&src);
                let tag = self.dyn_tag(src, mut_ref);
                let b = self.alloc_n(2);
                self.emit(Op::Move(b, dst));
                self.emit(Op::Int(b + 1, tag as i64));
                self.emit(Op::MakeTuple(dst, b, 2));
            }
            Coerce::Iter { src } => {
                let src = self.concrete(&src);
                match &src {
                    Ty::App(Con::Iter, _) => return Ok(()),
                    Ty::App(Con::Range, _) | Ty::App(Con::RangeInclusive, _) => {
                        let rt = self.lower(&src);
                        let kind = self.iter_kind(&rt);
                        self.emit(Op::IntoIter(dst, dst, kind));
                        return Ok(());
                    }
                    // an `IntoIterator` parameter instantiated with a collection
                    Ty::Ref(..) | Ty::Array(..) | Ty::App(..) => {
                        self.emit(Op::IntoIter(dst, dst, 0));
                        return Ok(());
                    }
                    _ => {}
                }
                let (ii, iargs) = match find_impl(&self.ck.impls, &TraitRef::Std("Iterator".into()), &src) {
                    Some(x) => x,
                    None => return Err(Diag::new("H900", "internal: no Iterator impl", pos)),
                };
                let next = self.ck.impls[ii as usize].methods["next"];
                let nf = self.instance(next, iargs);
                let cf = match self.iter_wrappers.get(&nf) {
                    Some(&c) => c,
                    None => {
                        let c = self.new_func("<iterator>".to_string(), 0);
                        let saved = self.begin_fn(0, pos);
                        self.st.next = 1;
                        self.st.max = 1;
                        let r = self.alloc();
                        self.emit(Op::RefLocal(r, 0));
                        let d = self.alloc();
                        self.emit(Op::Call(nf, r, 1, d));
                        self.emit(Op::Ret(d));
                        self.end_fn(c, saved);
                        self.iter_wrappers.insert(nf, c);
                        c
                    }
                };
                let cl = self.alloc();
                self.emit(Op::MakeClosure(cl, cf, dst, 1, 1));
                let id = self.nat("iter.from_fn", pos)?;
                self.emit(Op::Native(id, cl, 1, dst, 0));
            }
        }
        Ok(())
    }

    fn konst(&mut self, v: Constant) -> u32 {
        self.consts.push(v);
        self.consts.len() as u32 - 1
    }

    fn alloc(&mut self) -> Reg {
        let r = self.st.next;
        self.st.next += 1;
        if self.st.next > self.st.max {
            self.st.max = self.st.next;
        }
        r
    }

    fn alloc_n(&mut self, n: u32) -> Reg {
        let r = self.st.next;
        self.st.next += n;
        if self.st.next > self.st.max {
            self.st.max = self.st.next;
        }
        r
    }

    fn unit(&mut self, dst: Reg) {
        if self.st.discard != Some(dst) {
            self.emit(Op::Unit(dst));
        }
    }

    fn emit(&mut self, op: Op) -> usize {
        let p = self.st.pos;
        self.emit_at(op, p)
    }

    fn emit_at(&mut self, op: Op, pos: Pos) -> usize {
        self.st.code.push(op);
        self.st.spans.push(pos.runtime());
        if let Some(f) = self.st.fuel_at {
            if let Op::Fuel(n) = &mut self.st.code[f] {
                *n += 1;
            }
        }
        self.st.code.len() - 1
    }

    /// Start a new basic block (jump target); returns its index.
    fn label(&mut self) -> usize {
        let i = self.st.code.len();
        self.st.code.push(Op::Fuel(1));
        self.st.spans.push(self.st.pos.runtime());
        self.st.fuel_at = Some(i);
        i
    }

    fn patch(&mut self, at: usize, target: usize) {
        let t = target as u32;
        match &mut self.st.code[at] {
            Op::Jmp(x)
            | Op::JmpIf(_, x)
            | Op::JmpIfNot(_, x)
            | Op::IterNext(_, _, x)
            | Op::JmpICmpNot(_, _, _, _, x)
            | Op::JmpICmpKNot(_, _, _, _, x)
            | Op::JmpFCmp(_, _, _, _, x)
            | Op::JmpFCmpK(_, _, _, _, x)
            | Op::JmpCCmp(_, _, _, _, x)
            | Op::JmpCCmpK(_, _, _, _, x)
            | Op::JmpLenNot(_, _, _, x) => *x = t,
            _ => {}
        }
    }

    fn patch_all(&mut self, list: &[usize], target: usize) {
        for &j in list {
            self.patch(j, target);
        }
    }

    fn local_slot(&mut self, lid: LocalId) -> Slot {
        if let Some(s) = self.st.locals.get(&lid) {
            return *s;
        }
        let r = self.alloc();
        self.st.locals.insert(lid, Slot::Reg(r));
        Slot::Reg(r)
    }

    /// Does dropping a value of this type have an observable effect (Rc counts)?
    fn needs_drop(&self, t: &Ty) -> bool {
        fn go(c: &Compiler, t: &Ty, seen: &mut Vec<u32>) -> bool {
            match t {
                Ty::App(Con::Rc | Con::Weak | Con::RefCell | Con::Cell | Con::Sender | Con::Mutex | Con::RwLock | Con::Atomic, _) => true,
                Ty::App(_, a) | Ty::Tuple(a) => a.iter().any(|x| go(c, x, seen)),
                Ty::Array(e, _) => go(c, e, seen),
                // closures may own captured Rc/cells (released only if they do)
                Ty::Fn(..) => true,
                Ty::Adt(id) => {
                    if seen.contains(id) {
                        return false;
                    }
                    seen.push(*id);
                    c.adts[*id as usize].variants.iter().any(|v| v.fields.iter().any(|f| go(c, &f.1, seen)))
                }
                _ => false,
            }
        }
        go(self, t, &mut vec![])
    }

    fn flush_temp_drops(&mut self) {
        for r in std::mem::take(&mut self.st.temp_drops) {
            self.emit(Op::Drop(r));
        }
    }

    /// Release owning registers of all scopes deeper than `depth` (early exits).
    fn emit_drops_to(&mut self, depth: usize, keep: Option<Reg>) {
        let regs: Vec<Reg> = self.st.drops[depth.min(self.st.drops.len())..].iter().flatten().rev().cloned().collect();
        for r in regs {
            if Some(r) != keep {
                self.emit(Op::Drop(r));
            }
        }
    }

    fn is_copy(&self, t: &Ty) -> bool {
        match t {
            Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Char | Ty::Never | Ty::Str => true,
            Ty::Tuple(ts) => ts.iter().all(|x| self.is_copy(x)),
            Ty::Array(e, _) => self.is_copy(e),
            Ty::Adt(a) => self.adts[*a as usize].derives.contains("Copy"),
            Ty::App(Con::Option, a) => self.is_copy(&a[0]),
            Ty::App(Con::Ordering, _) => true,
            Ty::App(Con::Duration | Con::Instant | Con::SystemTime, _) => true,
            Ty::App(Con::Path | Con::OsStr | Con::FileType, _) => true,
            Ty::Fn(..) => true,
            _ => false,
        }
    }

    // ------------------------------------------------------------ functions

    fn begin_fn(&mut self, nparams: u32, pos: Pos) -> FnState {
        let mut st = FnState { next: nparams, max: nparams, pos, ..Default::default() };
        std::mem::swap(&mut self.st, &mut st);
        self.label();
        st
    }

    fn end_fn(&mut self, id: u32, saved: FnState) {
        let st = std::mem::replace(&mut self.st, saved);
        let (code, spans) = fuel_compact(st.code, st.spans);
        let f = &mut self.funcs[id as usize];
        f.code = code;
        f.spans = spans;
        f.nregs = st.max.max(f.nparams) + 1;
        let bound = f.code.iter().map(|o| o.reg_bound()).max().unwrap_or(0);
        if bound > f.nregs {
            f.nregs = bound;
            if std::env::var("HRUST_DEBUG").is_ok() {
                eprintln!("register overflow in {}: {} > {}", f.name, bound, st.max);
            }
        }
    }

    fn compile_fn(&mut self, id: u32, out: u32, args: Vec<Ty>) -> CResult<()> {
        let f = &self.ck.fns[id as usize];
        let np = f.params.len() as u32;
        let new_subst: HashMap<ParamId, Ty> = f.generics.iter().cloned().zip(args).collect();
        let saved_subst = std::mem::replace(&mut self.subst, new_subst);
        // scalar signature: lets `specialize::heap_regs` skip these registers at `Ret`
        let scalar = |t: &Ty| matches!(t, Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Char) || matches!(t, Ty::Tuple(v) if v.is_empty());
        let mut scalar_params = 0u64;
        for (i, t) in f.params.iter().enumerate().take(64) {
            if scalar(&self.concrete(t)) {
                scalar_params |= 1 << i;
            }
        }
        let scalar_ret = scalar(&self.concrete(&f.ret));
        let saved_fn = std::mem::replace(&mut self.cur_fn, if f.generics.is_empty() { Some(id) } else { None });
        let saved = self.begin_fn(np, f.decl.pos);
        let mut pi = 0;
        if f.decl.self_param.is_some() {
            if let Some(&lid) = self.ck.t.binds.get(&(u32::MAX - id)) {
                self.st.locals.insert(lid, Slot::Reg(0));
            }
            pi = 1;
        }
        let pats: Vec<Pat> = f.decl.params.iter().map(|p| p.pat.clone()).collect();
        let mut owned_params = vec![];
        if pi == 1 {
            if let Some(&lid) = self.ck.t.binds.get(&(u32::MAX - id)) {
                let l = &self.ck.t.locals[lid as usize];
                if l.owned && self.needs_drop(&l.ty) {
                    owned_params.push(0);
                }
            }
        }
        for (k, p) in pats.iter().enumerate() {
            self.bind_param(p, (pi + k) as u32)?;
            if let Some(&lid) = self.ck.t.binds.get(&p.id) {
                let l = &self.ck.t.locals[lid as usize];
                if l.owned && self.needs_drop(&l.ty) {
                    owned_params.push((pi + k) as u32);
                }
            }
        }
        self.st.drops = vec![owned_params];
        let body = f.decl.body.clone();
        let dst = self.alloc();
        self.block(&body, dst)?;
        self.emit_drops_to(0, Some(dst));
        self.emit(Op::Ret(dst));
        self.end_fn(out, saved);
        self.funcs[out as usize].scalar_params = scalar_params;
        self.funcs[out as usize].scalar_ret = scalar_ret;
        self.subst = saved_subst;
        self.cur_fn = saved_fn;
        Ok(())
    }

    fn bind_param(&mut self, p: &Pat, reg: Reg) -> CResult<()> {
        if let PatKind::Ident { by_ref: ByRef::No, sub: None, .. } = &p.kind {
            if let Some(&lid) = self.ck.t.binds.get(&p.id) {
                self.st.locals.insert(lid, Slot::Reg(reg));
                return Ok(());
            }
        }
        let mut fail = vec![];
        self.pat(p, reg, &mut fail)?;
        if !fail.is_empty() {
            let l = self.label();
            self.patch_all(&fail, l);
            self.emit(Op::Unreachable);
            let l2 = self.label();
            let _ = l2;
        }
        Ok(())
    }

    // ------------------------------------------------------------ blocks & statements

    fn block(&mut self, b: &Block, dst: Reg) -> CResult<()> {
        let mark = self.st.next;
        self.st.drops.push(vec![]);
        for s in &b.stmts {
            self.stmt(s)?;
        }
        match &b.tail {
            Some(e) => self.expr_move(e, dst)?,
            None => {
                self.unit(dst);
            }
        }
        let scope = self.st.drops.pop().unwrap_or_default();
        for r in scope.into_iter().rev() {
            if r != dst {
                if let (Some(f), Some(&lid)) = (self.cur_fn, self.st.drop_lids.get(&r)) {
                    self.drop_trace.push((f, lid));
                }
                self.emit(Op::Drop(r));
            }
        }
        if dst < mark {
            self.st.next = mark;
        }
        Ok(())
    }

    fn stmt(&mut self, s: &Stmt) -> CResult<()> {
        match s {
            Stmt::Empty => Ok(()),
            Stmt::Expr(e, _) => {
                let mark = self.st.next;
                let t = self.alloc();
                let saved = self.st.discard.replace(t);
                self.expr(e, t)?;
                self.st.discard = saved;
                let et = self.ty(e.id);
                if self.owned_temp(e) || (matches!(e.kind, ExprKind::Struct { .. }) && self.needs_drop(&et)) {
                    self.emit(Op::Drop(t));
                }
                self.st.next = mark;
                Ok(())
            }
            Stmt::Let { pat, init, els, .. } => {
                if let PatKind::Ident { by_ref: ByRef::No, sub: None, .. } = &pat.kind {
                    if !self.ck.t.res.contains_key(&pat.id) {
                        let lid = self.ck.t.binds[&pat.id];
                        let r = self.alloc();
                        match init {
                            Some(e) => self.expr_move(e, r)?,
                            None => {
                                self.emit(Op::Unit(r));
                            }
                        }
                        self.st.locals.insert(lid, Slot::Reg(r));
                        let lt = self.ck.t.locals[lid as usize].ty.clone();
                        if self.needs_drop(&lt) {
                            if let Some(sc) = self.st.drops.last_mut() {
                                sc.push(r);
                            }
                            self.st.drop_lids.insert(r, lid);
                        }
                        return Ok(());
                    }
                }
                let init = match init {
                    Some(i) => i,
                    None => return Ok(()),
                };
                let src = if has_ref_mut_binding(pat) {
                    self.place_ref(init)?
                } else {
                    let t = self.alloc();
                    self.expr_move(init, t)?;
                    t
                };
                let mut fail = vec![];
                self.pat(pat, src, &mut fail)?;
                if !fail.is_empty() {
                    let skip = self.emit(Op::Jmp(0));
                    let l = self.label();
                    self.patch_all(&fail, l);
                    match els {
                        Some(b) => {
                            let t = self.alloc();
                            self.block(b, t)?;
                            self.emit(Op::Unreachable);
                        }
                        None => {
                            self.emit(Op::Unreachable);
                        }
                    }
                    let l2 = self.label();
                    self.patch(skip, l2);
                }
                Ok(())
            }
        }
    }

    // ------------------------------------------------------------ places

    fn place(&mut self, e: &Expr) -> CResult<PlaceC> {
        match &e.kind {
            ExprKind::Path(_) => {
                if let Some(Res::Local(lid)) = self.ck.t.res.get(&e.id) {
                    return Ok(match self.local_slot(*lid) {
                        Slot::Reg(r) => PlaceC::Local(r),
                        Slot::RefCap(r) => PlaceC::Ref(r),
                    });
                }
                let t = self.alloc();
                self.expr(e, t)?;
                let r = self.alloc();
                self.emit(Op::RefLocal(r, t));
                Ok(PlaceC::Ref(r))
            }
            ExprKind::Field(b, name) => {
                let br = self.place_ref(b)?;
                let bt = self.ty(b.id);
                let idx = self.field_index(&bt, name);
                let r = self.alloc();
                self.emit_at(Op::RefField(r, br, idx), e.pos);
                Ok(PlaceC::Ref(r))
            }
            ExprKind::TupleField(b, i) => {
                let br = self.place_ref(b)?;
                let r = self.alloc();
                self.emit_at(Op::RefField(r, br, *i as u32), e.pos);
                Ok(PlaceC::Ref(r))
            }
            ExprKind::Index(b, i, bpos) => {
                let bt = self.ty(b.id);
                if self.ck.t.res.contains_key(&e.id) {
                    // `IndexMut::index_mut(&mut b, i)` returns the place
                    let f = self.index_mut_fn(b, i, e.pos)?;
                    let base = self.alloc_n(2);
                    let br = self.place_ref(b)?;
                    self.emit(Op::Move(base, br));
                    self.expr_move(i, base + 1)?;
                    let r = self.alloc();
                    self.emit_at(Op::Call(f, base, 2, r), *bpos);
                    return Ok(PlaceC::Ref(r));
                }
                if matches!(bt, Ty::App(Con::HashMap, _) | Ty::App(Con::BTreeMap, _)) {
                    return Err(Diag::new("H006", "cannot assign through an index of a map (use `get_mut` or `entry`)", e.pos));
                }
                if matches!(i.kind, ExprKind::Range(..)) && !matches!(bt, Ty::Str | Ty::App(Con::String, _)) {
                    // `v[a..b]` as a place: a reference to that part of the vector
                    let base = self.alloc_n(2);
                    let br = self.place_ref(b)?;
                    self.emit(Op::Move(base, br));
                    self.expr(i, base + 1)?;
                    let r = self.alloc();
                    let id = self.nat("index.slice_mut", *bpos)?;
                    self.emit_at(Op::Native(id, base, 2, r, 0), *bpos);
                    return Ok(PlaceC::Ref(r));
                }
                let br = self.place_ref(b)?;
                let ir = self.expr_tmp(i)?;
                let r = self.alloc();
                self.emit_at(Op::RefIndex(r, br, ir), index_pos(&bt, e.pos, *bpos));
                Ok(PlaceC::Ref(r))
            }
            ExprKind::Unary(UnOp::Deref, inner) if self.alias_path(inner) => match self.local_slot(self.local_of(inner).unwrap()) {
                // `*p` of a lowered `iter_mut` binding: the element is in p's register
                Slot::Reg(r) => Ok(PlaceC::Local(r)),
                Slot::RefCap(r) => Ok(PlaceC::Ref(r)),
            },
            ExprKind::Unary(UnOp::Deref, inner) => {
                // `*call()` where the call returns `&mut T`: the returned reference is the place
                let is_place_expr = matches!(
                    inner.kind,
                    ExprKind::Path(_)
                        | ExprKind::Field(..)
                        | ExprKind::TupleField(..)
                        | ExprKind::Index(..)
                        | ExprKind::Unary(UnOp::Deref, _)
                );
                if !is_place_expr && matches!(self.ck.t.raw_ty.get(&inner.id), Some(Ty::Ref(true, _))) {
                    let t = self.alloc();
                    self.expr(inner, t)?;
                    return Ok(PlaceC::Ref(t));
                }
                match self.place(inner)? {
                    PlaceC::Local(reg) => {
                        let r = self.alloc();
                        self.emit(Op::RefLocal(r, reg));
                        Ok(PlaceC::Ref(r))
                    }
                    PlaceC::Ref(rr) => {
                        // the referenced slot may itself hold a reference (`&mut &mut T`): follow it
                        Ok(PlaceC::Ref(rr))
                    }
                }
            }
            _ => {
                let t = self.alloc();
                self.expr(e, t)?;
                if self.returns_mut_ref(e) {
                    // a call returning `&mut T`: the value is the place
                    return Ok(PlaceC::Ref(t));
                }
                let r = self.alloc();
                self.emit(Op::RefLocal(r, t));
                Ok(PlaceC::Ref(r))
            }
        }
    }

    /// Does `e` call a user function returning `&mut T`?
    fn returns_mut_ref(&self, e: &Expr) -> bool {
        let callee_fn = match (&e.kind, self.ck.t.res.get(&e.id)) {
            (ExprKind::MethodCall { .. }, Some(Res::Method { target: MethodTarget::User(f), .. })) => Some(*f),
            (ExprKind::Call(c, _), _) => match self.ck.t.res.get(&c.id) {
                Some(Res::Fn(f)) => Some(*f),
                _ => None,
            },
            _ => None,
        };
        callee_fn.is_some_and(|f| matches!(self.ck.fns[f as usize].raw_ret, Ty::Ref(true, _)))
    }

    /// A `&mut` receiver from the temporary `t` holding the value of `recv`.
    fn temp_ref(&mut self, recv: &Expr, t: Reg) -> Reg {
        if self.returns_mut_ref(recv) {
            return t;
        }
        let r = self.alloc();
        self.emit(Op::RefLocal(r, t));
        r
    }

    /// Register of a plain (non-captured-by-ref) local.
    fn plain_local(&mut self, e: &Expr) -> Option<Reg> {
        if let ExprKind::Path(_) = &e.kind {
            if let Some(Res::Local(lid)) = self.ck.t.res.get(&e.id) {
                if let Slot::Reg(r) = self.local_slot(*lid) {
                    return Some(r);
                }
            }
        }
        None
    }

    /// `local.field` / `local.0` as (register, field index); the register may hold a reference.
    fn field_of_local(&mut self, e: &Expr) -> Option<(Reg, u32)> {
        let (b, idx) = match &e.kind {
            ExprKind::Field(b, name) => {
                let bt = self.ty(b.id);
                (b, self.field_index(&bt, name))
            }
            ExprKind::TupleField(b, i) => (b, *i as u32),
            _ => return None,
        };
        if let ExprKind::Path(_) = &b.kind {
            if let Some(Res::Local(lid)) = self.ck.t.res.get(&b.id) {
                return Some(match self.local_slot(*lid) {
                    Slot::Reg(r) | Slot::RefCap(r) => (r, idx),
                });
            }
        }
        None
    }

    /// A local of type `&mut T` used where `&mut T` is expected: pass the
    /// reference itself (reborrow) instead of a reference to its slot, so
    /// field access in the callee does not go through two levels.
    /// Receiver register for `CallSwap`: a plain local (holding the value or a
    /// `&mut` reference — the VM looks at what it holds at run time).
    fn swap_src(&mut self, e: &Expr) -> Option<Reg> {
        if !matches!(e.kind, ExprKind::Path(_)) || self.ck.t.coerce.contains_key(&e.id) {
            return None;
        }
        let lid = match self.ck.t.res.get(&e.id) {
            Some(Res::Local(lid)) => *lid,
            _ => return None,
        };
        if let Some(Ty::Ref(false, _)) = self.ck.t.raw_locals.get(lid as usize) {
            return None;
        }
        match self.st.locals.get(&lid) {
            Some(Slot::Reg(r)) => Some(*r),
            _ => None,
        }
    }

    fn reborrow_local(&mut self, e: &Expr) -> Option<Reg> {
        if !matches!(e.kind, ExprKind::Path(_)) || self.ck.t.coerce.contains_key(&e.id) {
            return None;
        }
        let lid = match self.ck.t.res.get(&e.id) {
            Some(Res::Local(lid)) => *lid,
            _ => return None,
        };
        if self.alias.contains(&lid) {
            // the register holds the element, not a reference: take a real one
            return None;
        }
        match self.ck.t.raw_locals.get(lid as usize) {
            Some(Ty::Ref(true, inner)) if !matches!(**inner, Ty::Ref(..)) => {}
            _ => return None,
        }
        match self.st.locals.get(&lid) {
            Some(Slot::Reg(r)) => Some(*r),
            _ => None,
        }
    }

    fn place_ref(&mut self, e: &Expr) -> CResult<Reg> {
        match self.place(e)? {
            PlaceC::Local(reg) => {
                let r = self.alloc();
                self.emit(Op::RefLocal(r, reg));
                Ok(r)
            }
            PlaceC::Ref(r) => Ok(r),
        }
    }

    fn field_index(&self, t: &Ty, name: &str) -> u32 {
        match t {
            Ty::App(Con::Rc, a) => self.field_index(&a[0], name),
            Ty::Adt(a) => self.adts[*a as usize].variants[0].fields.iter().position(|f| f.0 == name).unwrap_or(0) as u32,
            Ty::App(Con::Range, _) | Ty::App(Con::RangeInclusive, _) if name == "end" => 1,
            _ => 0,
        }
    }

    // ------------------------------------------------------------ expressions

    /// Value of `e` in some register (a local's own register when possible).
    fn expr_tmp(&mut self, e: &Expr) -> CResult<Reg> {
        if let (ExprKind::Path(_), false) = (&e.kind, self.ck.t.coerce.contains_key(&e.id)) {
            if let Some(Res::Local(lid)) = self.ck.t.res.get(&e.id) {
                if let Slot::Reg(r) = self.local_slot(*lid) {
                    return Ok(r);
                }
            }
        }
        let t = self.alloc();
        self.expr(e, t)?;
        Ok(t)
    }

    /// Evaluate in a move context: owned non-Copy locals are moved out.
    fn expr_move(&mut self, e: &Expr, dst: Reg) -> CResult<()> {
        if let ExprKind::Path(_) = &e.kind {
            if let Some(&Res::Local(lid)) = self.ck.t.res.get(&e.id) {
                let info = &self.ck.t.locals[lid as usize];
                let (owned, lty) = (info.owned, info.ty.clone());
                let lty = self.rt(&lty);
                let owns = owned && !self.is_copy(&lty);
                if let Slot::Reg(r) = self.local_slot(lid) {
                    // pattern bindings that own Rc/cells (registered for drop) move too
                    if owns || self.st.drops.iter().any(|sc| sc.contains(&r)) {
                        self.emit(Op::Take(dst, r));
                        return self.coerce(e.id, dst, e.pos);
                    }
                }
            }
        }
        self.expr(e, dst)
    }

    fn expr(&mut self, e: &Expr, dst: Reg) -> CResult<()> {
        let saved = self.st.pos;
        self.st.pos = e.pos;
        let r = self.expr_inner(e, dst);
        let r = r.and_then(|_| self.coerce(e.id, dst, e.pos));
        self.st.pos = saved;
        r
    }

    fn args_into(&mut self, args: &[Expr], base: Reg) -> CResult<()> {
        for (i, a) in args.iter().enumerate() {
            self.expr_move(a, base + i as u32)?;
        }
        Ok(())
    }

    fn expr_inner(&mut self, e: &Expr, dst: Reg) -> CResult<()> {
        let pos = e.pos;
        match &e.kind {
            ExprKind::Lit(l) => {
                let t = self.ty(e.id);
                self.lit(l, &t, false, dst);
            }
            ExprKind::Path(_) => self.path_value(e, dst)?,
            ExprKind::Unary(UnOp::Neg | UnOp::Not, x) if self.ck.t.res.contains_key(&e.id) => {
                let base = self.alloc();
                self.expr_move(x, base)?;
                let f = self.op_fn(e)?;
                self.emit_at(Op::Call(f, base, 1, dst), pos);
            }
            ExprKind::Unary(op, x) => {
                let t = self.ty(e.id);
                match op {
                    UnOp::Neg => {
                        if let ExprKind::Lit(l) = &x.kind {
                            self.lit(l, &t, true, dst);
                            return Ok(());
                        }
                        let r = self.expr_tmp(x)?;
                        match t {
                            Ty::Int(it) => self.emit_at(Op::INeg(it, dst, r), pos),
                            _ => self.emit(Op::FNeg(dst, r)),
                        };
                    }
                    UnOp::Not => {
                        let r = self.expr_tmp(x)?;
                        match t {
                            Ty::Int(it) => self.emit(Op::INot(it, dst, r)),
                            _ => self.emit(Op::Not(dst, r)),
                        };
                    }
                    UnOp::Deref => {
                        let r = self.expr_tmp(x)?;
                        self.emit(Op::Load(dst, r));
                    }
                }
            }
            ExprKind::Ref(m, x) => {
                if *m {
                    match self.place(x)? {
                        PlaceC::Local(r) => {
                            self.emit(Op::RefLocal(dst, r));
                        }
                        PlaceC::Ref(r) => {
                            self.emit(Op::Move(dst, r));
                        }
                    }
                } else {
                    self.expr(x, dst)?;
                    self.emit(Op::Unref(dst, dst));
                }
            }
            ExprKind::Binary(op, l, r) => self.binary(e, *op, l, r, dst)?,
            ExprKind::Assign(l, r) => {
                let direct = matches!(
                    r.kind,
                    ExprKind::Lit(_)
                        | ExprKind::Binary(..)
                        | ExprKind::Unary(..)
                        | ExprKind::Call(..)
                        | ExprKind::MethodCall { .. }
                        | ExprKind::Macro(_)
                );
                let lt = self.ty(l.id);
                let drop_old = self.needs_drop(&lt);
                if let Some((base, idx)) = self.field_of_local(l) {
                    let t = self.alloc();
                    self.expr_move(r, t)?;
                    let old = self.alloc();
                    if drop_old {
                        self.emit(Op::Field(old, base, idx));
                    }
                    self.emit(Op::SetField(base, idx, t));
                    if drop_old {
                        self.emit(Op::Drop(old));
                    }
                    self.unit(dst);
                    return Ok(());
                }
                if drop_old {
                    let t = self.alloc();
                    self.expr_move(r, t)?;
                    match self.place(l)? {
                        PlaceC::Local(reg) => {
                            self.emit(Op::Drop(reg));
                            self.emit(Op::Move(reg, t));
                        }
                        PlaceC::Ref(rr) => {
                            let old = self.alloc();
                            self.emit(Op::Load(old, rr));
                            self.emit(Op::StoreRef(rr, t));
                            self.emit(Op::Drop(old));
                        }
                    }
                    self.unit(dst);
                    return Ok(());
                }
                match self.place(l)? {
                    PlaceC::Local(reg) if direct => self.expr_move(r, reg)?,
                    PlaceC::Local(reg) => {
                        let t = self.alloc();
                        self.expr_move(r, t)?;
                        self.emit(Op::Move(reg, t));
                    }
                    PlaceC::Ref(rr) => {
                        let t = self.alloc();
                        self.expr_move(r, t)?;
                        self.emit(Op::StoreRef(rr, t));
                    }
                }
                self.unit(dst);
            }
            ExprKind::AssignOp(_, l, r) if self.ck.t.res.contains_key(&e.id) => {
                // `AddAssign::add_assign(&mut l, r)`
                let base = self.alloc_n(2);
                let lr = self.place_ref(l)?;
                self.emit(Op::Move(base, lr));
                self.expr_move(r, base + 1)?;
                let f = self.op_fn(e)?;
                let t = self.alloc();
                self.emit_at(Op::Call(f, base, 2, t), pos);
                self.unit(dst);
            }
            ExprKind::AssignOp(op, l, r) if self.try_entry_op(*op, l, r, pos)? => self.unit(dst),
            ExprKind::AssignOp(op, l, r) => {
                let lt = self.ty(l.id);
                let imm = match lt {
                    Ty::Int(it) if !matches!(op, BinOp::Shl | BinOp::Shr) => self.imm_of(r, it).map(|k| (it, k)),
                    _ => None,
                };
                if let Some((it, k)) = imm {
                    if let Some(reg) = self.plain_local(l) {
                        self.emit_at(Op::IBinK(bin_int_op(*op).unwrap(), it, reg, reg, k), pos);
                        self.unit(dst);
                        return Ok(());
                    }
                }
                if let Some((base, idx)) = self.field_of_local(l) {
                    if !matches!(lt, Ty::Bool) && !matches!(lt, Ty::App(Con::String, _)) {
                        let t = self.alloc();
                        match imm {
                            Some((it, k)) => {
                                self.emit(Op::Field(t, base, idx));
                                self.emit_at(Op::IBinK(bin_int_op(*op).unwrap(), it, t, t, k), pos);
                            }
                            None => {
                                let rv = self.alloc();
                                self.expr(r, rv)?;
                                self.emit(Op::Field(t, base, idx));
                                let o = match &lt {
                                    Ty::Int(it) => Op::IBin(bin_int_op(*op).unwrap(), *it, t, t, rv),
                                    Ty::Float(ft) => Op::FBin(bin_int_op(*op).unwrap(), *ft, t, t, rv),
                                    _ => return Err(Diag::new("H900", "internal: bad compound assignment", pos)),
                                };
                                self.emit_at(o, pos);
                            }
                        }
                        self.emit(Op::SetField(base, idx, t));
                        self.unit(dst);
                        return Ok(());
                    }
                }
                let rv = self.expr_tmp(r)?;
                let rv = if let ExprKind::Path(_) = r.kind {
                    // copy: the operand register may be the place itself
                    let t = self.alloc();
                    self.emit(Op::Load(t, rv));
                    t
                } else {
                    rv
                };
                let mk = |c: &mut Self, d: Reg, a: Reg, b: Reg| -> Op {
                    let _ = c;
                    match (&lt, op) {
                        (Ty::App(Con::String, _), BinOp::Add) => Op::StrAdd(d, a, b),
                        (Ty::Int(it), _) => Op::IBin(bin_int_op(*op).unwrap(), *it, d, a, b),
                        (Ty::Float(ft), _) => Op::FBin(bin_int_op(*op).unwrap(), *ft, d, a, b),
                        _ => Op::IBin(bin_int_op(*op).unwrap_or(IntOp::Add), IntTy::I64, d, a, b),
                    }
                };
                let is_bool = matches!(lt, Ty::Bool);
                match self.place(l)? {
                    PlaceC::Local(reg) => {
                        if is_bool {
                            self.bool_bitop(*op, reg, reg, rv);
                        } else {
                            let o = mk(self, reg, reg, rv);
                            self.emit_at(o, pos);
                        }
                    }
                    PlaceC::Ref(rr) => {
                        let t = self.alloc();
                        self.emit(Op::Load(t, rr));
                        if is_bool {
                            self.bool_bitop(*op, t, t, rv);
                        } else {
                            let o = mk(self, t, t, rv);
                            self.emit_at(o, pos);
                        }
                        self.emit(Op::StoreRef(rr, t));
                    }
                }
                self.unit(dst);
            }
            ExprKind::Call(callee, args) => self.call(e, callee, args, dst)?,
            ExprKind::MethodCall { recv, name_pos, args, .. } => self.method_call(e, recv, *name_pos, args, dst)?,
            ExprKind::Field(x, name) => {
                let bt = self.ty(x.id);
                let idx = self.field_index(&bt, name);
                let r = self.expr_tmp(x)?;
                self.emit(Op::Field(dst, r, idx));
                if self.owned_temp(x) {
                    self.emit(Op::Drop(r));
                }
            }
            ExprKind::TupleField(x, i) => {
                let r = self.expr_tmp(x)?;
                self.emit(Op::Field(dst, r, *i as u32));
            }
            ExprKind::Index(b, i, bpos) if self.ck.t.res.contains_key(&e.id) => {
                let base = self.alloc_n(2);
                self.expr(b, base)?;
                self.expr_move(i, base + 1)?;
                let f = self.op_fn(e)?;
                self.emit_at(Op::Call(f, base, 2, dst), *bpos);
                self.emit(Op::Load(dst, dst));
            }
            ExprKind::Index(b, i, bpos) => {
                let bt = self.ty(b.id);
                let is_range = matches!(i.kind, ExprKind::Range(..));
                let base = self.alloc_n(2);
                self.expr(b, base)?;
                self.expr(i, base + 1)?;
                match bt {
                    Ty::App(Con::HashMap, _) | Ty::App(Con::BTreeMap, _) => {
                        let id = self.nat("index.map", *bpos)?;
                        self.emit_at(Op::Native(id, base, 2, dst, 0), *bpos);
                    }
                    Ty::App(Con::Deque, _) if !is_range => {
                        let id = self.nat("index.deque", *bpos)?;
                        self.emit_at(Op::Native(id, base, 2, dst, 0), *bpos);
                    }
                    _ if is_range => {
                        let id = self.nat("index.slice", *bpos)?;
                        self.emit_at(Op::Native(id, base, 2, dst, 0), *bpos);
                    }
                    _ => {
                        self.emit_at(Op::Index(dst, base, base + 1), index_pos(&bt, e.pos, *bpos));
                    }
                }
            }
            ExprKind::Struct { fields, base, .. } => self.struct_lit(e, fields, base.as_deref(), dst)?,
            ExprKind::Tuple(es) => {
                if es.is_empty() {
                    self.unit(dst);
                } else {
                    let b = self.alloc_n(es.len() as u32);
                    self.args_into(es, b)?;
                    self.emit(Op::MakeTuple(dst, b, es.len() as u32));
                }
            }
            ExprKind::Array(es) => {
                let b = self.alloc_n(es.len() as u32);
                self.args_into(es, b)?;
                self.emit(Op::MakeVec(dst, b, es.len() as u32));
            }
            ExprKind::ArrayRepeat(x, n) => self.vec_repeat(x, n, dst)?,
            ExprKind::Block(b) => {
                let mark = self.st.next;
                self.block(b, dst)?;
                self.st.next = mark.max(dst + 1);
            }
            ExprKind::If(c, then, els) => {
                let mark = self.st.next;
                let mut fail = vec![];
                let saved_ct = self.st.cond_temp.take();
                self.st.drops.push(vec![]);
                self.cond(c, &mut fail)?;
                let temp = std::mem::replace(&mut self.st.cond_temp, saved_ct);
                self.block(then, dst)?;
                let scope = self.st.drops.pop().unwrap_or_default();
                for r in scope.into_iter().rev() {
                    if r != dst {
                        self.emit(Op::Drop(r));
                    }
                }
                self.st.next = mark;
                match els {
                    Some(eb) => {
                        let j = self.emit(Op::Jmp(0));
                        let l = self.label();
                        self.patch_all(&fail, l);
                        self.expr(eb, dst)?;
                        let end = self.label();
                        self.patch(j, end);
                    }
                    None => {
                        let l = self.label();
                        self.patch_all(&fail, l);
                    }
                }
                if let Some(t) = temp {
                    self.emit(Op::Drop(t));
                }
            }
            ExprKind::Let(..) => {
                // `let` as a plain boolean (only valid in conditions; matches! style)
                let mut fail = vec![];
                self.cond(e, &mut fail)?;
                self.emit(Op::Const(dst, 0));
                let k = self.konst(Constant::Bool(true));
                let last = self.st.code.len() - 1;
                self.st.code[last] = Op::Const(dst, k);
                let j = self.emit(Op::Jmp(0));
                let l = self.label();
                self.patch_all(&fail, l);
                let kf = self.konst(Constant::Bool(false));
                self.emit(Op::Const(dst, kf));
                let end = self.label();
                self.patch(j, end);
            }
            ExprKind::Match(scrut, arms) => self.match_expr(scrut, arms, dst)?,
            ExprKind::While(c, body, label) => {
                let mark = self.st.next;
                let start = self.label();
                self.st.loops.push(LoopCx {
                    drop_depth: self.st.drops.len(),
                    label: label.clone(),
                    result: None,
                    breaks: vec![],
                    continues: vec![],
                    cont_target: Some(start),
                });
                let mut fail = vec![];
                let saved_ct = self.st.cond_temp.take();
                self.st.drops.push(vec![]);
                self.cond(c, &mut fail)?;
                let temp = std::mem::replace(&mut self.st.cond_temp, saved_ct);
                let t = self.alloc();
                let saved_d = self.st.discard.replace(t);
                self.block(body, t)?;
                self.st.discard = saved_d;
                let scope = self.st.drops.pop().unwrap_or_default();
                for r in scope.into_iter().rev() {
                    self.emit(Op::Drop(r));
                }
                if let Some(tt) = temp {
                    self.emit(Op::Drop(tt));
                }
                self.emit(Op::Jmp(start as u32));
                let exit = self.label();
                self.patch_all(&fail, exit);
                let cx = self.st.loops.pop().unwrap();
                self.patch_all(&cx.breaks, exit);
                self.st.next = mark;
                self.unit(dst);
            }
            ExprKind::Loop(body, label) => {
                let mark = self.st.next;
                let start = self.label();
                self.st.loops.push(LoopCx {
                    drop_depth: self.st.drops.len(),
                    label: label.clone(),
                    result: Some(dst),
                    breaks: vec![],
                    continues: vec![],
                    cont_target: Some(start),
                });
                let t = self.alloc();
                let saved_d = self.st.discard.replace(t);
                self.block(body, t)?;
                self.st.discard = saved_d;
                self.emit(Op::Jmp(start as u32));
                let exit = self.label();
                let cx = self.st.loops.pop().unwrap();
                self.patch_all(&cx.breaks, exit);
                self.st.next = mark.max(dst + 1);
            }
            ExprKind::For(p, it, body, label) => self.for_loop(p, it, body, label, dst)?,
            ExprKind::Break(label, val) => {
                let idx = self.find_loop(label);
                if let Some(v) = val {
                    let res = self.st.loops[idx].result.unwrap_or(dst);
                    self.expr_move(v, res)?;
                } else if let Some(res) = self.st.loops[idx].result {
                    self.emit(Op::Unit(res));
                }
                let keep = self.st.loops[idx].result;
                self.emit_drops_to(self.st.loops[idx].drop_depth, keep);
                let j = self.emit(Op::Jmp(0));
                self.st.loops[idx].breaks.push(j);
            }
            ExprKind::Continue(label) => {
                let idx = self.find_loop(label);
                self.emit_drops_to(self.st.loops[idx].drop_depth, None);
                let j = self.emit(Op::Jmp(0));
                match self.st.loops[idx].cont_target {
                    Some(t) => self.patch(j, t),
                    None => self.st.loops[idx].continues.push(j),
                }
            }
            ExprKind::Return(v) if !self.inline_ret.is_empty() => {
                // `return` of an inlined function: its result, its drops, a jump to its end
                let k = self.inline_ret.len() - 1;
                let (out, depth) = (self.inline_ret[k].0, self.inline_ret[k].1);
                match v {
                    Some(v) => self.expr_move(v, out)?,
                    None => {
                        self.emit(Op::Unit(out));
                    }
                }
                self.emit_drops_to(depth, Some(out));
                let j = self.emit(Op::Jmp(0));
                self.inline_ret[k].2.push(j);
            }
            ExprKind::Return(v) => {
                let t = self.alloc();
                match v {
                    Some(v) => self.expr_move(v, t)?,
                    None => {
                        self.emit(Op::Unit(t));
                    }
                }
                self.emit_drops_to(0, Some(t));
                self.emit(Op::Ret(t));
            }
            ExprKind::Try(x) => {
                let (option, conv) = match self.ck.t.res.get(&e.id) {
                    Some(Res::Try { option, conv }) => (*option, *conv),
                    _ => return Err(Diag::new("H900", "internal: unresolved `?`", pos)),
                };
                let r = self.alloc();
                self.expr(x, r)?;
                let c = self.alloc();
                self.emit(Op::IsTag(c, r, if option { 1 } else { 0 }));
                let j = self.emit(Op::JmpIf(c, 0));
                let ret = self.alloc();
                if option {
                    self.emit(Op::Variant(ret, 0));
                } else {
                    let er = self.alloc();
                    self.emit(Op::Field(er, r, 0));
                    if let Some(f) = conv {
                        self.emit(Op::Call(f, er, 1, er));
                    }
                    self.emit(Op::MakeEnum(ret, 1, er, 1));
                }
                self.emit_drops_to(0, Some(ret));
                self.emit(Op::Ret(ret));
                let ok = self.label();
                self.patch(j, ok);
                self.emit(Op::Field(dst, r, 0));
            }
            ExprKind::Closure { .. } => self.closure(e, dst)?,
            ExprKind::Cast(x, _) => {
                let from = self.ty(x.id);
                let to = self.ty(e.id);
                let r = self.expr_tmp(x)?;
                if let Ty::Adt(a) = from {
                    let id = self.nat("enum.disc", pos)?;
                    let t = self.alloc();
                    self.emit(Op::Move(t, r));
                    self.emit(Op::Native(id, t, 1, dst, a));
                    let tp = prim_of(&to).unwrap_or(0);
                    self.emit(Op::Cast(IntTy::I64.code() as Prim, tp, dst, dst));
                    return Ok(());
                }
                let fp = prim_of(&from).unwrap_or(IntTy::I64.code() as Prim);
                let tp = prim_of(&to).unwrap_or(IntTy::I64.code() as Prim);
                self.emit(Op::Cast(fp, tp, dst, r));
            }
            ExprKind::Range(lo, hi, incl) => {
                let b = self.alloc_n(3);
                match lo {
                    Some(x) => self.expr(x, b)?,
                    None => {
                        self.emit(Op::Unit(b));
                    }
                }
                match hi {
                    Some(x) => self.expr(x, b + 1)?,
                    None => {
                        self.emit(Op::Unit(b + 1));
                    }
                }
                let k = self.konst(Constant::Bool(*incl));
                self.emit(Op::Const(b + 2, k));
                self.emit(Op::MakeEnum(dst, crate::value::RANGE_TAG, b, 3));
            }
            ExprKind::Macro(m) => self.macro_call(e, m, dst)?,
        }
        Ok(())
    }

    fn bool_bitop(&mut self, op: BinOp, d: Reg, a: Reg, b: Reg) {
        match op {
            BinOp::BitXor => {
                self.emit(Op::VCmp(CmpOp::Ne, d, a, b));
            }
            BinOp::BitAnd | BinOp::BitOr => {
                let t = self.alloc();
                self.emit(Op::Move(t, a));
                let j = if op == BinOp::BitAnd { self.emit(Op::JmpIfNot(t, 0)) } else { self.emit(Op::JmpIf(t, 0)) };
                self.emit(Op::Move(t, b));
                let l = self.label();
                self.patch(j, l);
                self.emit(Op::Move(d, t));
            }
            _ => {}
        }
    }

    fn lit(&mut self, l: &Lit, t: &Ty, neg: bool, dst: Reg) {
        match l {
            Lit::Int(v, _) => match t {
                Ty::Float(_) => {
                    let f = if neg { -(*v as f64) } else { *v as f64 };
                    let k = self.konst(Constant::Float(f));
                    self.emit(Op::Const(dst, k));
                }
                _ => {
                    let x = if neg { (*v as i128).wrapping_neg() as i64 } else { *v as i64 };
                    self.emit(Op::Int(dst, x));
                }
            },
            Lit::Float(f, _) => {
                let mut f = if neg { -*f } else { *f };
                if let Ty::Float(FloatTy::F32) = t {
                    f = f as f32 as f64;
                }
                let k = self.konst(Constant::Float(f));
                self.emit(Op::Const(dst, k));
            }
            Lit::Str(s) => {
                let k = self.konst(Constant::Str(s.clone()));
                self.emit(Op::Const(dst, k));
            }
            Lit::Char(c) => {
                let k = self.konst(Constant::Char(*c));
                self.emit(Op::Const(dst, k));
            }
            Lit::Byte(b) => {
                self.emit(Op::Int(dst, *b as i64));
            }
            Lit::Bool(b) => {
                let k = self.konst(Constant::Bool(*b));
                self.emit(Op::Const(dst, k));
            }
        }
    }

    fn path_value(&mut self, e: &Expr, dst: Reg) -> CResult<()> {
        let res = match self.ck.t.res.get(&e.id) {
            Some(r) => r.clone(),
            None => return Err(Diag::new("H900", "internal: unresolved path", e.pos)),
        };
        match res {
            Res::Local(lid) => match self.local_slot(lid) {
                Slot::Reg(r) => {
                    if r != dst {
                        self.emit(Op::Move(dst, r));
                    }
                }
                Slot::RefCap(r) => {
                    self.emit(Op::Load(dst, r));
                }
            },
            Res::Fn(f) => {
                let fi = self.fn_at(f, e.id);
                self.emit(Op::FuncRef(dst, fi));
            }
            Res::Const(c) => {
                let ex = self.ck.consts[c as usize].expr.clone();
                self.expr(&ex, dst)?;
            }
            Res::NumConst(c) => self.num_const(&c, dst),
            Res::Variant(VariantRef::Adt(a, i)) => {
                let v = &self.ck.adts[a as usize].variants[i as usize];
                if v.kind == FieldsKind::Unit {
                    self.emit(Op::Variant(dst, i));
                } else {
                    let n = v.fields.len() as u32;
                    let f = self.ctor_fn(&format!("v:{}:{}", a, i), n, Some(i));
                    self.emit(Op::FuncRef(dst, f));
                }
            }
            Res::Variant(VariantRef::Builtin(c, i)) => match (c, i) {
                (Con::Option, 0) | (Con::Ordering, _) => {
                    self.emit(Op::Variant(dst, i));
                }
                _ => {
                    let f = self.ctor_fn(&format!("b:{:?}:{}", c, i), 1, Some(i));
                    self.emit(Op::FuncRef(dst, f));
                }
            },
            Res::StructCtor(a) => {
                let v = &self.ck.adts[a as usize].variants[0];
                if v.kind == FieldsKind::Unit {
                    self.emit(Op::MakeTuple(dst, dst, 0));
                } else {
                    let n = v.fields.len() as u32;
                    let f = self.ctor_fn(&format!("s:{}", a), n, None);
                    self.emit(Op::FuncRef(dst, f));
                }
            }
            Res::Method { target, .. } => {
                let n = match self.ty(e.id) {
                    Ty::Fn(ps, _) => ps.len() as u32,
                    _ => 1,
                };
                match target {
                    MethodTarget::Native(key, aux) => {
                        let f = self.native_wrapper(&key, &aux, n, e.pos)?;
                        self.emit(Op::FuncRef(dst, f));
                    }
                    t => {
                        let f = self.target_fn(&t, e.id, e.pos)?.unwrap();
                        self.emit(Op::FuncRef(dst, f));
                    }
                }
            }
            Res::Native(key, aux) => {
                let n = match self.ty(e.id) {
                    Ty::Fn(ps, _) => ps.len() as u32,
                    _ => 1,
                };
                let f = self.native_wrapper(&key, &aux, n, e.pos)?;
                self.emit(Op::FuncRef(dst, f));
            }
            _ => return Err(Diag::new("H900", "internal: unsupported path value", e.pos)),
        }
        Ok(())
    }

    fn num_const(&mut self, c: &ConstVal, dst: Reg) {
        match c {
            ConstVal::Int(v, _) => {
                self.emit(Op::Int(dst, *v as i64));
            }
            ConstVal::Float(f, _) => {
                let k = self.konst(Constant::Float(*f));
                self.emit(Op::Const(dst, k));
            }
            ConstVal::Char(ch) => {
                let k = self.konst(Constant::Char(*ch));
                self.emit(Op::Const(dst, k));
            }
        }
    }

    fn new_func(&mut self, name: String, nparams: u32) -> u32 {
        self.funcs.push(Function {
            name,
            nparams,
            nregs: 0,
            code: vec![],
            spans: vec![],
            heap_regs: None,
            scalar_params: 0,
            scalar_ret: false,
        });
        self.funcs.len() as u32 - 1
    }

    /// Constructor of a tuple variant/struct as a function value.
    fn ctor_fn(&mut self, key: &str, n: u32, tag: Option<u32>) -> u32 {
        if let Some(&f) = self.wrappers.get(key) {
            return f;
        }
        let id = self.new_func(format!("<ctor {}>", key), n);
        let saved = self.begin_fn(n, self.st.pos);
        let d = self.alloc();
        match tag {
            Some(t) => self.emit(Op::MakeEnum(d, t, 0, n)),
            None => self.emit(Op::MakeTuple(d, 0, n)),
        };
        self.emit(Op::Ret(d));
        self.end_fn(id, saved);
        self.wrappers.insert(key.to_string(), id);
        id
    }

    fn native_wrapper(&mut self, key: &str, aux: &Aux, n: u32, pos: Pos) -> CResult<u32> {
        let ax = self.aux(key, aux);
        let wkey = format!("n:{}:{}:{}", key, ax, n);
        if let Some(&f) = self.wrappers.get(&wkey) {
            return Ok(f);
        }
        let nid = self.nat(key, pos)?;
        let id = self.new_func(format!("<native {}>", key), n);
        let saved = self.begin_fn(n, pos);
        let d = self.alloc();
        self.emit(Op::Native(nid, 0, n, d, ax));
        self.emit(Op::Ret(d));
        self.end_fn(id, saved);
        self.wrappers.insert(wkey, id);
        Ok(id)
    }

    fn binary(&mut self, e: &Expr, op: BinOp, l: &Expr, r: &Expr, dst: Reg) -> CResult<()> {
        let pos = e.pos;
        match op {
            BinOp::And | BinOp::Or => {
                self.expr(l, dst)?;
                let j = if op == BinOp::And { self.emit(Op::JmpIfNot(dst, 0)) } else { self.emit(Op::JmpIf(dst, 0)) };
                self.expr(r, dst)?;
                let end = self.label();
                self.patch(j, end);
                return Ok(());
            }
            _ => {}
        }
        if self.ck.t.res.contains_key(&e.id) {
            // operator overloading: `Add::add(l, r)`
            let base = self.alloc_n(2);
            self.expr_move(l, base)?;
            self.expr_move(r, base + 1)?;
            let f = self.op_fn(e)?;
            self.emit_at(Op::Call(f, base, 2, dst), pos);
            return Ok(());
        }
        // a generic operand (`T: Add`) instantiated with a user type: its impl
        if let (Ty::Adt(_), Some(tr)) = (self.ty(l.id), crate::check::bin_trait_name(op)) {
            let lt0 = self.ck.t.ty.get(&l.id).cloned().unwrap_or_else(Ty::unit);
            let lc = self.concrete(&lt0);
            if let Some((ii, args)) = find_impl(&self.ck.impls, &TraitRef::Std(tr.into()), &lc) {
                if let Some(&f) = self.ck.impls[ii as usize].methods.get(crate::check::op_method(tr).unwrap_or("")) {
                    let fi = self.instance(f, args);
                    let base = self.alloc_n(2);
                    self.expr_move(l, base)?;
                    self.expr_move(r, base + 1)?;
                    self.emit_at(Op::Call(fi, base, 2, dst), pos);
                    return Ok(());
                }
            }
        }
        let mut lt = self.ty(l.id);
        if let Ty::App(Con::Duration | Con::Instant | Con::SystemTime, _) = lt {
            // durations and times are nanoseconds in a u64
            lt = Ty::Int(IntTy::U64);
        }
        if op == BinOp::Add && matches!(lt, Ty::App(Con::String, _)) {
            let a = self.alloc();
            self.expr_move(l, a)?;
            let b = self.expr_tmp(r)?;
            self.emit_at(Op::StrAdd(dst, a, b), pos);
            return Ok(());
        }
        if let (Ty::Int(it), Some(io)) = (&lt, bin_int_op(op)) {
            if !matches!(op, BinOp::Shl | BinOp::Shr) {
                if let Some(k) = self.imm_of(r, *it) {
                    let a = self.expr_tmp(l)?;
                    self.emit_at(Op::IBinK(io, *it, dst, a, k), pos);
                    return Ok(());
                }
            }
        }
        if matches!(op, BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge)
            && !matches!(lt, Ty::Int(_) | Ty::Float(_))
            && self.has_unsigned(&lt, 0)
        {
            // tuples/structs holding `u64`: the order depends on the type
            let key = match op {
                BinOp::Lt => "any.lt",
                BinOp::Le => "any.le",
                BinOp::Gt => "any.gt",
                _ => "any.ge",
            };
            let base = self.alloc_n(2);
            self.expr(l, base)?;
            self.expr(r, base + 1)?;
            let id = self.nat(key, pos)?;
            let ax = self.tyid(&lt);
            self.emit_at(Op::Native(id, base, 2, dst, ax), pos);
            return Ok(());
        }
        let a = self.expr_tmp(l)?;
        let b = self.expr_tmp(r)?;
        if let Some(c) = cmp_op(op) {
            match lt {
                Ty::Int(it) => self.emit_at(Op::ICmp(c, it, dst, a, b), pos),
                Ty::Float(_) => self.emit_at(Op::FCmp(c, dst, a, b), pos),
                _ => self.emit_at(Op::VCmp(c, dst, a, b), pos),
            };
            return Ok(());
        }
        let io = bin_int_op(op).unwrap();
        match lt {
            Ty::Int(it) => {
                self.emit_at(Op::IBin(io, it, dst, a, b), pos);
            }
            Ty::Float(ft) => {
                self.emit_at(Op::FBin(io, ft, dst, a, b), pos);
            }
            Ty::Bool => self.bool_bitop(op, dst, a, b),
            _ => return Err(Diag::new("H900", "internal: bad operand type", pos)),
        }
        Ok(())
    }

    /// `sort_by_key(f)`, `max_by_key(f)`, ...: the aux operand is the key type (the
    /// return type of `f`), which decides the order.
    fn by_key_aux(&mut self, key: &str, args: &[Expr]) -> Option<u32> {
        let m = key.rsplit('.').next().unwrap_or(key);
        if !matches!(m, "sort_by_key" | "sort_unstable_by_key" | "sort_by_cached_key" | "min_by_key" | "max_by_key") {
            return None;
        }
        match self.ty(args.first()?.id) {
            Ty::Fn(_, ret) => Some(self.tyid(&ret)),
            _ => None,
        }
    }

    /// The type holds a `u64`/`usize` somewhere (its order is not the plain value order).
    fn has_unsigned(&self, t: &Ty, depth: u32) -> bool {
        if depth > 12 {
            return false;
        }
        let d = depth + 1;
        match t {
            Ty::Int(IntTy::U64 | IntTy::Usize) => true,
            // paths compare by components (`crate::ord::OrdDesc::Path`)
            Ty::App(Con::Path | Con::PathBuf, _) => true,
            Ty::Ref(_, i) | Ty::Array(i, _) => self.has_unsigned(i, d),
            Ty::Tuple(ts) | Ty::App(_, ts) => ts.iter().any(|x| self.has_unsigned(x, d)),
            Ty::Adt(id) => match self.adts.get(*id as usize) {
                Some(a) => a.variants.iter().any(|v| v.fields.iter().any(|(_, ft)| self.has_unsigned(ft, d))),
                None => false,
            },
            Ty::Inst(a, args) => {
                args.iter().any(|x| self.has_unsigned(x, d))
                    || self
                        .ck
                        .adts
                        .get(*a as usize)
                        .is_some_and(|a| a.variants.iter().any(|v| v.fields.iter().any(|(_, ft)| self.has_unsigned(ft, d))))
            }
            _ => false,
        }
    }

    fn vec_repeat(&mut self, x: &Expr, n: &Expr, dst: Reg) -> CResult<()> {
        let b = self.alloc_n(2);
        self.expr(x, b)?;
        self.expr(n, b + 1)?;
        let id = self.nat("vec.from_elem", x.pos)?;
        self.emit(Op::Native(id, b, 2, dst, 0));
        Ok(())
    }

    fn call(&mut self, e: &Expr, callee: &Expr, args: &[Expr], dst: Reg) -> CResult<()> {
        let pos = e.pos;
        let res = self.ck.t.res.get(&callee.id).cloned();
        let n = args.len() as u32;
        match res {
            Some(Res::Fn(f)) => {
                if self.try_inline_fn(f, args, dst)? {
                    return Ok(());
                }
                let base = self.alloc_n(n.max(1));
                self.args_into(args, base)?;
                let fi = self.fn_at(f, callee.id);
                self.emit_at(Op::Call(fi, base, n, dst), pos);
            }
            Some(Res::Variant(VariantRef::Adt(_, i))) | Some(Res::Variant(VariantRef::Builtin(_, i))) => {
                let base = self.alloc_n(n.max(1));
                self.args_into(args, base)?;
                self.emit(Op::MakeEnum(dst, i, base, n));
            }
            Some(Res::StructCtor(_)) => {
                let base = self.alloc_n(n.max(1));
                self.args_into(args, base)?;
                self.emit(Op::MakeTuple(dst, base, n));
            }
            Some(Res::Native(key, aux)) => {
                let base = self.alloc_n(n.max(1));
                for (i, a) in args.iter().enumerate() {
                    // `&mut x` arguments become references; others by value
                    self.expr_move(a, base + i as u32)?;
                }
                let id = self.nat(&key, pos)?;
                let ax = self.aux(&key, &aux);
                self.emit_at(Op::Native(id, base, n, dst, ax), pos);
            }
            Some(Res::Default(t)) => {
                let id = self.nat("default", pos)?;
                let t = self.rt(&t);
                let ax = self.tyid(&t);
                self.emit_at(Op::Native(id, dst, 0, dst, ax), pos);
            }
            Some(Res::Method { target, self_kind, .. }) => {
                // UFCS: Type::method(recv, args..)
                let base = self.alloc_n(n.max(1));
                if args.is_empty() {
                } else if self_kind == SelfKind::RefMut {
                    let r = self.place_ref(&args[0])?;
                    self.emit(Op::Move(base, r));
                } else {
                    self.expr_move(&args[0], base)?;
                }
                for (i, a) in args.iter().enumerate().skip(1) {
                    self.expr_move(a, base + i as u32)?;
                }
                match target {
                    MethodTarget::Native(key, aux) => {
                        let id = self.nat(&key, pos)?;
                        let ax = self.aux(&key, &aux);
                        self.emit_at(Op::Native(id, base, n, dst, ax), pos);
                    }
                    t => {
                        let f = self.target_fn(&t, callee.id, pos)?.unwrap();
                        self.emit_at(Op::Call(f, base, n, dst), pos);
                    }
                }
            }
            _ => {
                let f = self.alloc();
                self.expr(callee, f)?;
                let base = self.alloc_n(n.max(1));
                self.args_into(args, base)?;
                self.emit_at(Op::CallValue(f, base, n, dst), pos);
            }
        }
        Ok(())
    }

    fn method_call(&mut self, e: &Expr, recv: &Expr, name_pos: Pos, args: &[Expr], dst: Reg) -> CResult<()> {
        if self.try_fuse(e, dst)? {
            return Ok(());
        }
        let res = match self.ck.t.res.get(&e.id) {
            Some(r) => r.clone(),
            None => return Err(Diag::new("H900", "internal: unresolved method", e.pos)),
        };
        // `x.wrapping_add(y)` on integers: one instruction on the operands' own registers
        if let Res::Method { target: MethodTarget::Native(key, _), .. } = &res {
            let wrap_op = match key.as_str() {
                "int.wrapping_add" => Some(IntOp::Add),
                "int.wrapping_sub" => Some(IntOp::Sub),
                "int.wrapping_mul" => Some(IntOp::Mul),
                _ => None,
            };
            if let (Some(o), Ty::Int(it), [arg]) = (wrap_op, self.ty(recv.id), args) {
                // the receiver may stay in its local only if the argument cannot change it
                let simple = matches!(arg.kind, ExprKind::Path(_) | ExprKind::Lit(_));
                let a = if simple {
                    self.expr_tmp(recv)?
                } else {
                    let t = self.alloc();
                    self.expr(recv, t)?;
                    t
                };
                let b = self.expr_tmp(arg)?;
                self.emit_at(Op::IBinW(o, it, dst, a, b), name_pos);
                return Ok(());
            }
        }
        // `v.push(x)` on an owned local Vec: move the Vec into the argument
        // register around the call (the argument is evaluated first, as in Rust)
        if let (Res::Method { target: MethodTarget::Native(key, _), .. }, [arg]) = (&res, args) {
            if key == "vec.push" {
                if let Some(vreg) = self.owned_vec_local(recv) {
                    let base = self.alloc_n(2);
                    self.expr_move(arg, base + 1)?;
                    self.emit(Op::Take(base, vreg));
                    let id = self.nat("owned.vec_push", name_pos)?;
                    self.emit_at(Op::Native(id, base, 2, dst, 0), name_pos);
                    self.emit(Op::Take(vreg, base));
                    return Ok(());
                }
            }
        }
        // a `&mut self` call on a temporary (`C::new().arg(x)`, `c.arg(x).arg(y)`):
        // the temporary lives below the argument window, which the callee's frame reuses
        let pre_recv = match &res {
            Res::Method { self_kind: SelfKind::RefMut, recv_iter: false, .. } if !crate::mir::is_place_expr(self.ck, recv) => {
                let t = self.alloc();
                self.expr(recv, t)?;
                Some(t)
            }
            _ => None,
        };
        let n = args.len() as u32 + 1;
        let base = self.alloc_n(n);
        match res {
            Res::Method { target, self_kind, recv_iter } => {
                // P4 borrow-by-swap: `recv.m(..)` with `fn m(&mut self, ..) -> scalar`
                // on an inherent method. The callee gets the receiver's value in
                // register 0 and the VM puts it back when it returns (no `&mut`
                // place in the callee, so field access is direct). The return
                // value cannot borrow from `self`, so nothing outlives the swap.
                // (`-> &mut u32` looks like `u32` to the checker's types: the raw
                // signature tells a returned borrow of `self` apart)
                let ret_borrows = matches!(&target, MethodTarget::User(f) if matches!(self.ck.fns[*f as usize].raw_ret, Ty::Ref(..)));
                let ret_scalar = !ret_borrows && {
                    let t = self.ty(e.id);
                    matches!(t, Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Char) || matches!(&t, Ty::Tuple(v) if v.is_empty())
                };
                if let (MethodTarget::User(fid), false, true, None) = (&target, recv_iter, ret_scalar, pre_recv) {
                    if self.try_inline_method(*fid, self_kind, recv, args, dst)? {
                        return Ok(());
                    }
                }
                if self_kind == SelfKind::RefMut && !recv_iter && ret_scalar && matches!(target, MethodTarget::User(_)) {
                    let src = match (pre_recv, self.swap_src(recv)) {
                        (Some(t), _) => self.temp_ref(recv, t),
                        (None, Some(r)) => r,
                        (None, None) => self.place_ref(recv)?,
                    };
                    for (i, a) in args.iter().enumerate() {
                        self.expr_move(a, base + 1 + i as u32)?;
                    }
                    let f = self.target_fn(&target, e.id, name_pos)?.unwrap();
                    self.emit_at(Op::CallSwap(f, base, n, dst, src), name_pos);
                    return Ok(());
                }
                if self_kind == SelfKind::RefMut && !recv_iter {
                    let r = match (pre_recv, self.reborrow_local(recv)) {
                        (Some(t), _) => self.temp_ref(recv, t),
                        (None, Some(r)) => r,
                        (None, None) => self.place_ref(recv)?,
                    };
                    self.emit(Op::Move(base, r));
                } else if self_kind == SelfKind::Value {
                    self.expr_move(recv, base)?;
                } else {
                    self.expr(recv, base)?;
                }
                if recv_iter {
                    let rty = self.ty(recv.id);
                    let kind = self.iter_kind(&rty);
                    self.emit(Op::IntoIter(base, base, kind));
                }
                for (i, a) in args.iter().enumerate() {
                    self.expr_move(a, base + 1 + i as u32)?;
                }
                match target {
                    MethodTarget::User(_) | MethodTarget::Trait(..) | MethodTarget::Dyn(..) => {
                        let f = self.target_fn(&target, e.id, name_pos)?.unwrap();
                        self.emit_at(Op::Call(f, base, n, dst), name_pos);
                    }
                    MethodTarget::Native(key, aux) => {
                        let wrap_op = match key.as_str() {
                            "int.wrapping_add" => Some(IntOp::Add),
                            "int.wrapping_sub" => Some(IntOp::Sub),
                            "int.wrapping_mul" => Some(IntOp::Mul),
                            _ => None,
                        };
                        match (wrap_op, self.ty(recv.id)) {
                            (Some(o), Ty::Int(it)) => {
                                self.emit_at(Op::IBinW(o, it, dst, base, base + 1), name_pos);
                            }
                            // `v.len()`, `s.len()`: the Len opcode (hot path in the VM)
                            _ if n == 1 && (key == "slice.len" || key == "str.len") => {
                                self.emit_at(Op::Len(dst, base), name_pos);
                            }
                            _ => {
                                let id = self.nat(&key, name_pos)?;
                                let ax = match self.by_key_aux(&key, args) {
                                    Some(ax) => ax,
                                    None => self.aux(&key, &aux),
                                };
                                self.emit_at(Op::Native(id, base, n, dst, ax), name_pos);
                            }
                        }
                    }
                }
            }
            Res::Native(key, aux) => {
                // conversions (`into`)
                self.expr_move(recv, base)?;
                let id = self.nat(&key, name_pos)?;
                let ax = self.aux(&key, &aux);
                self.emit_at(Op::Native(id, base, 1, dst, ax), name_pos);
            }
            Res::Fn(f) => {
                self.expr_move(recv, base)?;
                self.emit_at(Op::Call(f, base, 1, dst), name_pos);
            }
            Res::Default(t) => {
                let id = self.nat("default", name_pos)?;
                let t = self.rt(&t);
                let ax = self.tyid(&t);
                self.emit_at(Op::Native(id, base, 0, dst, ax), name_pos);
            }
            _ => return Err(Diag::new("H900", "internal: bad method resolution", e.pos)),
        }
        Ok(())
    }

    /// Inline a small free function `f(args)`: parameters become the argument
    /// registers, `return` jumps to the end of the inlined body. Only
    /// non-generic, non-recursive callees without `?`, closures or nested
    /// items, whose parameters are plain bindings that need no drop.
    fn try_inline_fn(&mut self, fid: FnId, args: &[Expr], dst: Reg) -> CResult<bool> {
        if self.inline_depth >= 2 || self.cur_fn == Some(fid) || self.inline_fns.contains(&fid) {
            return Ok(false);
        }
        let f = &self.ck.fns[fid as usize];
        if !f.generics.is_empty() || f.decl.self_param.is_some() || f.decl.params.len() != args.len() {
            return Ok(false);
        }
        let body = f.decl.body.clone();
        let dbg = format!("{:?}", body);
        if dbg.len() > 6000 || dbg.contains("Try(") || dbg.contains("Closure {") || dbg.contains("Item(") || dbg.contains("Macro(") {
            return Ok(false);
        }
        let pats: Vec<Pat> = f.decl.params.iter().map(|p| p.pat.clone()).collect();
        let mut plids = vec![];
        for p in &pats {
            match (&p.kind, self.ck.t.binds.get(&p.id)) {
                (PatKind::Ident { by_ref: ByRef::No, sub: None, .. }, Some(&l)) => {
                    let lt = self.ck.t.locals[l as usize].ty.clone();
                    let lt = self.rt(&lt);
                    if self.needs_drop(&lt) {
                        return Ok(false);
                    }
                    plids.push(l);
                }
                _ => return Ok(false),
            }
        }
        // arguments first, then bind
        let mark = self.st.next;
        let regs = self.alloc_n(args.len().max(1) as u32);
        for (i, a) in args.iter().enumerate() {
            self.expr_move(a, regs + i as u32)?;
        }
        let keys_before: Vec<LocalId> = self.st.locals.keys().cloned().collect();
        for (i, l) in plids.iter().enumerate() {
            self.st.locals.insert(*l, Slot::Reg(regs + i as u32));
        }
        let saved_fn = self.cur_fn.take();
        self.inline_depth += 1;
        self.inline_fns.push(fid);
        let out = self.alloc();
        self.inline_ret.push((out, self.st.drops.len(), Vec::new()));
        let saved_d = self.st.discard.take();
        let r = self.block(&body, out);
        self.st.discard = saved_d;
        let (_, _, jumps) = self.inline_ret.pop().unwrap_or((out, 0, Vec::new()));
        self.inline_fns.pop();
        self.inline_depth -= 1;
        self.cur_fn = saved_fn;
        // forget the callee's locals: a later inlining must get fresh registers
        let fresh: Vec<LocalId> = self.st.locals.keys().filter(|k| !keys_before.contains(k)).cloned().collect();
        for k in fresh {
            self.st.locals.remove(&k);
        }
        r?;
        if !jumps.is_empty() {
            let end = self.label();
            for j in jumps {
                self.patch(j, end);
            }
        }
        self.emit(Op::Move(dst, out));
        self.st.next = mark;
        Ok(true)
    }

    /// Inline a small user method `recv.m(args)` (`&self`/`&mut self`, scalar
    /// result) into the caller: `self` becomes the receiver's register (as an
    /// alias when it holds the value), parameters are plain bindings. Only
    /// non-generic callees without `return`/`?`/closures, whose `self` uses
    /// pass `AliasWalk`, and with parameters that need no drop.
    fn try_inline_method(&mut self, fid: FnId, kind: SelfKind, recv: &Expr, args: &[Expr], dst: Reg) -> CResult<bool> {
        if self.inline_depth >= 2 || self.cur_fn == Some(fid) || !matches!(kind, SelfKind::Ref | SelfKind::RefMut) {
            return Ok(false);
        }
        let f = &self.ck.fns[fid as usize];
        if !f.generics.is_empty() || f.decl.self_param.is_none() || f.decl.params.len() != args.len() {
            return Ok(false);
        }
        let body = f.decl.body.clone();
        let dbg = format!("{:?}", body);
        if dbg.len() > 16000 || dbg.contains("Return(") || dbg.contains("Try(") || dbg.contains("Closure {") {
            return Ok(false);
        }
        let self_lid = match self.ck.t.binds.get(&(u32::MAX - fid)) {
            Some(l) => *l,
            None => return Ok(false),
        };
        let pats: Vec<Pat> = f.decl.params.iter().map(|p| p.pat.clone()).collect();
        let mut plids = vec![];
        for p in &pats {
            match (&p.kind, self.ck.t.binds.get(&p.id)) {
                (PatKind::Ident { by_ref: ByRef::No, sub: None, .. }, Some(&l)) => {
                    let lt = self.ck.t.locals[l as usize].ty.clone();
                    let lt = self.rt(&lt);
                    if self.needs_drop(&lt) {
                        return Ok(false);
                    }
                    plids.push(l);
                }
                _ => return Ok(false),
            }
        }
        // the receiver: a plain local register; does it hold the value itself?
        let rlid = match self.local_of(recv) {
            Some(l) => l,
            None => return Ok(false),
        };
        if self.ck.t.coerce.contains_key(&recv.id) {
            return Ok(false);
        }
        let rreg = match self.st.locals.get(&rlid) {
            Some(Slot::Reg(r)) => *r,
            _ => return Ok(false),
        };
        if !matches!(self.ty(recv.id), Ty::Adt(_)) {
            return Ok(false);
        }
        let holds_value = self.alias.contains(&rlid) || !matches!(self.ck.t.raw_locals.get(rlid as usize), Some(Ty::Ref(..)));
        let mut w = AliasWalk { c: self, p: self_lid, v: u32::MAX, label: None, ok: true };
        w.block(&body);
        if !w.ok {
            return Ok(false);
        }
        // arguments first, then bind
        let mark = self.st.next;
        let regs = self.alloc_n(args.len().max(1) as u32);
        for (i, a) in args.iter().enumerate() {
            self.expr_move(a, regs + i as u32)?;
        }
        let keys_before: Vec<LocalId> = self.st.locals.keys().cloned().collect();
        let saved_self = self.st.locals.insert(self_lid, Slot::Reg(rreg));
        for (i, l) in plids.iter().enumerate() {
            self.st.locals.insert(*l, Slot::Reg(regs + i as u32));
        }
        if holds_value {
            self.alias.push(self_lid);
        }
        let saved_fn = self.cur_fn.take();
        self.inline_depth += 1;
        let out = self.alloc();
        let saved_d = self.st.discard.take();
        let r = self.block(&body, out);
        self.st.discard = saved_d;
        self.inline_depth -= 1;
        self.cur_fn = saved_fn;
        if holds_value {
            self.alias.pop();
        }
        // forget the callee's locals: a later inlining must get fresh registers
        let fresh: Vec<LocalId> = self.st.locals.keys().filter(|k| !keys_before.contains(k)).cloned().collect();
        for k in fresh {
            self.st.locals.remove(&k);
        }
        match saved_self {
            Some(s) => {
                self.st.locals.insert(self_lid, s);
            }
            None => {
                self.st.locals.remove(&self_lid);
            }
        }
        r?;
        self.emit(Op::Move(dst, out));
        self.st.next = mark;
        Ok(true)
    }

    /// Register of an owned local `Vec` (not a reference to one).
    fn owned_vec_local(&mut self, e: &Expr) -> Option<Reg> {
        let lid = self.local_of(e)?;
        if self.alias.contains(&lid) || !self.ck.t.locals[lid as usize].owned {
            return None;
        }
        let t = self.ck.t.raw_locals.get(lid as usize).cloned()?;
        if !matches!(self.rt(&t), Ty::App(Con::Vec, _)) {
            return None;
        }
        match self.st.locals.get(&lid) {
            Some(Slot::Reg(r)) => Some(*r),
            _ => None,
        }
    }

    /// `*m.entry(k).or_insert(d) op= x` with `m` an owned local `HashMap` of
    /// integers: one native call on the map moved into its argument register
    /// (no reference, no `Entry`, one hash lookup when the key exists).
    /// Rust evaluates `x` first for primitive compound assignment, then `k`, `d`.
    fn try_entry_op(&mut self, op: BinOp, l: &Expr, r: &Expr, pos: Pos) -> CResult<bool> {
        let code = match op {
            BinOp::Add => 0,
            BinOp::Sub => 1,
            BinOp::Mul => 2,
            _ => return Ok(false),
        };
        let call = match &l.kind {
            ExprKind::Unary(UnOp::Deref, c) => c,
            _ => return Ok(false),
        };
        let (entry, d) = match &call.kind {
            ExprKind::MethodCall { recv, name, args, .. } if name == "or_insert" && args.len() == 1 => (recv, &args[0]),
            _ => return Ok(false),
        };
        let (m, k) = match &entry.kind {
            ExprKind::MethodCall { recv, name, args, .. } if name == "entry" && args.len() == 1 => (recv, &args[0]),
            _ => return Ok(false),
        };
        if self.native_method(call).as_deref() != Some("entry.or_insert") || self.native_method(entry).as_deref() != Some("map.entry") {
            return Ok(false);
        }
        let m_lid = match self.local_of(m) {
            Some(x) => x,
            None => return Ok(false),
        };
        let it = match self.ck.t.raw_locals.get(m_lid as usize).cloned().map(|t| self.rt(&t)) {
            Some(Ty::App(Con::HashMap, a)) if self.ck.t.locals[m_lid as usize].owned => match a.get(1) {
                Some(Ty::Int(it)) => *it,
                _ => return Ok(false),
            },
            _ => return Ok(false),
        };
        let mreg = match self.st.locals.get(&m_lid) {
            Some(Slot::Reg(r)) => *r,
            _ => return Ok(false),
        };
        let base = self.alloc_n(4);
        self.expr(r, base + 3)?;
        self.expr_move(k, base + 1)?;
        self.expr_move(d, base + 2)?;
        self.emit(Op::Take(base, mreg));
        let id = self.nat("hmap.entry_op", pos)?;
        let t = self.alloc();
        self.emit_at(Op::Native(id, base, 4, t, (code << 8) | it.code()), pos);
        self.emit(Op::Take(mreg, base));
        Ok(true)
    }

    /// Native iterator method behind a method call (`"iter.map"`, ...).
    fn native_method(&self, e: &Expr) -> Option<String> {
        match self.ck.t.res.get(&e.id) {
            Some(Res::Method { target: MethodTarget::Native(key, _), .. }) => Some(key.clone()),
            _ => None,
        }
    }

    /// A closure literal that can be inlined into a fused loop: not `move`,
    /// `n` parameters with irrefutable binding patterns, and no `return` or
    /// `?` in its body (they would leave the enclosing function).
    fn inlinable_closure<'e>(&self, e: &'e Expr, n: usize) -> Option<(&'e [ClosureParam], &'e Expr)> {
        let (params, body, is_move) = match &e.kind {
            ExprKind::Closure { params, body, is_move, .. } => (params, body, *is_move),
            _ => return None,
        };
        if is_move || params.len() != n {
            return None;
        }
        let simple = |p: &Pat| match &p.kind {
            PatKind::Ident { by_ref: ByRef::No, sub: None, .. } | PatKind::Wild => true,
            PatKind::Ref(inner, _) => matches!(inner.kind, PatKind::Ident { by_ref: ByRef::No, sub: None, .. } | PatKind::Wild),
            _ => false,
        };
        if !params.iter().all(|p| simple(&p.pat)) {
            return None;
        }
        let dbg = format!("{:?}", body.kind);
        if dbg.contains("Return(") || dbg.contains("Try(") || dbg.contains("Closure {") {
            return None;
        }
        Some((params, body))
    }

    fn is_scalar_ty(t: &Ty) -> bool {
        matches!(t, Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Char)
    }

    /// P5 iterator fusion: `(a..b)` followed by `map`/`filter` with closure
    /// literals and ending in `sum`/`count`/`fold`/`for_each` becomes one
    /// bytecode loop with the closure bodies inline (no native → closure
    /// calls). Items must be scalars. Anything else takes the general path.
    fn try_fuse(&mut self, e: &Expr, dst: Reg) -> CResult<bool> {
        let (recv, name, name_pos, args) = match &e.kind {
            ExprKind::MethodCall { recv, name, name_pos, args, .. } => (recv, name.as_str(), *name_pos, args),
            _ => return Ok(false),
        };
        if !matches!(name, "sum" | "count" | "fold" | "for_each") || self.native_method(e).as_deref() != Some(&format!("iter.{}", name)) {
            return Ok(false);
        }
        let consumer_closure = match name {
            "fold" => match self.inlinable_closure(&args[1], 2) {
                Some(c) => Some(c),
                None => return Ok(false),
            },
            "for_each" => match self.inlinable_closure(&args[0], 1) {
                Some(c) => Some(c),
                None => return Ok(false),
            },
            _ => None,
        };
        // adapter chain, outermost first
        let mut stages: Vec<(bool, &[ClosureParam], &Expr)> = vec![];
        let mut cur: &Expr = recv;
        loop {
            match &cur.kind {
                ExprKind::MethodCall { recv: r, name: n, args: a, .. } if n == "map" || n == "filter" => {
                    if self.native_method(cur).as_deref() != Some(&format!("iter.{}", n)) || a.len() != 1 {
                        return Ok(false);
                    }
                    let (ps, body) = match self.inlinable_closure(&a[0], 1) {
                        Some(c) => c,
                        None => return Ok(false),
                    };
                    stages.push((n == "filter", ps, body));
                    cur = r;
                }
                _ => break,
            }
        }
        stages.reverse();
        // source: an integer range literal with both bounds
        let (lo, hi, incl, ity) = match &cur.kind {
            ExprKind::Range(Some(lo), Some(hi), incl) => match self.ty(cur.id) {
                Ty::App(_, a) => match a[0] {
                    Ty::Int(ity) => (lo, hi, *incl, ity),
                    _ => return Ok(false),
                },
                _ => return Ok(false),
            },
            _ => return Ok(false),
        };
        // every closure parameter and map result must be a scalar
        for (_, ps, body) in &stages {
            if !Self::is_scalar_ty(&self.ty(body.id)) {
                return Ok(false);
            }
            for p in ps.iter() {
                if let Some(t) = self.pat_ty(&p.pat) {
                    let t = match t {
                        Ty::Ref(false, inner) => *inner,
                        t => t,
                    };
                    if !Self::is_scalar_ty(&t) {
                        return Ok(false);
                    }
                }
            }
        }
        let res_ty = self.ty(e.id);
        match name {
            "sum" if !matches!(res_ty, Ty::Int(_) | Ty::Float(_)) => return Ok(false),
            "fold" if !Self::is_scalar_ty(&res_ty) => return Ok(false),
            _ => {}
        }
        let mark = self.st.next;
        let acc = self.alloc();
        match name {
            "sum" | "count" => match res_ty {
                Ty::Float(_) => {
                    let k = self.konst(Constant::Float(-0.0));
                    self.emit(Op::Const(acc, k));
                }
                _ => {
                    self.emit(Op::Int(acc, 0));
                }
            },
            "fold" => self.expr(&args[0], acc)?,
            _ => {}
        }
        let ctr = self.alloc();
        let end = self.alloc();
        self.expr(lo, ctr)?;
        self.expr(hi, end)?;
        let start = self.label();
        let exit_j = self.emit(Op::JmpICmpNot(if incl { CmpOp::Le } else { CmpOp::Lt }, ity, ctr, end, 0));
        let bmark = self.st.next;
        let mut item = self.alloc();
        self.emit(Op::Move(item, ctr));
        let mut skips = vec![];
        for (is_filter, ps, body) in &stages {
            let mut fail = vec![];
            self.pat(&ps[0].pat, item, &mut fail)?;
            if !fail.is_empty() {
                return Err(Diag::new("H900", "internal: refutable closure parameter in fused loop", body.pos));
            }
            if *is_filter {
                // the predicate as a condition: fused compare-and-branch
                self.cond(body, &mut skips)?;
            } else {
                let out = self.alloc();
                self.expr(body, out)?;
                item = out;
            }
        }
        match name {
            "sum" => match res_ty {
                Ty::Float(ft) => {
                    self.emit_at(Op::FBin(IntOp::Add, ft, acc, acc, item), name_pos);
                }
                Ty::Int(rt) => {
                    self.emit_at(Op::IBin(IntOp::Add, rt, acc, acc, item), name_pos);
                }
                _ => unreachable!(),
            },
            "count" => {
                self.emit_at(Op::IBinK(IntOp::Add, IntTy::Usize, acc, acc, 1), name_pos);
            }
            _ => {
                let (ps, body) = consumer_closure.unwrap();
                let mut fail = vec![];
                if name == "fold" {
                    self.pat(&ps[0].pat, acc, &mut fail)?;
                    self.pat(&ps[1].pat, item, &mut fail)?;
                } else {
                    self.pat(&ps[0].pat, item, &mut fail)?;
                }
                if !fail.is_empty() {
                    return Err(Diag::new("H900", "internal: refutable closure parameter in fused loop", body.pos));
                }
                let out = self.alloc();
                self.expr(body, out)?;
                if name == "fold" {
                    self.emit(Op::Move(acc, out));
                }
            }
        }
        let cont = self.label();
        for j in skips {
            self.patch(j, cont);
        }
        let mut exit_jumps = vec![exit_j];
        if incl {
            let c = self.alloc();
            self.emit(Op::ICmp(CmpOp::Eq, ity, c, ctr, end));
            exit_jumps.push(self.emit(Op::JmpIf(c, 0)));
        }
        self.emit(Op::IBinK(IntOp::Add, ity, ctr, ctr, 1));
        self.emit(Op::Jmp(start as u32));
        let exit = self.label();
        for j in exit_jumps {
            self.patch(j, exit);
        }
        self.st.next = bmark;
        if name == "for_each" {
            self.unit(dst);
        } else {
            self.emit(Op::Move(dst, acc));
        }
        self.st.next = mark;
        Ok(true)
    }

    /// Type of a closure parameter pattern's binding, when it is a plain binding.
    fn pat_ty(&self, p: &Pat) -> Option<Ty> {
        let inner = match &p.kind {
            PatKind::Ref(i, _) => i,
            _ => p,
        };
        let lid = *self.ck.t.binds.get(&inner.id)?;
        Some(self.ck.t.locals[lid as usize].ty.clone())
    }

    fn iter_kind(&self, t: &Ty) -> u32 {
        match t {
            Ty::App(Con::Range, a) | Ty::App(Con::RangeInclusive, a) => match &a[0] {
                Ty::Int(i) => 1 + i.code(),
                Ty::Char => 100,
                _ => 0,
            },
            _ => 0,
        }
    }

    fn struct_lit(&mut self, e: &Expr, fields: &[(String, Expr, Pos)], base: Option<&Expr>, dst: Reg) -> CResult<()> {
        let res = self.ck.t.res.get(&e.id).cloned();
        let (tag, var) = match &res {
            Some(Res::StructCtor(a)) => (None, &self.ck.adts[*a as usize].variants[0]),
            Some(Res::Variant(VariantRef::Adt(a, i))) => (Some(*i), &self.ck.adts[*a as usize].variants[*i as usize]),
            _ => return Err(Diag::new("H900", "internal: unresolved struct literal", e.pos)),
        };
        let names: Vec<String> = var.fields.iter().map(|f| f.0.clone()).collect();
        let n = names.len() as u32;
        // evaluate in source order
        let tmp = self.alloc_n(fields.len().max(1) as u32);
        for (i, (_, fe, _)) in fields.iter().enumerate() {
            self.expr_move(fe, tmp + i as u32)?;
        }
        let b = match base {
            Some(be) => {
                let r = self.alloc();
                self.expr(be, r)?;
                Some(r)
            }
            None => None,
        };
        let out = self.alloc_n(n.max(1));
        for (k, name) in names.iter().enumerate() {
            match fields.iter().position(|f| &f.0 == name) {
                Some(i) => {
                    self.emit(Op::Take(out + k as u32, tmp + i as u32));
                }
                None => {
                    let br = b.unwrap();
                    self.emit(Op::Field(out + k as u32, br, k as u32));
                }
            }
        }
        match tag {
            Some(t) => self.emit(Op::MakeEnum(dst, t, out, n)),
            None => self.emit(Op::MakeTuple(dst, out, n)),
        };
        Ok(())
    }

    fn find_loop(&self, label: &Option<String>) -> usize {
        for i in (0..self.st.loops.len()).rev() {
            match label {
                None => return i,
                Some(l) if self.st.loops[i].label.as_ref() == Some(l) => return i,
                _ => {}
            }
        }
        0
    }

    /// Condition of `if`/`while`: jumps to `fail` when false / pattern fails.
    fn cond(&mut self, c: &Expr, fail: &mut Vec<usize>) -> CResult<()> {
        if let ExprKind::Let(p, scrut) = &c.kind {
            let mut owning = false;
            let src = if has_ref_mut_binding(p) {
                self.place_ref(scrut)?
            } else {
                let t = self.alloc();
                let moves = binds_by_value(p);
                self.scrutinee_into(scrut, t, moves)?;
                if self.owned_scrutinee(scrut) {
                    self.st.cond_temp = Some(t);
                    owning = moves;
                }
                t
            };
            let saved_ob = std::mem::replace(&mut self.st.owning_bind, owning);
            let r = self.pat(p, src, fail);
            self.st.owning_bind = saved_ob;
            r?;
            if owning {
                self.emit(Op::Unit(src));
            }
            return Ok(());
        }
        if let ExprKind::Binary(op, l, rhs) = &c.kind {
            if *op == BinOp::And {
                self.cond(l, fail)?;
                return self.cond(rhs, fail);
            }
            if *op == BinOp::Or {
                let mut ok = vec![];
                self.cond_true(l, &mut ok)?;
                self.cond(rhs, fail)?;
                let l2 = self.label();
                self.patch_all(&ok, l2);
                return Ok(());
            }
            if let (Some(cop), Ty::Int(IntTy::Usize)) = (cmp_op(*op), self.ty(l.id)) {
                // `i < v.len()`: one instruction reads the length and branches
                if let ExprKind::MethodCall { recv, name, args: margs, .. } = &rhs.kind {
                    let len_of = matches!(self.ck.t.res.get(&rhs.id), Some(Res::Method { target: MethodTarget::Native(k, _), .. }) if k.as_str() == "slice.len" || k.as_str() == "str.len");
                    if name.as_str() == "len" && margs.is_empty() && len_of {
                        let saved = self.st.pos;
                        self.st.pos = c.pos;
                        let a = self.expr_tmp(l)?;
                        let v = self.expr_tmp(recv)?;
                        let j = self.emit(Op::JmpLenNot(cop, a, v, 0));
                        self.st.pos = saved;
                        fail.push(j);
                        return Ok(());
                    }
                }
            }
            if let (Some(cop), Ty::Int(it)) = (cmp_op(*op), self.ty(l.id)) {
                let saved = self.st.pos;
                self.st.pos = c.pos;
                let a = self.expr_tmp(l)?;
                let j = match self.imm_of(rhs, it) {
                    Some(k) => self.emit(Op::JmpICmpKNot(cop, it, a, k, 0)),
                    None => {
                        let b = self.expr_tmp(rhs)?;
                        self.emit(Op::JmpICmpNot(cop, it, a, b, 0))
                    }
                };
                self.st.pos = saved;
                fail.push(j);
                return Ok(());
            }
            if let (Some(cop), Ty::Float(_)) = (cmp_op(*op), self.ty(l.id)) {
                let j = self.float_cmp_jump(c, cop, l, rhs, false)?;
                fail.push(j);
                return Ok(());
            }
            if let (Some(cop), Ty::Char) = (cmp_op(*op), self.ty(l.id)) {
                let j = self.char_cmp_jump(c, cop, l, rhs, false)?;
                fail.push(j);
                return Ok(());
            }
        }
        let r = self.alloc();
        self.expr(c, r)?;
        let j = self.emit(Op::JmpIfNot(r, 0));
        fail.push(j);
        Ok(())
    }

    /// `l op rhs` on floats as one compare-and-branch that jumps when the
    /// comparison's result equals `when`; the jump target is patched later.
    /// A compare-and-branch on chars: jumps when `l cop rhs` equals `when`;
    /// a char literal on the right is an immediate.
    fn char_cmp_jump(&mut self, c: &Expr, cop: CmpOp, l: &Expr, rhs: &Expr, when: bool) -> CResult<usize> {
        let saved = self.st.pos;
        self.st.pos = c.pos;
        let a = self.expr_tmp(l)?;
        let j = match &rhs.kind {
            ExprKind::Lit(Lit::Char(ch)) if !self.ck.t.coerce.contains_key(&rhs.id) => self.emit(Op::JmpCCmpK(cop, when, a, *ch as u32, 0)),
            _ => {
                let b = self.expr_tmp(rhs)?;
                self.emit(Op::JmpCCmp(cop, when, a, b, 0))
            }
        };
        self.st.pos = saved;
        Ok(j)
    }

    fn float_cmp_jump(&mut self, c: &Expr, cop: CmpOp, l: &Expr, rhs: &Expr, when: bool) -> CResult<usize> {
        let saved = self.st.pos;
        self.st.pos = c.pos;
        let a = self.expr_tmp(l)?;
        let k = match &rhs.kind {
            ExprKind::Lit(Lit::Float(..)) | ExprKind::Lit(Lit::Int(..)) if !self.ck.t.coerce.contains_key(&rhs.id) => {
                let t = self.alloc();
                self.expr(rhs, t)?;
                // the literal was just emitted as a constant load: use the constant directly
                match self.st.code.last() {
                    Some(Op::Const(r, k)) if *r == t => {
                        let k = *k;
                        self.st.code.pop();
                        self.st.spans.pop();
                        if let Some(f) = self.st.fuel_at {
                            if let Op::Fuel(n) = &mut self.st.code[f] {
                                *n -= 1;
                            }
                        }
                        Some(k)
                    }
                    _ => {
                        let j = self.emit(Op::JmpFCmp(cop, when, a, t, 0));
                        self.st.pos = saved;
                        return Ok(j);
                    }
                }
            }
            _ => None,
        };
        let j = match k {
            Some(k) => self.emit(Op::JmpFCmpK(cop, when, a, k, 0)),
            None => {
                let b = self.expr_tmp(rhs)?;
                self.emit(Op::JmpFCmp(cop, when, a, b, 0))
            }
        };
        self.st.pos = saved;
        Ok(j)
    }

    /// Jump to `ok` when the condition holds (falls through otherwise).
    fn cond_true(&mut self, c: &Expr, ok: &mut Vec<usize>) -> CResult<()> {
        if let ExprKind::Binary(op, l, rhs) = &c.kind {
            if *op == BinOp::Or {
                self.cond_true(l, ok)?;
                return self.cond_true(rhs, ok);
            }
            if *op == BinOp::And {
                let mut f = vec![];
                self.cond(l, &mut f)?;
                self.cond_true(rhs, ok)?;
                let l2 = self.label();
                self.patch_all(&f, l2);
                return Ok(());
            }
            if let (Some(cop), Ty::Int(it)) = (cmp_op(*op), self.ty(l.id)) {
                let neg = match cop {
                    CmpOp::Eq => CmpOp::Ne,
                    CmpOp::Ne => CmpOp::Eq,
                    CmpOp::Lt => CmpOp::Ge,
                    CmpOp::Ge => CmpOp::Lt,
                    CmpOp::Le => CmpOp::Gt,
                    CmpOp::Gt => CmpOp::Le,
                };
                let saved = self.st.pos;
                self.st.pos = c.pos;
                let a = self.expr_tmp(l)?;
                let j = match self.imm_of(rhs, it) {
                    Some(k) => self.emit(Op::JmpICmpKNot(neg, it, a, k, 0)),
                    None => {
                        let b = self.expr_tmp(rhs)?;
                        self.emit(Op::JmpICmpNot(neg, it, a, b, 0))
                    }
                };
                self.st.pos = saved;
                ok.push(j);
                return Ok(());
            }
            if let (Some(cop), Ty::Float(_)) = (cmp_op(*op), self.ty(l.id)) {
                let j = self.float_cmp_jump(c, cop, l, rhs, true)?;
                ok.push(j);
                return Ok(());
            }
            if let (Some(cop), Ty::Char) = (cmp_op(*op), self.ty(l.id)) {
                let j = self.char_cmp_jump(c, cop, l, rhs, true)?;
                ok.push(j);
                return Ok(());
            }
        }
        let r = self.alloc();
        self.expr(c, r)?;
        let j = self.emit(Op::JmpIf(r, 0));
        ok.push(j);
        Ok(())
    }

    /// Integer literal usable as an immediate operand for type `t`.
    fn imm_of(&self, e: &Expr, t: IntTy) -> Option<i32> {
        let v: i128 = match &e.kind {
            ExprKind::Lit(Lit::Int(v, _)) => *v as i128,
            ExprKind::Unary(UnOp::Neg, x) => match &x.kind {
                ExprKind::Lit(Lit::Int(v, _)) => -(*v as i128),
                _ => return None,
            },
            _ => return None,
        };
        if v < t.min() || v > t.max() || v < i32::MIN as i128 || v > i32::MAX as i128 {
            return None;
        }
        Some(v as i32)
    }

    fn match_expr(&mut self, scrut: &Expr, arms: &[Arm], dst: Reg) -> CResult<()> {
        let mark = self.st.next;
        let needs_ref = arms.iter().any(|a| has_ref_mut_binding(&a.pat));
        let owned_scrut = !needs_ref && self.owned_scrutinee(scrut);
        let src = if needs_ref {
            self.place_ref(scrut)?
        } else {
            let t = self.alloc();
            self.scrutinee_into(scrut, t, arms.iter().any(|a| binds_by_value(&a.pat)))?;
            t
        };
        let mut ends = vec![];
        for arm in arms {
            let amark = self.st.next;
            let mut fail = vec![];
            let owning = owned_scrut && binds_by_value(&arm.pat);
            self.st.drops.push(vec![]);
            let saved_ob = std::mem::replace(&mut self.st.owning_bind, owning);
            self.pat(&arm.pat, src, &mut fail)?;
            self.st.owning_bind = saved_ob;
            if let Some(g) = &arm.guard {
                let gr = self.alloc();
                self.expr(g, gr)?;
                let j = self.emit(Op::JmpIfNot(gr, 0));
                fail.push(j);
            }
            if owning {
                // the bindings own the value now
                self.emit(Op::Unit(src));
            }
            self.expr(&arm.body, dst)?;
            let scope = self.st.drops.pop().unwrap_or_default();
            for r in scope.into_iter().rev() {
                if r != dst {
                    self.emit(Op::Drop(r));
                }
            }
            let j = self.emit(Op::Jmp(0));
            ends.push(j);
            let next = self.label();
            self.patch_all(&fail, next);
            self.st.next = amark;
        }
        self.emit(Op::Unreachable);
        let end = self.label();
        self.patch_all(&ends, end);
        if owned_scrut {
            self.emit(Op::Drop(src));
        }
        self.st.next = mark.max(dst + 1);
        Ok(())
    }

    /// A call result that owns Rc/cells (not a reference into something else).
    fn owned_temp(&mut self, e: &Expr) -> bool {
        if !matches!(e.kind, ExprKind::Call(..) | ExprKind::MethodCall { .. }) || self.ck.t.borrowed.contains(&e.id) {
            return false;
        }
        let t = self.ty(e.id);
        self.needs_drop(&t)
    }

    /// Scrutinee that owns Rc/cells: a temporary from a call, or an owned local.
    fn owned_scrutinee(&mut self, scrut: &Expr) -> bool {
        let t = self.ty(scrut.id);
        if !self.needs_drop(&t) {
            return false;
        }
        match &scrut.kind {
            ExprKind::Call(..) | ExprKind::MethodCall { .. } => self.owned_temp(scrut),
            ExprKind::Path(_) => match self.ck.t.res.get(&scrut.id) {
                Some(Res::Local(lid)) => self.ck.t.locals[*lid as usize].owned,
                _ => false,
            },
            _ => false,
        }
    }

    /// Evaluate a scrutinee; an owned local whose value is moved into bindings is taken.
    fn scrutinee_into(&mut self, scrut: &Expr, t: Reg, moves: bool) -> CResult<()> {
        if moves && self.owned_scrutinee(scrut) {
            if let Some(reg) = self.plain_local(scrut) {
                self.emit(Op::Take(t, reg));
                return Ok(());
            }
        }
        self.expr(scrut, t)
    }

    fn for_loop(&mut self, p: &Pat, it: &Expr, body: &Block, label: &Option<String>, dst: Reg) -> CResult<()> {
        if self.try_iter_mut_loop(p, it, body, label, dst)? {
            return Ok(());
        }
        let mark = self.st.next;
        let it_ty = self.ty(it.id);
        // fast path: integer ranges with both bounds
        if let ExprKind::Range(Some(lo), Some(hi), incl) = &it.kind {
            if let Ty::App(_, a) = &it_ty {
                if let Ty::Int(ity) = a[0] {
                    let ctr = self.alloc();
                    let end = self.alloc();
                    self.expr(lo, ctr)?;
                    self.expr(hi, end)?;
                    let c = self.alloc();
                    let start = self.label();
                    let exit_j = self.emit(Op::JmpICmpNot(if *incl { CmpOp::Le } else { CmpOp::Lt }, ity, ctr, end, 0));
                    self.st.loops.push(LoopCx {
                        drop_depth: self.st.drops.len(),
                        label: label.clone(),
                        result: None,
                        breaks: vec![],
                        continues: vec![],
                        cont_target: None,
                    });
                    let bmark = self.st.next;
                    let mut fail = vec![];
                    self.pat(p, ctr, &mut fail)?;
                    let t = self.alloc();
                    let saved_d = self.st.discard.replace(t);
                    self.block(body, t)?;
                    self.st.discard = saved_d;
                    self.st.next = bmark;
                    let cont = self.label();
                    if *incl {
                        self.emit(Op::ICmp(CmpOp::Eq, ity, c, ctr, end));
                        let j = self.emit(Op::JmpIf(c, 0));
                        self.st.loops.last_mut().unwrap().breaks.push(j);
                    }
                    self.emit(Op::IBinK(IntOp::Add, ity, ctr, ctr, 1));
                    self.emit(Op::Jmp(start as u32));
                    let exit = self.label();
                    let cx = self.st.loops.pop().unwrap();
                    self.patch(exit_j, exit);
                    self.patch_all(&cx.breaks, exit);
                    self.patch_all(&cx.continues, cont);
                    self.patch_all(&fail, exit);
                    self.st.next = mark;
                    self.unit(dst);
                    return Ok(());
                }
            }
        }
        let src = self.alloc();
        if let ExprKind::Ref(true, inner) = &it.kind {
            let r = self.place_ref(inner)?;
            self.emit(Op::Move(src, r));
        } else {
            self.expr(it, src)?;
        }
        let iter = self.alloc();
        // an iterable already turned into an iterator by a coercion (`I: IntoIterator`)
        let kind = if self.ck.t.coerce.contains_key(&it.id) { 0 } else { self.iter_kind(&it_ty) };
        self.emit(Op::IntoIter(iter, src, kind));
        let item = self.alloc();
        let start = self.label();
        let next_j = self.emit(Op::IterNext(item, iter, 0));
        self.st.loops.push(LoopCx {
            drop_depth: self.st.drops.len(),
            label: label.clone(),
            result: None,
            breaks: vec![],
            continues: vec![],
            cont_target: Some(start),
        });
        let bmark = self.st.next;
        let mut fail = vec![];
        self.pat(p, item, &mut fail)?;
        let t = self.alloc();
        let saved_d = self.st.discard.replace(t);
        self.block(body, t)?;
        self.st.discard = saved_d;
        self.st.next = bmark;
        self.emit(Op::Jmp(start as u32));
        let exit = self.label();
        let cx = self.st.loops.pop().unwrap();
        self.patch(next_j, exit);
        self.patch_all(&cx.breaks, exit);
        self.patch_all(&fail, exit);
        self.st.next = mark;
        self.unit(dst);
        Ok(())
    }

    fn local_of(&self, e: &Expr) -> Option<LocalId> {
        match (&e.kind, self.ck.t.res.get(&e.id)) {
            (ExprKind::Path(_), Some(Res::Local(lid))) => Some(*lid),
            _ => None,
        }
    }

    /// A path to a lowered `iter_mut` binding.
    fn alias_path(&self, e: &Expr) -> bool {
        matches!(self.local_of(e), Some(l) if self.alias.contains(&l))
    }

    /// Can a value of this (checker-form) type hold a `&mut` reference,
    /// looking into user types too? Unknown cases count as yes.
    fn ty_has_mut_ref(&self, t: &Ty, depth: u32) -> bool {
        if depth > 8 {
            return true;
        }
        let adt_has = |a: AdtId| match self.ck.adts.get(a as usize) {
            Some(d) => d.variants.iter().any(|v| v.fields.iter().any(|f| self.ty_has_mut_ref(&f.1, depth + 1))),
            None => true,
        };
        match t {
            Ty::Ref(true, _) | Ty::Dyn(_) | Ty::Fn(..) | Ty::Var(_) => true,
            Ty::Ref(false, i) | Ty::Array(i, _) => self.ty_has_mut_ref(i, depth + 1),
            Ty::Tuple(ts) | Ty::App(_, ts) => ts.iter().any(|t| self.ty_has_mut_ref(t, depth + 1)),
            Ty::Adt(a) => adt_has(*a),
            Ty::Inst(a, ts) => ts.iter().any(|t| self.ty_has_mut_ref(t, depth + 1)) || adt_has(*a),
            // a generic field: its argument is checked at the `Inst`
            Ty::Param(_) => false,
            _ => false,
        }
    }

    /// P3: `for p in v.iter_mut() { body }` over an owned local `Vec`/array
    /// becomes an index loop that moves each element into p's register for
    /// the iteration and back at its end (and on `break`/`continue`): no
    /// `Place` per element, and `p.f`, `p.f = ..`, `*p`, `p.m(..)` act on
    /// the value directly. `v` is mutably borrowed for the whole loop, so
    /// the hole is not observable. The body may use `p` only in ways that
    /// cannot let a reference to p's register outlive the iteration;
    /// otherwise the general path is used.
    fn try_iter_mut_loop(&mut self, p: &Pat, it: &Expr, body: &Block, label: &Option<String>, dst: Reg) -> CResult<bool> {
        let recv = match &it.kind {
            ExprKind::MethodCall { recv, name, args, .. } if name == "iter_mut" && args.is_empty() => recv,
            _ => return Ok(false),
        };
        if self.native_method(it).as_deref() != Some("slice.iter_mut") {
            return Ok(false);
        }
        let v_lid = match self.local_of(recv) {
            Some(l) => l,
            None => return Ok(false),
        };
        // the local itself must own the vector (not a `&mut Vec`)
        let v_ty = match self.ck.t.raw_locals.get(v_lid as usize) {
            Some(t) => self.rt(&t.clone()),
            None => return Ok(false),
        };
        if !self.ck.t.locals[v_lid as usize].owned || !matches!(v_ty, Ty::App(Con::Vec, _) | Ty::Array(..)) {
            return Ok(false);
        }
        let vreg = match self.st.locals.get(&v_lid) {
            Some(Slot::Reg(r)) => *r,
            _ => return Ok(false),
        };
        let p_lid = match &p.kind {
            PatKind::Ident { by_ref: ByRef::No, sub: None, .. } => match self.ck.t.binds.get(&p.id) {
                Some(l) => *l,
                None => return Ok(false),
            },
            _ => return Ok(false),
        };
        let mut w = AliasWalk { c: self, p: p_lid, v: v_lid, label: label.clone(), ok: true };
        w.block(body);
        if !w.ok {
            return Ok(false);
        }
        let mark = self.st.next;
        let len = self.alloc();
        let i = self.alloc();
        let preg = self.alloc();
        self.emit_at(Op::Len(len, vreg), it.pos);
        self.emit(Op::Int(i, 0));
        let start = self.label();
        let exit_j = self.emit(Op::JmpICmpNot(CmpOp::Lt, IntTy::Usize, i, len, 0));
        self.emit(Op::TakeElem(preg, vreg, i));
        self.st.locals.insert(p_lid, Slot::Reg(preg));
        self.alias.push(p_lid);
        self.st.loops.push(LoopCx {
            drop_depth: self.st.drops.len(),
            label: label.clone(),
            result: None,
            breaks: vec![],
            continues: vec![],
            cont_target: None,
        });
        let bmark = self.st.next;
        let t = self.alloc();
        let saved_d = self.st.discard.replace(t);
        let r = self.block(body, t);
        self.st.discard = saved_d;
        self.alias.pop();
        r?;
        self.st.next = bmark;
        let cont = self.label();
        self.emit(Op::PutElem(vreg, i, preg));
        self.emit(Op::IBinK(IntOp::Add, IntTy::Usize, i, i, 1));
        self.emit(Op::Jmp(start as u32));
        let brk = self.label();
        self.emit(Op::PutElem(vreg, i, preg));
        let exit = self.label();
        let cx = self.st.loops.pop().unwrap();
        self.patch(exit_j, exit);
        self.patch_all(&cx.breaks, brk);
        self.patch_all(&cx.continues, cont);
        self.st.next = mark;
        self.unit(dst);
        Ok(true)
    }

    fn closure(&mut self, e: &Expr, dst: Reg) -> CResult<()> {
        let saved_fn = self.cur_fn.take();
        let r = self.closure_inner(e, dst);
        self.cur_fn = saved_fn;
        r
    }

    fn closure_inner(&mut self, e: &Expr, dst: Reg) -> CResult<()> {
        let (params, body) = match &e.kind {
            ExprKind::Closure { params, body, .. } => (params, body),
            _ => unreachable!(),
        };
        let info = self.ck.t.closures.get(&e.id).cloned().ok_or_else(|| Diag::new("H900", "internal: closure info", e.pos))?;
        let np = params.len() as u32;
        let nc = info.captures.len() as u32;
        // capture values in the enclosing function
        let caps = self.alloc_n(nc.max(1));
        for (i, (lid, mutated)) in info.captures.iter().enumerate() {
            let by_ref = *mutated && !info.is_move;
            let slot = self.local_slot(*lid);
            let r = caps + i as u32;
            match (slot, by_ref) {
                (Slot::Reg(o), true) => {
                    self.emit(Op::RefLocal(r, o));
                }
                (Slot::RefCap(o), true) => {
                    self.emit(Op::Move(r, o));
                }
                (Slot::Reg(o), false) => {
                    let l = &self.ck.t.locals[*lid as usize];
                    if info.is_move && l.owned && self.needs_drop(&l.ty) {
                        // moved into the closure: the closure owns it now
                        self.emit(Op::Take(r, o));
                    } else {
                        self.emit(Op::Move(r, o));
                    }
                }
                (Slot::RefCap(o), false) => {
                    self.emit(Op::Load(r, o));
                }
            }
        }
        let owns = info.is_move
            && info.captures.iter().any(|(lid, _)| {
                let l = &self.ck.t.locals[*lid as usize];
                l.owned && self.needs_drop(&l.ty)
            });
        let writeback = (info.is_move && info.captures.iter().any(|c| c.1)) as u8 | if owns { 2 } else { 0 };
        let fid = self.new_func(format!("<closure {}:{}>", e.pos.line, e.pos.col), np);
        let saved = self.begin_fn(np, e.pos);
        self.st.next = np + nc;
        self.st.max = np + nc;
        for (i, (lid, mutated)) in info.captures.iter().enumerate() {
            let by_ref = *mutated && !info.is_move;
            let r = np + i as u32;
            self.st.locals.insert(*lid, if by_ref { Slot::RefCap(r) } else { Slot::Reg(r) });
        }
        let ps: Vec<Pat> = params.iter().map(|p| p.pat.clone()).collect();
        let mut owned = vec![];
        for (i, p) in ps.iter().enumerate() {
            self.bind_param(p, i as u32)?;
            if let Some(&lid) = self.ck.t.binds.get(&p.id) {
                let l = &self.ck.t.locals[lid as usize];
                if l.owned && self.needs_drop(&l.ty) {
                    owned.push(i as u32);
                }
            }
        }
        self.st.drops = vec![owned];
        let d = self.alloc();
        let body = (**body).clone();
        self.expr_move(&body, d)?;
        self.emit_drops_to(0, Some(d));
        self.emit(Op::Ret(d));
        self.end_fn(fid, saved);
        self.emit(Op::MakeClosure(dst, fid, caps, nc, writeback));
        Ok(())
    }

    // ------------------------------------------------------------ patterns

    fn pat(&mut self, p: &Pat, src: Reg, fail: &mut Vec<usize>) -> CResult<()> {
        let saved = self.st.pos;
        self.st.pos = p.pos;
        let r = self.pat_inner(p, src, fail);
        self.st.pos = saved;
        r
    }

    fn test_tag(&mut self, src: Reg, tag: u32, fail: &mut Vec<usize>) {
        let c = self.alloc();
        self.emit(Op::IsTag(c, src, tag));
        let j = self.emit(Op::JmpIfNot(c, 0));
        fail.push(j);
    }

    fn test_eq(&mut self, src: Reg, val: Reg, t: &Ty, fail: &mut Vec<usize>) {
        let c = self.alloc();
        match t {
            Ty::Int(it) => self.emit(Op::ICmp(CmpOp::Eq, *it, c, src, val)),
            Ty::Float(_) => self.emit(Op::FCmp(CmpOp::Eq, c, src, val)),
            _ => self.emit(Op::VCmp(CmpOp::Eq, c, src, val)),
        };
        let j = self.emit(Op::JmpIfNot(c, 0));
        fail.push(j);
    }

    fn pat_res(&mut self, p: &Pat, res: &Res, src: Reg, fail: &mut Vec<usize>) -> CResult<()> {
        let t = self.ty(p.id);
        match res {
            Res::Variant(VariantRef::Adt(_, i)) | Res::Variant(VariantRef::Builtin(_, i)) => {
                let single = matches!(&t, Ty::Adt(a) if self.adts[*a as usize].variants.len() == 1);
                if !single {
                    self.test_tag(src, *i, fail);
                }
            }
            Res::StructCtor(_) => {}
            Res::Const(c) => {
                let ex = self.ck.consts[*c as usize].expr.clone();
                let v = self.alloc();
                self.expr(&ex, v)?;
                self.test_eq(src, v, &t, fail);
            }
            Res::NumConst(c) => {
                let v = self.alloc();
                self.num_const(c, v);
                self.test_eq(src, v, &t, fail);
            }
            _ => return Err(Diag::new("H900", "internal: bad pattern path", p.pos)),
        }
        Ok(())
    }

    fn seq_pats(&mut self, ps: &[Pat], src: Reg, n_total: Option<usize>, fail: &mut Vec<usize>) -> CResult<()> {
        let rest = ps.iter().position(|x| matches!(x.kind, PatKind::Rest));
        for (i, sp) in ps.iter().enumerate() {
            if matches!(sp.kind, PatKind::Wild | PatKind::Rest) {
                continue;
            }
            let idx = match rest {
                Some(r) if i > r => n_total.unwrap_or(ps.len()) - (ps.len() - i),
                _ => i,
            };
            let t = self.alloc();
            self.emit(Op::Proj(t, src, idx as u32));
            self.pat(sp, t, fail)?;
        }
        Ok(())
    }

    fn pat_inner(&mut self, p: &Pat, src: Reg, fail: &mut Vec<usize>) -> CResult<()> {
        match &p.kind {
            PatKind::Wild | PatKind::Rest => Ok(()),
            PatKind::Ident { sub, .. } => {
                if let Some(res) = self.ck.t.res.get(&p.id).cloned() {
                    return self.pat_res(p, &res, src, fail);
                }
                if let Some(s) = sub {
                    self.pat(s, src, fail)?;
                }
                let lid = match self.ck.t.binds.get(&p.id) {
                    Some(l) => *l,
                    None => return Err(Diag::new("H900", "internal: unbound pattern variable", p.pos)),
                };
                let slot = self.local_slot(lid);
                if self.st.owning_bind {
                    if let Slot::Reg(r) = slot {
                        let bt = self.ck.t.locals[lid as usize].ty.clone();
                        if self.needs_drop(&bt) {
                            if let Some(sc) = self.st.drops.last_mut() {
                                if !sc.contains(&r) {
                                    sc.push(r);
                                }
                            }
                        }
                    }
                }
                match slot {
                    Slot::Reg(r) => {
                        if r != src {
                            self.emit(Op::Move(r, src));
                        }
                    }
                    Slot::RefCap(r) => {
                        self.emit(Op::StoreRef(r, src));
                    }
                }
                Ok(())
            }
            PatKind::Lit(e) => {
                let t = self.ty(p.id);
                let v = self.alloc();
                self.expr(e, v)?;
                self.test_eq(src, v, &t, fail);
                Ok(())
            }
            PatKind::Range(lo, hi, incl) => {
                let t = self.ty(p.id);
                let c = self.alloc();
                if let Some(lo) = lo {
                    let v = self.alloc();
                    self.expr(lo, v)?;
                    match &t {
                        Ty::Int(it) => self.emit(Op::ICmp(CmpOp::Ge, *it, c, src, v)),
                        Ty::Float(_) => self.emit(Op::FCmp(CmpOp::Ge, c, src, v)),
                        _ => self.emit(Op::VCmp(CmpOp::Ge, c, src, v)),
                    };
                    let j = self.emit(Op::JmpIfNot(c, 0));
                    fail.push(j);
                }
                if let Some(hi) = hi {
                    let v = self.alloc();
                    self.expr(hi, v)?;
                    let op = if *incl { CmpOp::Le } else { CmpOp::Lt };
                    match &t {
                        Ty::Int(it) => self.emit(Op::ICmp(op, *it, c, src, v)),
                        Ty::Float(_) => self.emit(Op::FCmp(op, c, src, v)),
                        _ => self.emit(Op::VCmp(op, c, src, v)),
                    };
                    let j = self.emit(Op::JmpIfNot(c, 0));
                    fail.push(j);
                }
                Ok(())
            }
            PatKind::Tuple(ps) => {
                let n = match self.ty(p.id) {
                    Ty::Tuple(ts) => Some(ts.len()),
                    _ => None,
                };
                self.seq_pats(ps, src, n, fail)
            }
            PatKind::Path(_) => {
                let res = self.ck.t.res.get(&p.id).cloned().ok_or_else(|| Diag::new("H900", "internal: unresolved pattern", p.pos))?;
                self.pat_res(p, &res, src, fail)
            }
            PatKind::TupleStruct(_, ps) => {
                let res = self.ck.t.res.get(&p.id).cloned().ok_or_else(|| Diag::new("H900", "internal: unresolved pattern", p.pos))?;
                self.pat_res(p, &res, src, fail)?;
                let n = match &res {
                    Res::Variant(VariantRef::Adt(a, i)) => Some(self.ck.adts[*a as usize].variants[*i as usize].fields.len()),
                    Res::StructCtor(a) => Some(self.ck.adts[*a as usize].variants[0].fields.len()),
                    _ => Some(1),
                };
                self.seq_pats(ps, src, n, fail)
            }
            PatKind::Struct(_, fps, _) => {
                let res = self.ck.t.res.get(&p.id).cloned().ok_or_else(|| Diag::new("H900", "internal: unresolved pattern", p.pos))?;
                self.pat_res(p, &res, src, fail)?;
                let names: Vec<String> = match &res {
                    Res::Variant(VariantRef::Adt(a, i)) => {
                        self.ck.adts[*a as usize].variants[*i as usize].fields.iter().map(|f| f.0.clone()).collect()
                    }
                    Res::StructCtor(a) => self.ck.adts[*a as usize].variants[0].fields.iter().map(|f| f.0.clone()).collect(),
                    _ => vec![],
                };
                for (fname, fp) in fps {
                    if matches!(fp.kind, PatKind::Wild) {
                        continue;
                    }
                    let idx = names.iter().position(|n| n == fname).unwrap_or(0);
                    let t = self.alloc();
                    self.emit(Op::Proj(t, src, idx as u32));
                    self.pat(fp, t, fail)?;
                }
                Ok(())
            }
            PatKind::Or(alts) => {
                let mut oks = vec![];
                for (i, alt) in alts.iter().enumerate() {
                    if i + 1 == alts.len() {
                        self.pat(alt, src, fail)?;
                    } else {
                        let mut f2 = vec![];
                        self.pat(alt, src, &mut f2)?;
                        let j = self.emit(Op::Jmp(0));
                        oks.push(j);
                        let l = self.label();
                        self.patch_all(&f2, l);
                    }
                }
                let l = self.label();
                self.patch_all(&oks, l);
                Ok(())
            }
            PatKind::Ref(inner, _) => {
                let t = self.alloc();
                self.emit(Op::ProjDeref(t, src));
                self.pat(inner, t, fail)
            }
            PatKind::Slice(ps) => {
                let rest = ps.iter().position(|x| {
                    matches!(x.kind, PatKind::Rest)
                        || matches!(&x.kind, PatKind::Ident { sub: Some(s), .. } if matches!(s.kind, PatKind::Rest))
                });
                let fixed = ps.len() - rest.is_some() as usize;
                let len = self.alloc();
                self.emit(Op::Len(len, src));
                let k = self.alloc();
                self.emit(Op::Int(k, fixed as i64));
                let c = self.alloc();
                self.emit(Op::ICmp(if rest.is_some() { CmpOp::Ge } else { CmpOp::Eq }, IntTy::Usize, c, len, k));
                let j = self.emit(Op::JmpIfNot(c, 0));
                fail.push(j);
                for (i, sp) in ps.iter().enumerate() {
                    match rest {
                        Some(r) if i == r => {
                            if let PatKind::Ident { .. } = &sp.kind {
                                let t = self.alloc();
                                self.emit(Op::ProjSlice(t, src, r as u32, (ps.len() - r - 1) as u32));
                                // bind the name (the sub-pattern is `..`)
                                let lid = self.ck.t.binds[&sp.id];
                                if let Slot::Reg(reg) = self.local_slot(lid) {
                                    self.emit(Op::Move(reg, t));
                                }
                            }
                        }
                        _ => {
                            if matches!(sp.kind, PatKind::Wild) {
                                continue;
                            }
                            let t = self.alloc();
                            match rest {
                                Some(r) if i > r => self.emit(Op::ProjIndex(t, src, (ps.len() - 1 - i) as u32, true)),
                                _ => self.emit(Op::ProjIndex(t, src, i as u32, false)),
                            };
                            self.pat(sp, t, fail)?;
                        }
                    }
                }
                Ok(())
            }
        }
    }

    // ------------------------------------------------------------ macros

    fn format_args(&mut self, f: &FormatArgs, newline: bool) -> CResult<(u32, Reg)> {
        let n = f.args.len() as u32;
        let base = self.alloc_n(n.max(1));
        for (i, a) in f.args.iter().enumerate() {
            self.expr(a, base + i as u32)?;
            if self.owned_temp(a) {
                self.st.temp_drops.push(base + i as u32);
            }
        }
        let mut pieces = Vec::new();
        for p in &f.pieces {
            match p {
                Piece::Lit(s) => pieces.push(FmtPiece::Lit(s.clone())),
                Piece::Arg(i, spec) => {
                    let t = self.ty(f.args[*i].id);
                    let ty = self.tyid(&t);
                    pieces.push(FmtPiece::Arg { arg: *i as u32, spec: spec.clone(), ty });
                }
            }
        }
        if newline {
            pieces.push(FmtPiece::Lit("\n".into()));
        }
        self.fmts.push(FmtDesc { pieces });
        Ok((self.fmts.len() as u32 - 1, base))
    }

    fn fmt_string(&mut self, f: Option<&FormatArgs>, prefix: &str, default: &str, dst: Reg) -> CResult<()> {
        match f {
            Some(f) => {
                let (fi, base) = self.format_args(f, false)?;
                if prefix.is_empty() {
                    self.emit(Op::Format(dst, fi, base));
                    self.flush_temp_drops();
                } else {
                    let d = &mut self.fmts[fi as usize];
                    d.pieces.insert(0, FmtPiece::Lit(prefix.to_string()));
                    self.emit(Op::Format(dst, fi, base));
                    self.flush_temp_drops();
                }
            }
            None => {
                let k = self.konst(Constant::Str(default.to_owned()));
                self.emit(Op::Const(dst, k));
            }
        }
        Ok(())
    }

    fn macro_call(&mut self, e: &Expr, m: &MacroCall, dst: Reg) -> CResult<()> {
        let pos = e.pos;
        match m {
            MacroCall::Fmt { name, fmt } => match name.as_str() {
                "format" => {
                    let (fi, base) = self.format_args(fmt.as_ref().unwrap(), false)?;
                    self.emit_at(Op::Format(dst, fi, base), pos);
                    self.flush_temp_drops();
                }
                "println" | "print" | "eprintln" | "eprint" => {
                    let nl = name.ends_with("ln");
                    let err = name.starts_with('e');
                    let t = self.alloc();
                    match fmt {
                        Some(f) => {
                            let (fi, base) = self.format_args(f, nl)?;
                            self.emit_at(Op::Format(t, fi, base), pos);
                            self.flush_temp_drops();
                        }
                        None => {
                            let k = self.konst(Constant::Str("\n".into()));
                            self.emit(Op::Const(t, k));
                        }
                    }
                    self.emit(Op::Print(t, err));
                    self.unit(dst);
                }
                _ => {
                    let t = self.alloc();
                    match name.as_str() {
                        "panic" => self.fmt_string(fmt.as_ref(), "", "explicit panic", t)?,
                        "unreachable" => self.fmt_string(
                            fmt.as_ref(),
                            "internal error: entered unreachable code: ",
                            "internal error: entered unreachable code",
                            t,
                        )?,
                        "todo" => self.fmt_string(fmt.as_ref(), "not yet implemented: ", "not yet implemented", t)?,
                        _ => self.fmt_string(fmt.as_ref(), "not implemented: ", "not implemented", t)?,
                    }
                    self.emit_at(Op::Panic(t), pos);
                }
            },
            MacroCall::Write { target, newline, fmt } => {
                let t = self.alloc();
                match fmt {
                    Some(f) => {
                        let (fi, base) = self.format_args(f, *newline)?;
                        self.emit_at(Op::Format(t, fi, base), pos);
                        self.flush_temp_drops();
                    }
                    None => {
                        let k = self.konst(Constant::Str("\n".into()));
                        self.emit(Op::Const(t, k));
                    }
                }
                let base = self.alloc_n(2);
                if let Ty::App(Con::File, _) = strip_all(&self.ty(target.id)) {
                    // `io::Write::write_fmt` on a file: the text, written at once
                    self.expr(target, base)?;
                    self.emit(Op::Move(base + 1, t));
                    let id = self.nat("file.write_all", pos)?;
                    self.emit(Op::Native(id, base, 2, dst, 0));
                    return Ok(());
                }
                let r = self.place_ref(target)?;
                self.emit(Op::Move(base, r));
                self.emit(Op::Move(base + 1, t));
                let id = self.nat("fmt.write_str", pos)?;
                self.emit(Op::Native(id, base, 2, dst, 0));
            }
            MacroCall::Vec(es) => {
                let b = self.alloc_n(es.len().max(1) as u32);
                self.args_into(es, b)?;
                self.emit(Op::MakeVec(dst, b, es.len() as u32));
            }
            MacroCall::VecRepeat(x, n) => self.vec_repeat(x, n, dst)?,
            MacroCall::Assert { cond, text, fmt } => {
                let c = self.alloc();
                self.expr(cond, c)?;
                let j = self.emit(Op::JmpIf(c, 0));
                let t = self.alloc();
                match fmt {
                    Some(f) => self.fmt_string(Some(f), "", "", t)?,
                    None => {
                        let k = self.konst(Constant::Str(format!("assertion failed: {}", text)));
                        self.emit(Op::Const(t, k));
                    }
                }
                self.emit_at(Op::Panic(t), pos);
                let ok = self.label();
                self.patch(j, ok);
                self.unit(dst);
            }
            MacroCall::AssertCmp { eq, left, right, fmt } => {
                let n = if fmt.is_some() { 3 } else { 2 };
                let b = self.alloc_n(n);
                self.expr(left, b)?;
                self.expr(right, b + 1)?;
                let lt = self.ty(left.id);
                let c = self.alloc();
                let op = if *eq { CmpOp::Eq } else { CmpOp::Ne };
                match &lt {
                    Ty::Int(it) => self.emit(Op::ICmp(op, *it, c, b, b + 1)),
                    Ty::Float(_) => self.emit(Op::FCmp(op, c, b, b + 1)),
                    _ => self.emit(Op::VCmp(op, c, b, b + 1)),
                };
                let j = self.emit(Op::JmpIf(c, 0));
                if let Some(f) = fmt {
                    self.fmt_string(Some(f), "", "", b + 2)?;
                }
                let id = self.nat(if *eq { "panic.assert_eq" } else { "panic.assert_ne" }, pos)?;
                let ax = self.tyid(&lt);
                self.emit_at(Op::Native(id, b, n, dst, ax), pos);
                let ok = self.label();
                self.patch(j, ok);
                self.unit(dst);
            }
            MacroCall::Matches(x, p, g) => {
                let src = self.alloc();
                self.expr(x, src)?;
                let mut fail = vec![];
                self.pat(p, src, &mut fail)?;
                if let Some(g) = g {
                    let gr = self.alloc();
                    self.expr(g, gr)?;
                    let j = self.emit(Op::JmpIfNot(gr, 0));
                    fail.push(j);
                }
                let kt = self.konst(Constant::Bool(true));
                self.emit(Op::Const(dst, kt));
                let j = self.emit(Op::Jmp(0));
                let l = self.label();
                self.patch_all(&fail, l);
                let kf = self.konst(Constant::Bool(false));
                self.emit(Op::Const(dst, kf));
                let end = self.label();
                self.patch(j, end);
            }
        }
        Ok(())
    }
}

/// Checks the body of a lowered `iter_mut` loop (see `try_iter_mut_loop`):
/// `p` may appear only under a field access, `*p`, or as a method receiver
/// whose result holds no reference; never bare, under `&mut`, in a closure,
/// or with `return`/`?`/labels leaving the loop; `v` may not appear at all.
struct AliasWalk<'c, 'a> {
    c: &'c mut Compiler<'a>,
    p: LocalId,
    v: LocalId,
    label: Option<String>,
    ok: bool,
}

impl AliasWalk<'_, '_> {
    /// `p`, `p.f`, `p.f.g`, `*p`, `p.v[i]` (index expressions are walked).
    fn rooted(&mut self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Path(_) => self.c.local_of(e) == Some(self.p),
            ExprKind::Field(b, _) | ExprKind::TupleField(b, _) | ExprKind::Unary(UnOp::Deref, b) => self.rooted(b),
            ExprKind::Index(b, i, _) if self.rooted(b) => {
                self.expr(i);
                true
            }
            _ => false,
        }
    }

    fn bare(&self, e: &Expr) -> bool {
        self.c.local_of(e) == Some(self.p)
    }

    fn block(&mut self, b: &Block) {
        for st in &b.stmts {
            match st {
                Stmt::Let { pat, init, els, .. } => {
                    self.pat(pat);
                    if let Some(e) = init {
                        self.expr(e);
                    }
                    if let Some(b) = els {
                        self.block(b);
                    }
                }
                Stmt::Expr(e, _) => self.expr(e),
                Stmt::Empty => {}
            }
        }
        if let Some(t) = &b.tail {
            self.expr(t);
        }
    }

    fn pat(&mut self, p: &Pat) {
        if format!("{:?}", p.kind).contains("RefMut") {
            self.ok = false;
        }
    }

    fn fmt(&mut self, f: &Option<FormatArgs>) {
        if let Some(f) = f {
            for a in &f.args {
                self.expr(a);
            }
        }
    }

    fn expr(&mut self, e: &Expr) {
        if !self.ok {
            return;
        }
        match &e.kind {
            ExprKind::Lit(_) => {}
            ExprKind::Path(_) => {
                if let Some(l) = self.c.local_of(e) {
                    if l == self.p || l == self.v {
                        self.ok = false;
                    }
                }
            }
            ExprKind::Field(..) | ExprKind::TupleField(..) | ExprKind::Unary(UnOp::Deref, _) | ExprKind::Index(..)
                if !self.bare(e) && self.rooted(e) => {}
            ExprKind::Unary(_, x) | ExprKind::Cast(x, _) | ExprKind::Field(x, _) | ExprKind::TupleField(x, _) => self.expr(x),
            ExprKind::Ref(m, x) => {
                if *m && self.rooted(x) {
                    self.ok = false;
                } else if !self.rooted(x) || self.bare(x) {
                    self.expr(x);
                }
            }
            ExprKind::Binary(_, a, b) | ExprKind::Index(a, b, _) | ExprKind::ArrayRepeat(a, b) => {
                self.expr(a);
                self.expr(b);
            }
            ExprKind::Assign(l, r) | ExprKind::AssignOp(_, l, r) => {
                self.expr(l);
                self.expr(r);
            }
            ExprKind::Call(f, args) => {
                self.expr(f);
                args.iter().for_each(|a| self.expr(a));
            }
            ExprKind::MethodCall { recv, args, .. } => {
                if self.rooted(recv) {
                    let bad = match self.c.ck.t.raw_ty.get(&e.id).or_else(|| self.c.ck.t.ty.get(&e.id)) {
                        Some(t) => {
                            let t = self.c.concrete(t);
                            self.c.ty_has_mut_ref(&t, 0)
                        }
                        None => true,
                    };
                    if bad {
                        self.ok = false;
                    }
                } else {
                    self.expr(recv);
                }
                args.iter().for_each(|a| self.expr(a));
            }
            ExprKind::Struct { fields, base, .. } => {
                fields.iter().for_each(|f| self.expr(&f.1));
                if let Some(b) = base {
                    self.expr(b);
                }
            }
            ExprKind::Tuple(xs) | ExprKind::Array(xs) => xs.iter().for_each(|x| self.expr(x)),
            ExprKind::Block(b) | ExprKind::Loop(b, _) => self.block(b),
            ExprKind::If(c, t, el) => {
                self.expr(c);
                self.block(t);
                if let Some(x) = el {
                    self.expr(x);
                }
            }
            ExprKind::Let(p, x) => {
                self.pat(p);
                self.expr(x);
            }
            ExprKind::Match(x, arms) => {
                self.expr(x);
                for a in arms {
                    self.pat(&a.pat);
                    if let Some(g) = &a.guard {
                        self.expr(g);
                    }
                    self.expr(&a.body);
                }
            }
            ExprKind::While(c, b, _) => {
                self.expr(c);
                self.block(b);
            }
            ExprKind::For(p, it, b, _) => {
                self.pat(p);
                self.expr(it);
                self.block(b);
            }
            ExprKind::Break(l, v) => {
                if l.is_some() && *l != self.label {
                    self.ok = false;
                }
                if let Some(v) = v {
                    self.expr(v);
                }
            }
            ExprKind::Continue(l) => {
                if l.is_some() && *l != self.label {
                    self.ok = false;
                }
            }
            ExprKind::Return(_) | ExprKind::Try(_) | ExprKind::Closure { .. } => self.ok = false,
            ExprKind::Range(a, b, _) => {
                if let Some(a) = a {
                    self.expr(a);
                }
                if let Some(b) = b {
                    self.expr(b);
                }
            }
            ExprKind::Macro(m) => match m {
                MacroCall::Fmt { fmt, .. } => self.fmt(fmt),
                MacroCall::Write { target, fmt, .. } => {
                    if !self.rooted(target) || self.bare(target) {
                        self.expr(target);
                    }
                    self.fmt(fmt);
                }
                MacroCall::Vec(xs) => xs.iter().for_each(|x| self.expr(x)),
                MacroCall::VecRepeat(a, b) => {
                    self.expr(a);
                    self.expr(b);
                }
                MacroCall::Assert { cond, fmt, .. } => {
                    self.expr(cond);
                    self.fmt(fmt);
                }
                MacroCall::AssertCmp { left, right, fmt, .. } => {
                    self.expr(left);
                    self.expr(right);
                    self.fmt(fmt);
                }
                MacroCall::Matches(x, p, g) => {
                    self.expr(x);
                    self.pat(p);
                    if let Some(g) = g {
                        self.expr(g);
                    }
                }
            },
        }
    }
}

#[cfg(test)]
mod drop_order_tests {
    /// The compiler's scope-end drops and MIR's `StorageDead`s agree on which
    /// owning user locals are released at scope ends and in which order.
    #[test]
    fn mir_and_compiler_agree_on_scope_drop_order() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/programs");
        let mut files: Vec<_> = std::fs::read_dir(&root).unwrap().map(|e| e.unwrap().path()).collect();
        files.sort();
        let mut checked = 0;
        for f in files {
            let f = if f.is_dir() { f.join("main.hrs") } else { f };
            if f.extension().map(|e| e != "hrs").unwrap_or(true) {
                continue;
            }
            let src = std::fs::read_to_string(&f).unwrap();
            let file = f.to_string_lossy().to_string();
            let ck = match crate::check_file(&src, &file) {
                Ok(ck) => ck,
                Err(_) => continue, // needs `--allow-*` permissions
            };
            let bodies = crate::mir::build_all(&ck);
            let (_, trace) = super::Compiler::new(&ck).compile_traced(&file).unwrap();
            let c = super::Compiler::new(&ck);
            for b in &bodies {
                let fid = match b.fn_id {
                    Some(x) if ck.fns[x as usize].generics.is_empty() => x,
                    _ => continue,
                };
                let owned = |lid: &u32| {
                    let raw = &ck.t.raw_locals[*lid as usize];
                    !matches!(raw, crate::types::Ty::Ref(..)) && c.needs_drop(&ck.t.locals[*lid as usize].ty)
                };
                let mir: Vec<u32> = b.scope_deads.iter().cloned().filter(|l| owned(l)).collect();
                let comp: Vec<u32> = trace.iter().filter(|(g, _)| *g == fid).map(|(_, l)| *l).filter(|l| owned(l)).collect();
                let names = |v: &[u32]| v.iter().map(|l| ck.t.locals[*l as usize].name.clone()).collect::<Vec<_>>();
                assert_eq!(names(&mir), names(&comp), "{}: drop order of `{}` differs (MIR vs compiler)", file, b.name);
                checked += mir.len();
            }
        }
        assert!(checked > 0, "no owning locals with drop glue in the corpus");
    }
}
