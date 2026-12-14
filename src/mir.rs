//! MIR-lite: a control-flow graph over places, built from the checked AST.
//!
//! It is the analysis IR of the borrow checker (`borrowck.rs`). Each function
//! body becomes basic blocks of statements over *places* (a local plus field /
//! deref / index projections); operands say whether they copy or move; rvalues
//! say which operands' loans may flow into the result. Temporaries die at the
//! end of their statement (or of the enclosing block for `let x = &temp`),
//! named locals at the end of their block, as in Rust. Codegen still works on
//! the AST (`compile.rs`).

use std::collections::HashMap;

use crate::ast::*;
use crate::check::{Checked, FnId, LocalId, MethodTarget, Res, TraitRef, VariantRef};
use crate::diag::Pos;
use crate::types::{Con, Ty};

pub type Local = u32;
pub type Bb = u32;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Proj {
    Field(u32),
    Deref,
    Index,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Place {
    pub local: Local,
    pub proj: Vec<Proj>,
}

impl Place {
    pub fn local(l: Local) -> Place {
        Place { local: l, proj: vec![] }
    }
    fn with(&self, p: Proj) -> Place {
        let mut q = self.clone();
        q.proj.push(p);
        q
    }
    pub fn through_deref(&self) -> bool {
        self.proj.iter().any(|p| matches!(p, Proj::Deref | Proj::Index))
    }
}

#[derive(Clone, Debug)]
pub enum Operand {
    Copy(Place),
    Move(Place),
    Const,
}

#[derive(Clone, Debug)]
pub struct Use {
    pub op: Operand,
    pub pos: Pos,
}

impl Use {
    pub fn place(&self) -> Option<&Place> {
        match &self.op {
            Operand::Copy(p) | Operand::Move(p) => Some(p),
            Operand::Const => None,
        }
    }
}

#[derive(Clone, Debug)]
pub enum Rvalue {
    Use(Use),
    /// `&place` / `&mut place`
    Ref {
        mutable: bool,
        place: Place,
        pos: Pos,
    },
    /// a computed value: loans held by `ops[i]` for `i` in `flow`, and by the
    /// locals in `base`, may be held by the result
    Op {
        ops: Vec<Use>,
        flow: Vec<usize>,
        base: Vec<Local>,
    },
}

#[derive(Clone, Debug)]
pub enum Stmt {
    Assign {
        dst: Place,
        rv: Rvalue,
        pos: Pos,
    },
    /// a read that neither moves nor borrows for longer (match scrutinee)
    Read {
        place: Place,
        pos: Pos,
    },
    /// a call may store the loans of `from` behind the `&mut` references held by `via`
    Flow {
        via: Local,
        from: Vec<Local>,
    },
    /// storage of a local ends (scope exit)
    Dead {
        local: Local,
        pos: Pos,
    },
}

#[derive(Clone, Debug)]
pub enum Term {
    Goto(Bb),
    Branch(Vec<Bb>),
    Return { pos: Pos },
    Unreachable,
}

#[derive(Clone, Debug)]
pub struct BlockData {
    pub stmts: Vec<Stmt>,
    pub term: Term,
}

#[derive(Clone, Debug)]
pub struct LocalDecl {
    pub ty: Ty,
    pub name: Option<String>,
    pub temp: bool,
    pub arg: bool,
    /// the value can hold references (loans flow into it)
    pub may_ref: bool,
    /// the value behind the reference(s) can hold references
    pub pointee_may_ref: bool,
    /// a promoted constant (`&5`, `&NULL`): borrows of it are `'static`
    pub promoted: bool,
}

#[derive(Clone, Debug)]
pub struct Body {
    pub name: String,
    pub locals: Vec<LocalDecl>,
    pub blocks: Vec<BlockData>,
    /// the function (None for closure bodies)
    pub fn_id: Option<FnId>,
    /// user locals whose storage ends at a scope end, in lowering (source) order
    pub scope_deads: Vec<LocalId>,
    /// per parameter (self first): may the result borrow from it (from the
    /// signature's lifetimes); `None` = not declared
    pub ret_allowed: Option<Vec<bool>>,
}

pub const RET: Local = 0;

struct LoopFrame {
    label: Option<String>,
    brk: Bb,
    cont: Bb,
    result: Option<Place>,
}

pub struct Builder<'a> {
    ck: &'a Checked,
    body: Body,
    cur: Bb,
    map: HashMap<LocalId, Local>,
    scopes: Vec<Vec<Local>>,
    temps: Vec<Local>,
    /// temporaries of the current statement live until the end of the enclosing block
    extend: bool,
    loops: Vec<LoopFrame>,
    pub closures: Vec<Body>,
    /// locals bound by a simple `let x = ..` (their scope-end deaths are logged in `scope_deads`)
    let_bound: std::collections::HashSet<Local>,
    in_let: bool,
}

/// Build the MIR of every function body (generic ones once), with closures as
/// separate bodies.
pub fn build_all(ck: &Checked) -> Vec<Body> {
    let mut out = Vec::new();
    for (i, f) in ck.fns.iter().enumerate() {
        if !f.has_body {
            continue;
        }
        let mut b = Builder::new(ck, &f.name, &f.raw_ret);
        b.body.fn_id = Some(i as FnId);
        b.body.ret_allowed = f.ret_flow.as_ref().map(|rf| rf.iter().map(|x| *x >= 1).collect());
        b.function(i as FnId);
        let closures = std::mem::take(&mut b.closures);
        out.push(b.body);
        out.extend(closures);
    }
    out
}

impl<'a> Builder<'a> {
    fn new(ck: &'a Checked, name: &str, ret: &Ty) -> Builder<'a> {
        let mut b = Builder {
            ck,
            body: Body {
                name: name.to_string(),
                locals: vec![],
                blocks: vec![BlockData { stmts: vec![], term: Term::Unreachable }],
                fn_id: None,
                scope_deads: vec![],
                ret_allowed: None,
            },
            cur: 0,
            map: HashMap::new(),
            scopes: vec![vec![]],
            temps: vec![],
            extend: false,
            loops: vec![],
            closures: vec![],
            let_bound: Default::default(),
            in_let: false,
        };
        b.new_local(ret.clone(), Some("<return>".into()), false, false);
        b
    }

    // ------------------------------------------------------------ types

    fn ty(&self, id: NodeId) -> Ty {
        self.ck.t.raw_ty.get(&id).cloned().unwrap_or_else(Ty::unit)
    }

    pub fn is_copy(&self, t: &Ty) -> bool {
        match t {
            Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Char | Ty::Never | Ty::Str | Ty::Ref(..) | Ty::Fn(..) | Ty::Var(_) => true,
            Ty::Tuple(ts) => ts.iter().all(|x| self.is_copy(x)),
            Ty::Array(e, _) => self.is_copy(e),
            Ty::App(Con::Option, a) => self.is_copy(&a[0]),
            Ty::App(Con::Ordering, _) => true,
            Ty::App(Con::Duration | Con::Instant | Con::SystemTime, _) => true,
            Ty::App(Con::Path | Con::OsStr | Con::FileType, _) => true,
            Ty::Adt(a) => self.ck.adts[*a as usize].derives.contains("Copy"),
            Ty::Inst(a, args) => self.ck.adts[*a as usize].derives.contains("Copy") && args.iter().all(|x| self.is_copy(x)),
            Ty::Param(p) => self.ck.params[*p as usize].bounds.iter().any(|b| matches!(b, TraitRef::Std(n) if n == "Copy")),
            _ => false,
        }
    }

    pub fn may_ref(&self, t: &Ty) -> bool {
        match t {
            Ty::Ref(..) | Ty::Fn(..) | Ty::Dyn(_) | Ty::Param(_) | Ty::Var(_) | Ty::Str => true,
            Ty::App(Con::Path | Con::OsStr | Con::CowStr | Con::PathDisplay, _) => true,
            Ty::App(Con::Iter, _) | Ty::App(Con::Entry, _) => true,
            Ty::App(_, ts) | Ty::Tuple(ts) => ts.iter().any(|x| self.may_ref(x)),
            Ty::Array(e, _) => self.may_ref(e),
            Ty::Adt(a) => self.ck.adt_refs.get(*a as usize).cloned().unwrap_or(false),
            Ty::Inst(a, args) => self.ck.adt_refs.get(*a as usize).cloned().unwrap_or(false) || args.iter().any(|x| self.may_ref(x)),
            _ => false,
        }
    }

    // ------------------------------------------------------------ building blocks

    fn new_local(&mut self, ty: Ty, name: Option<String>, temp: bool, arg: bool) -> Local {
        let may_ref = self.may_ref(&ty);
        let pointee_may_ref = self.may_ref(ty.strip());
        self.body.locals.push(LocalDecl { ty, name, temp, arg, may_ref, pointee_may_ref, promoted: false });
        self.body.locals.len() as u32 - 1
    }

    fn temp(&mut self, ty: Ty) -> Local {
        let l = self.new_local(ty, None, true, false);
        if self.extend {
            self.scopes.last_mut().unwrap().push(l);
        } else {
            self.temps.push(l);
        }
        l
    }

    fn user_local(&mut self, lid: LocalId) -> Local {
        if let Some(&l) = self.map.get(&lid) {
            return l;
        }
        let info = &self.ck.t.locals[lid as usize];
        let ty = self.ck.t.raw_locals.get(lid as usize).cloned().unwrap_or_else(|| info.ty.clone());
        let l = self.new_local(ty, Some(info.name.clone()), false, false);
        self.map.insert(lid, l);
        l
    }

    /// A pattern binding: the local enters the current scope.
    fn bind_local(&mut self, lid: LocalId) -> Local {
        let fresh = !self.map.contains_key(&lid);
        let l = self.user_local(lid);
        if fresh {
            self.scopes.last_mut().unwrap().push(l);
            if self.in_let {
                self.let_bound.insert(l);
            }
        }
        l
    }

    fn push(&mut self, s: Stmt) {
        self.body.blocks[self.cur as usize].stmts.push(s);
    }

    fn new_block(&mut self) -> Bb {
        self.body.blocks.push(BlockData { stmts: vec![], term: Term::Unreachable });
        self.body.blocks.len() as u32 - 1
    }

    fn term(&mut self, t: Term) {
        self.body.blocks[self.cur as usize].term = t;
    }

    fn goto(&mut self, bb: Bb) {
        self.term(Term::Goto(bb));
    }

    fn assign(&mut self, dst: &Place, rv: Rvalue, pos: Pos) {
        self.push(Stmt::Assign { dst: dst.clone(), rv, pos });
    }

    fn konst(&mut self, dst: &Place, pos: Pos) {
        self.assign(dst, Rvalue::Op { ops: vec![], flow: vec![], base: vec![] }, pos);
    }

    fn push_scope(&mut self) {
        self.scopes.push(vec![]);
    }

    fn pop_scope(&mut self, pos: Pos) {
        let s = self.scopes.pop().unwrap();
        for l in s.into_iter().rev() {
            if self.let_bound.contains(&l) {
                if let Some((&lid, _)) = self.map.iter().find(|(_, &x)| x == l) {
                    self.body.scope_deads.push(lid);
                }
            }
            self.push(Stmt::Dead { local: l, pos });
        }
    }

    // ------------------------------------------------------------ functions

    fn function(&mut self, fid: FnId) {
        let f = &self.ck.fns[fid as usize];
        let mut args = Vec::new();
        if f.decl.self_param.is_some() {
            let ty = f.raw_params.first().cloned().unwrap_or_else(Ty::unit);
            let l = self.new_local(ty, Some("self".into()), false, true);
            if let Some(&lid) = self.ck.t.binds.get(&(u32::MAX - fid)) {
                self.map.insert(lid, l);
            }
        }
        let k0 = if f.decl.self_param.is_some() { 1 } else { 0 };
        for (k, p) in f.decl.params.iter().enumerate() {
            let ty = f.raw_params.get(k0 + k).cloned().unwrap_or_else(Ty::unit);
            match (&p.pat.kind, self.ck.t.binds.get(&p.pat.id)) {
                (PatKind::Ident { by_ref: ByRef::No, sub: None, .. }, Some(&lid)) if !self.ck.t.res.contains_key(&p.pat.id) => {
                    let l = self.new_local(ty, None, false, true);
                    self.body.locals[l as usize].name = Some(self.ck.t.locals[lid as usize].name.clone());
                    self.map.insert(lid, l);
                }
                _ => {
                    let l = self.new_local(ty, None, false, true);
                    args.push((p.pat.clone(), l));
                }
            }
        }
        for (pat, l) in args {
            self.bind_pat(&pat, &Place::local(l), None, pat.pos);
        }
        let body = f.decl.body.clone();
        let end = body.tail.as_ref().map(|t| t.pos).unwrap_or(body.pos);
        self.block_into(&body, &Place::local(RET));
        self.term(Term::Return { pos: end });
    }

    fn closure_body(&mut self, e: &Expr) -> Body {
        let (params, body) = match &e.kind {
            ExprKind::Closure { params, body, .. } => (params, body),
            _ => unreachable!(),
        };
        let info = self.ck.t.closures.get(&e.id);
        let ret = match self.ck.t.raw_ty.get(&e.id) {
            Some(Ty::Fn(_, r)) => (**r).clone(),
            _ => Ty::unit(),
        };
        let mut b = Builder::new(self.ck, &format!("<closure {}:{}>", e.pos.line, e.pos.col), &ret);
        if let Some(info) = info {
            for (lid, _) in &info.captures {
                let ty = self.ck.t.raw_locals.get(*lid as usize).cloned().unwrap_or_else(Ty::unit);
                let l = b.new_local(ty, Some(self.ck.t.locals[*lid as usize].name.clone()), false, true);
                b.map.insert(*lid, l);
            }
        }
        let mut args = Vec::new();
        for p in params {
            let ty = self.ty(p.pat.id);
            let l = b.new_local(ty, None, false, true);
            args.push((p.pat.clone(), l));
        }
        for (pat, l) in args {
            b.bind_pat(&pat, &Place::local(l), None, pat.pos);
        }
        b.expr_into(body, &Place::local(RET));
        b.term(Term::Return { pos: body.pos });
        self.closures.append(&mut b.closures);
        b.body
    }

    // ------------------------------------------------------------ statements

    fn block_into(&mut self, b: &Block, dst: &Place) {
        self.push_scope();
        for s in &b.stmts {
            self.stmt(s);
        }
        match &b.tail {
            Some(e) => self.expr_into(e, dst),
            None => self.konst(dst, b.pos),
        }
        let end = b.tail.as_ref().map(|t| t.pos).unwrap_or(b.pos);
        self.pop_scope(end);
    }

    fn end_temps(&mut self, saved: Vec<Local>, pos: Pos) {
        let ts = std::mem::replace(&mut self.temps, saved);
        for t in ts.into_iter().rev() {
            self.push(Stmt::Dead { local: t, pos });
        }
    }

    fn stmt(&mut self, s: &Stmt0) {
        let saved = std::mem::take(&mut self.temps);
        let pos = match s {
            Stmt0::Let { pos, .. } => *pos,
            Stmt0::Expr(e, _) => e.pos,
            Stmt0::Empty => return self.end_temps(saved, Pos::default()),
        };
        match s {
            Stmt0::Let { pat, init, els, ty, .. } => {
                match init {
                    Some(init) => {
                        // `let x = &temp;` extends the temporary to the enclosing block
                        let extended = matches!(&init.kind, ExprKind::Ref(_, x) if !is_place_expr(self.ck, x));
                        let saved_ext = std::mem::replace(&mut self.extend, extended);
                        let simple = match (&pat.kind, self.ck.t.binds.get(&pat.id)) {
                            (PatKind::Ident { by_ref: ByRef::No, sub: None, .. }, Some(&lid)) if !self.ck.t.res.contains_key(&pat.id) => {
                                Some(lid)
                            }
                            _ => None,
                        };
                        match (simple, els) {
                            (Some(lid), None) => {
                                self.in_let = true;
                                let l = self.bind_local(lid);
                                self.in_let = false;
                                // `let a = r;` with `r: &mut T` and no type written moves `r`
                                // (rustc reborrows only where the type is known: E0382)
                                let moved_ref = ty.is_none()
                                    && matches!(self.ty(init.id), Ty::Ref(true, _))
                                    && !self.ck.t.coerce.contains_key(&init.id);
                                match self.place_expr(init) {
                                    Some(p) if moved_ref && matches!(init.kind, ExprKind::Path(..)) => {
                                        let u = Use { op: Operand::Move(p), pos: init.pos };
                                        self.assign(&Place::local(l), Rvalue::Use(u), init.pos);
                                    }
                                    _ => self.expr_into(init, &Place::local(l)),
                                }
                            }
                            _ => {
                                let src = self.place_or_temp(init);
                                self.extend = saved_ext;
                                if let Some(eb) = els {
                                    let ok = self.new_block();
                                    let fail = self.new_block();
                                    self.push(Stmt::Read { place: src.clone(), pos: init.pos });
                                    self.term(Term::Branch(vec![ok, fail]));
                                    self.cur = fail;
                                    let t = self.temp(Ty::unit());
                                    self.block_into(eb, &Place::local(t));
                                    self.term(Term::Unreachable);
                                    self.cur = ok;
                                }
                                self.bind_pat(pat, &src, None, init.pos);
                            }
                        }
                        self.extend = saved_ext;
                    }
                    None => self.declare_pat(pat),
                }
            }
            Stmt0::Expr(e, _) => {
                let t = self.temp(self.ty(e.id));
                self.expr_into(e, &Place::local(t));
            }
            Stmt0::Empty => {}
        }
        self.end_temps(saved, pos);
    }

    /// `let x;` — bindings without a value.
    fn declare_pat(&mut self, p: &Pat) {
        if let Some(&lid) = self.ck.t.binds.get(&p.id) {
            self.bind_local(lid);
        }
        match &p.kind {
            PatKind::Tuple(ps) => ps.iter().for_each(|x| self.declare_pat(x)),
            PatKind::Ident { sub: Some(s), .. } => self.declare_pat(s),
            _ => {}
        }
    }

    // ------------------------------------------------------------ places and operands

    fn local_of_path(&mut self, e: &Expr) -> Option<Local> {
        match self.ck.t.res.get(&e.id) {
            Some(Res::Local(lid)) => Some(self.user_local(*lid)),
            _ => None,
        }
    }

    /// The place of a place expression (`x`, `x.f`, `x[i]`, `*x`), evaluating
    /// sub-expressions that are not places into temporaries.
    fn place_expr(&mut self, e: &Expr) -> Option<Place> {
        match &e.kind {
            ExprKind::Path(_) => self.local_of_path(e).map(Place::local),
            ExprKind::Field(b, name) => {
                let base = self.deref_base(b);
                let idx = field_index(self.ck, &self.ck.t.ty.get(&b.id).cloned().unwrap_or_else(Ty::unit), name);
                Some(base.with(Proj::Field(idx)))
            }
            ExprKind::TupleField(b, i) => {
                let base = self.deref_base(b);
                Some(base.with(Proj::Field(*i as u32)))
            }
            ExprKind::Index(b, i, _) => {
                if self.place_expr_is_map(b) {
                    // `map[k]` is the place `*Index::index(&map, &k)`
                    let mp = self.place_or_temp(b);
                    let rr = self.temp(Ty::unit());
                    self.assign(&Place::local(rr), Rvalue::Ref { mutable: false, place: mp, pos: e.pos }, e.pos);
                    let iu = self.operand(i, true);
                    let r = self.temp(Ty::Ref(false, Box::new(self.ty(e.id))));
                    let ops = vec![Use { op: Operand::Move(Place::local(rr)), pos: e.pos }, iu];
                    self.assign(&Place::local(r), Rvalue::Op { ops, flow: vec![0], base: vec![] }, e.pos);
                    return Some(Place::local(r).with(Proj::Deref));
                }
                let base = self.deref_base(b);
                let iu = self.operand(i, false);
                let t = self.temp(Ty::unit());
                self.assign(&Place::local(t), Rvalue::Op { ops: vec![iu], flow: vec![], base: vec![] }, i.pos);
                Some(base.with(Proj::Index))
            }
            ExprKind::Unary(UnOp::Deref, x) => {
                let base = self.place_or_temp(x);
                Some(base.with(Proj::Deref))
            }
            _ => None,
        }
    }

    /// Base of a field access / index: auto-deref through references.
    fn deref_base(&mut self, b: &Expr) -> Place {
        let base = self.place_or_temp(b);
        let mut t = self.ty(b.id);
        let mut base = base;
        while let Ty::Ref(_, inner) = t {
            base = base.with(Proj::Deref);
            t = *inner;
        }
        if let Ty::App(Con::Rc, _) = t {
            base = base.with(Proj::Deref);
        }
        base
    }

    fn place_or_temp(&mut self, e: &Expr) -> Place {
        if is_const_expr(self.ck, e) {
            // constant promotion: `&[1, 2]`, `&5` borrow a 'static value
            let l = self.new_local(self.ty(e.id), None, true, false);
            self.body.locals[l as usize].promoted = true;
            self.konst(&Place::local(l), e.pos);
            return Place::local(l);
        }
        if let Some(p) = self.place_expr(e) {
            if !self.ck.t.coerce.contains_key(&e.id) {
                return p;
            }
            let t = self.temp(self.ty(e.id));
            let u = self.use_of(p, e, false);
            self.assign(&Place::local(t), Rvalue::Op { ops: vec![u], flow: vec![0], base: vec![] }, e.pos);
            return Place::local(t);
        }
        let t = self.temp(self.ty(e.id));
        self.expr_into(e, &Place::local(t));
        Place::local(t)
    }

    /// An argument of `format_args!` / `assert_eq!`: both take `&arg` where the
    /// argument is evaluated, so a later argument that moves, assigns or
    /// mutably borrows the same place conflicts with that borrow (E0505,
    /// E0506, E0502), as in rustc.
    fn borrowed_arg(&mut self, e: &Expr) -> Use {
        if !self.ck.t.coerce.contains_key(&e.id) {
            if let Some(place) = self.place_expr(e) {
                let r = self.temp(Ty::Ref(false, Box::new(self.ty(e.id))));
                self.assign(&Place::local(r), Rvalue::Ref { mutable: false, place, pos: e.pos }, e.pos);
                return Use { op: Operand::Move(Place::local(r)), pos: e.pos };
            }
        }
        self.operand(e, true)
    }

    /// The fields of the struct built by `e` that its literal does not name:
    /// (index, type). `None` when the type is not a known struct.
    fn update_fields(&self, e: &Expr, named: Vec<&str>) -> Option<Vec<(u32, Ty)>> {
        let (adt, args) = match self.ty(e.id) {
            Ty::Adt(a) => (a, vec![]),
            Ty::Inst(a, args) => (a, args),
            _ => return None,
        };
        let def = &self.ck.adts[adt as usize];
        let fields = &def.variants.first()?.fields;
        Some(
            fields
                .iter()
                .enumerate()
                .filter(|(_, (n, _))| !named.contains(&n.as_str()))
                .map(|(i, (_, t))| {
                    let m: HashMap<_, _> = def.generics.iter().cloned().zip(args.iter().cloned()).collect();
                    (i as u32, crate::check::subst(t, &m))
                })
                .collect(),
        )
    }

    fn use_of(&self, p: Place, e: &Expr, read: bool) -> Use {
        let copy = read || self.is_copy(&self.ty(e.id));
        Use { op: if copy { Operand::Copy(p) } else { Operand::Move(p) }, pos: e.pos }
    }

    /// The value of `e` as an operand; `read` = only read it (operators, formatting).
    fn operand(&mut self, e: &Expr, read: bool) -> Use {
        if let Some(p) = self.place_expr(e) {
            let u = self.use_of(p, e, read);
            if !self.ck.t.coerce.contains_key(&e.id) {
                return u;
            }
            // a coerced place (`dyn`, user iterator): the coercion takes the value
            let t = self.temp(self.ty(e.id));
            self.assign(&Place::local(t), Rvalue::Op { ops: vec![u], flow: vec![0], base: vec![] }, e.pos);
            return Use { op: Operand::Move(Place::local(t)), pos: e.pos };
        }
        let t = self.temp(self.ty(e.id));
        self.expr_into(e, &Place::local(t));
        Use { op: Operand::Move(Place::local(t)), pos: e.pos }
    }

    // ------------------------------------------------------------ expressions

    fn op(&mut self, dst: &Place, ops: Vec<Use>, flow_all: bool, pos: Pos) {
        let flow = if flow_all { (0..ops.len()).collect() } else { vec![] };
        self.assign(dst, Rvalue::Op { ops, flow, base: vec![] }, pos);
    }

    fn expr_into(&mut self, e: &Expr, dst: &Place) {
        let pos = e.pos;
        match &e.kind {
            ExprKind::Lit(_) => self.konst(dst, pos),
            ExprKind::Path(_) => {
                if self.local_of_path(e).is_some() {
                    let u = self.operand(e, false);
                    self.assign(dst, Rvalue::Use(u), pos);
                } else {
                    self.konst(dst, pos);
                }
            }
            ExprKind::Unary(UnOp::Deref, _) | ExprKind::Field(..) | ExprKind::TupleField(..) => {
                let u = self.operand(e, false);
                self.assign(dst, Rvalue::Use(u), pos);
            }
            ExprKind::Index(..) => {
                let u = self.operand(e, false);
                self.assign(dst, Rvalue::Use(u), pos);
            }
            ExprKind::Unary(_, x) | ExprKind::Cast(x, _) => {
                let u = self.operand(x, true);
                self.op(dst, vec![u], false, pos);
            }
            ExprKind::Ref(m, x) => {
                let place = if is_place_expr(self.ck, x) && !self.ck.t.coerce.contains_key(&x.id) {
                    self.place_expr(x).unwrap()
                } else {
                    self.place_or_temp(x)
                };
                self.assign(dst, Rvalue::Ref { mutable: *m, place, pos }, pos);
            }
            ExprKind::Binary(op, l, r) => match op {
                BinOp::And | BinOp::Or => {
                    self.expr_into(l, dst);
                    let rhs = self.new_block();
                    let join = self.new_block();
                    self.term(Term::Branch(vec![rhs, join]));
                    self.cur = rhs;
                    self.expr_into(r, dst);
                    self.goto(join);
                    self.cur = join;
                }
                _ => {
                    // `String + &str` consumes the left operand; the rest only read
                    // overloaded operators take both operands by value; `String + &str` the left one
                    let overloaded = self.ck.t.res.contains_key(&e.id);
                    let consume = overloaded || (matches!(op, BinOp::Add) && !self.is_copy(&self.ty(l.id)));
                    let a = self.operand(l, !consume);
                    let b = self.operand(r, !overloaded);
                    self.op(dst, vec![a, b], false, pos);
                }
            },
            ExprKind::Assign(l, r) => {
                let u = self.operand(r, false);
                let p = self.place_or_temp(l);
                self.assign(&p, Rvalue::Use(u), l.pos);
                self.konst(dst, pos);
            }
            ExprKind::AssignOp(_, l, r) => {
                let u = self.operand(r, true);
                let p = self.place_or_temp(l);
                let cur = Use { op: Operand::Copy(p.clone()), pos: l.pos };
                self.assign(&p, Rvalue::Op { ops: vec![cur, u], flow: vec![], base: vec![] }, l.pos);
                self.konst(dst, pos);
            }
            ExprKind::Call(callee, args) => self.call(e, callee, args, dst),
            ExprKind::MethodCall { recv, args, .. } => self.method(e, recv, args, dst),
            ExprKind::Struct { fields, base, .. } => {
                let mut ops: Vec<Use> = fields.iter().map(|f| self.operand(&f.1, false)).collect();
                if let Some(b) = base {
                    // `..base` moves the fields not written out (copies the `Copy` ones)
                    let rest = self.update_fields(e, fields.iter().map(|f| f.0.as_str()).collect());
                    match (self.place_expr(b), rest) {
                        (Some(bp), Some(rest)) => {
                            for (idx, fty) in rest {
                                let p = bp.with(Proj::Field(idx));
                                let copy = self.is_copy(&fty);
                                ops.push(Use { op: if copy { Operand::Copy(p) } else { Operand::Move(p) }, pos: b.pos });
                            }
                        }
                        _ => ops.push(self.operand(b, false)),
                    }
                }
                self.op(dst, ops, true, pos);
            }
            ExprKind::Tuple(es) | ExprKind::Array(es) => {
                let ops: Vec<Use> = es.iter().map(|x| self.operand(x, false)).collect();
                self.op(dst, ops, true, pos);
            }
            ExprKind::ArrayRepeat(x, n) => {
                let a = self.operand(x, false);
                let b = self.operand(n, true);
                self.op(dst, vec![a, b], true, pos);
            }
            ExprKind::Block(b) => self.block_into(b, dst),
            ExprKind::If(c, then, els) => {
                self.push_scope();
                let t = self.new_block();
                let f = self.new_block();
                let join = self.new_block();
                self.cond(c, t, f);
                self.cur = t;
                self.block_into(then, dst);
                self.goto(join);
                self.cur = f;
                match els {
                    Some(x) => self.expr_into(x, dst),
                    None => self.konst(dst, pos),
                }
                self.goto(join);
                self.cur = join;
                self.pop_scope(pos);
            }
            ExprKind::Let(..) => {
                let t = self.new_block();
                let f = self.new_block();
                let join = self.new_block();
                self.cond(e, t, f);
                self.cur = t;
                self.konst(dst, pos);
                self.goto(join);
                self.cur = f;
                self.konst(dst, pos);
                self.goto(join);
                self.cur = join;
            }
            ExprKind::Match(scrut, arms) => self.match_into(scrut, arms, dst),
            ExprKind::While(c, body, label) => {
                let head = self.new_block();
                let bodyb = self.new_block();
                let exit = self.new_block();
                self.goto(head);
                self.cur = head;
                self.push_scope();
                self.cond(c, bodyb, exit);
                self.cur = bodyb;
                self.loops.push(LoopFrame { label: label.clone(), brk: exit, cont: head, result: None });
                let t = self.temp(Ty::unit());
                self.block_into(body, &Place::local(t));
                self.loops.pop();
                self.pop_scope(body.pos);
                self.goto(head);
                self.cur = exit;
                self.konst(dst, pos);
            }
            ExprKind::Loop(body, label) => {
                let head = self.new_block();
                let exit = self.new_block();
                self.goto(head);
                self.cur = head;
                self.loops.push(LoopFrame { label: label.clone(), brk: exit, cont: head, result: Some(dst.clone()) });
                let t = self.temp(Ty::unit());
                self.block_into(body, &Place::local(t));
                self.loops.pop();
                self.goto(head);
                self.cur = exit;
            }
            ExprKind::For(p, it, body, label) => {
                let src = self.operand(it, false);
                let iter = self.temp(self.ty(it.id));
                self.assign(&Place::local(iter), Rvalue::Op { ops: vec![src], flow: vec![0], base: vec![] }, it.pos);
                let head = self.new_block();
                let bodyb = self.new_block();
                let exit = self.new_block();
                self.goto(head);
                self.cur = head;
                let item = self.temp(self.ck.t.raw_ty.get(&p.id).cloned().unwrap_or_else(Ty::unit));
                let iu = Use { op: Operand::Copy(Place::local(iter)), pos: it.pos };
                self.assign(&Place::local(item), Rvalue::Op { ops: vec![iu], flow: vec![0], base: vec![] }, it.pos);
                self.term(Term::Branch(vec![bodyb, exit]));
                self.cur = bodyb;
                self.push_scope();
                self.bind_pat(p, &Place::local(item), None, p.pos);
                self.loops.push(LoopFrame { label: label.clone(), brk: exit, cont: head, result: None });
                let t = self.temp(Ty::unit());
                self.block_into(body, &Place::local(t));
                self.loops.pop();
                self.pop_scope(body.pos);
                self.goto(head);
                self.cur = exit;
                self.konst(dst, pos);
            }
            ExprKind::Break(label, v) => {
                let idx = self.find_loop(label);
                if let Some(v) = v {
                    match idx.and_then(|i| self.loops[i].result.clone()) {
                        Some(r) => self.expr_into(v, &r),
                        None => {
                            let t = self.temp(Ty::unit());
                            self.expr_into(v, &Place::local(t));
                        }
                    }
                }
                if let Some(i) = idx {
                    let b = self.loops[i].brk;
                    self.goto(b);
                }
                self.cur = self.new_block();
            }
            ExprKind::Continue(label) => {
                if let Some(i) = self.find_loop(label) {
                    let c = self.loops[i].cont;
                    self.goto(c);
                }
                self.cur = self.new_block();
            }
            ExprKind::Return(v) => {
                match v {
                    Some(v) => self.expr_into(v, &Place::local(RET)),
                    None => self.konst(&Place::local(RET), pos),
                }
                let rp = v.as_ref().map(|v| v.pos).unwrap_or(pos);
                self.term(Term::Return { pos: rp });
                self.cur = self.new_block();
            }
            ExprKind::Try(x) => {
                let u = self.operand(x, false);
                let t = self.temp(self.ty(x.id));
                self.assign(&Place::local(t), Rvalue::Use(u), x.pos);
                let err = self.new_block();
                let ok = self.new_block();
                self.term(Term::Branch(vec![ok, err]));
                self.cur = err;
                let tu = Use { op: Operand::Copy(Place::local(t)), pos };
                self.assign(&Place::local(RET), Rvalue::Op { ops: vec![tu], flow: vec![0], base: vec![] }, pos);
                self.term(Term::Return { pos });
                self.cur = ok;
                let tu = Use { op: Operand::Move(Place::local(t)), pos };
                self.assign(dst, Rvalue::Op { ops: vec![tu], flow: vec![0], base: vec![] }, pos);
            }
            ExprKind::Closure { is_move, .. } => {
                let caps = self.ck.t.closures.get(&e.id).map(|c| c.captures.clone()).unwrap_or_default();
                // a capture the body moves out of is captured by value, as rustc
                // does for a non-`move` closure (the first locals of the body
                // are the captures, in order)
                let cb = self.closure_body(e);
                let consumed = moved_roots(&cb);
                let mut ops = Vec::new();
                for (k, (lid, mutated)) in caps.into_iter().enumerate() {
                    let l = self.user_local(lid);
                    let ty = self.body.locals[l as usize].ty.clone();
                    if *is_move || (consumed.contains(&(k as Local + 1)) && !self.is_copy(&ty)) {
                        let copy = self.is_copy(&ty);
                        let p = Place::local(l);
                        ops.push(Use { op: if copy { Operand::Copy(p) } else { Operand::Move(p) }, pos });
                    } else {
                        let t = self.temp(Ty::Ref(mutated, Box::new(ty)));
                        self.assign(&Place::local(t), Rvalue::Ref { mutable: mutated, place: Place::local(l), pos }, pos);
                        ops.push(Use { op: Operand::Move(Place::local(t)), pos });
                    }
                }
                self.op(dst, ops, true, pos);
                self.closures.push(cb);
            }
            ExprKind::Range(a, b, _) => {
                let mut ops = Vec::new();
                for x in [a, b].into_iter().flatten() {
                    ops.push(self.operand(x, false));
                }
                self.op(dst, ops, true, pos);
            }
            ExprKind::Macro(m) => self.macro_into(e, m, dst),
        }
    }

    fn place_expr_is_map(&self, b: &Expr) -> bool {
        matches!(self.ck.t.ty.get(&b.id), Some(Ty::App(Con::HashMap, _)) | Some(Ty::App(Con::BTreeMap, _)))
    }

    fn find_loop(&self, label: &Option<String>) -> Option<usize> {
        (0..self.loops.len()).rev().find(|&i| label.is_none() || self.loops[i].label == *label)
    }

    /// [`Self::flows`] narrowed by the callee's signature: a loan can only be stored
    /// behind a `&mut` argument whose type shares a named lifetime (or a type
    /// parameter) with the argument it comes from; elided lifetimes are all
    /// distinct, as in rustc (`fn f(&mut self, out: &mut String)` stores nothing).
    fn flows_sig(&mut self, ops: &[Use], f: Option<FnId>) {
        let f = match f {
            Some(f) => f,
            None => return self.flows(ops),
        };
        let fd = &self.ck.fns[f as usize];
        let gens: Vec<String> = fd.decl.generics.iter().map(|g| g.name.clone()).collect();
        // per parameter: (named lifetimes, mentions a type parameter or is `self`)
        let mut sigs: Vec<(Vec<String>, bool)> = Vec::new();
        if fd.decl.self_param.is_some() {
            sigs.push((vec![], true));
        }
        for p in &fd.decl.params {
            let mut l = Vec::new();
            let mut g = false;
            ty_lifetimes(&p.ty, &gens, &mut l, &mut g);
            sigs.push((l, g));
        }
        let locals: Vec<Option<Local>> = ops.iter().map(|u| u.place().map(|p| p.local)).collect();
        if sigs.len() != locals.len() {
            return self.flows(ops);
        }
        for (k, v) in locals.iter().enumerate() {
            let v = match v {
                Some(v) => *v,
                None => continue,
            };
            let from: Vec<Local> = locals
                .iter()
                .enumerate()
                .filter(|(j, x)| {
                    *j != k
                        && x.is_some_and(|x| x != v && !matches!(self.body.locals[x as usize].ty, Ty::Fn(..)))
                        && (sigs[*j].1 || (sigs[k].1 && !sigs[*j].0.is_empty()) || sigs[*j].0.iter().any(|l| sigs[k].0.contains(l)))
                })
                .filter_map(|(_, x)| *x)
                .collect();
            if !from.is_empty() {
                self.push(Stmt::Flow { via: v, from });
            }
        }
    }

    /// After a call: loans in the arguments may be stored behind `&mut` arguments.
    fn flows(&mut self, ops: &[Use]) {
        let locals: Vec<Local> = ops.iter().filter_map(|u| u.place().map(|p| p.local)).collect();
        if locals.len() < 2 {
            return;
        }
        for &v in &locals {
            // closures passed to a call are not stored by it
            let from: Vec<Local> =
                locals.iter().cloned().filter(|x| *x != v && !matches!(self.body.locals[*x as usize].ty, Ty::Fn(..))).collect();
            self.push(Stmt::Flow { via: v, from });
        }
    }

    fn call(&mut self, e: &Expr, callee: &Expr, args: &[Expr], dst: &Place) {
        let pos = e.pos;
        let res = self.ck.t.res.get(&callee.id).cloned();
        let ret_may_ref = self.may_ref(&self.ty(e.id));
        let mut ops = Vec::new();
        let mut flow_all = ret_may_ref;
        let mut flow_first = false;
        match &res {
            Some(Res::Fn(f)) => {
                let fd = &self.ck.fns[*f as usize];
                flow_all = ret_may_ref && contains_ref_like(&fd.raw_ret);
                flow_first = flow_all && matches!(fd.self_kind, Some(SelfKind::Ref) | Some(SelfKind::RefMut));
            }
            Some(Res::Variant(_)) | Some(Res::StructCtor(_)) => flow_all = true,
            Some(Res::Native(..)) | Some(Res::Default(_)) | Some(Res::Method { .. }) => {}
            _ => {
                // calling a closure value: the result holds what the closure
                // captured, and borrows of the arguments only if it returns a reference
                ops.push(self.operand(callee, true));
                flow_first = ret_may_ref && !contains_ref_like(&self.ty(e.id));
                flow_all = ret_may_ref;
            }
        }
        for a in args {
            ops.push(self.operand(a, false));
        }
        let callee_fn = match &res {
            Some(Res::Fn(f)) => Some(*f),
            _ => None,
        };
        self.flows_sig(&ops, callee_fn);
        let keep_fns = holds_fn(&self.ty(e.id));
        let first_arg = ops.len() - args.len();
        let sig = match &res {
            Some(Res::Fn(f)) => self.ck.fns[*f as usize].ret_flow.clone(),
            _ => None,
        };
        let flow = if let Some(rf) = sig {
            // the signature's lifetimes say which arguments the result borrows from
            (0..args.len()).filter(|k| rf.get(*k).cloned().unwrap_or(2) >= 1).map(|k| k + first_arg).collect()
        } else if flow_first && first_arg == 1 {
            vec![0]
        } else if flow_first {
            vec![first_arg]
        } else if flow_all {
            (0..ops.len()).filter(|&i| i < first_arg || keep_fns || !matches!(self.ty(args[i - first_arg].id), Ty::Fn(..))).collect()
        } else {
            vec![]
        };
        self.assign(dst, Rvalue::Op { ops, flow, base: vec![] }, pos);
    }

    fn method(&mut self, e: &Expr, recv: &Expr, args: &[Expr], dst: &Place) {
        let pos = e.pos;
        let res = self.ck.t.res.get(&e.id).cloned();
        let ret_may_ref = self.may_ref(&self.ty(e.id));
        let (self_kind, borrowing) = match &res {
            Some(Res::Method { target, self_kind, recv_iter }) => {
                let sk = if *recv_iter { SelfKind::Value } else { *self_kind };
                let borrowing = match target {
                    MethodTarget::User(f) => contains_ref_like(&self.ck.fns[*f as usize].raw_ret),
                    MethodTarget::Trait(..) | MethodTarget::Dyn(..) => contains_ref_like(&self.ty(e.id)),
                    MethodTarget::Native(..) => self.ck.t.borrowing_calls.contains(&e.id),
                };
                (sk, borrowing)
            }
            _ => (SelfKind::Value, false),
        };
        let recv_ty = self.ty(recv.id);
        let recv_is_ref = matches!(recv_ty, Ty::Ref(..));
        // the signature's lifetimes: (receiver flow kind, argument indices that flow)
        // (a trait method on a generic or `dyn` receiver: the trait's declaration)
        let sig_fn = match &res {
            Some(Res::Method { target: MethodTarget::User(f), .. }) => Some(*f),
            Some(Res::Method { target: MethodTarget::Trait(t, m) | MethodTarget::Dyn(t, m), .. }) => {
                self.ck.traits[*t as usize].methods.iter().find(|x| &x.name == m).map(|x| x.fn_id)
            }
            _ => None,
        };
        let sig: Option<(u8, Vec<usize>)> = match sig_fn {
            Some(f) => self.ck.fns[f as usize].ret_flow.as_ref().map(|rf| {
                (
                    rf.first().cloned().unwrap_or(2),
                    (0..args.len()).filter(|k| rf.get(k + 1).cloned().unwrap_or(2) >= 1).map(|k| k + 1).collect(),
                )
            }),
            _ => None,
        };
        let mut base = vec![];
        let recv_use = match self_kind {
            SelfKind::Value => self.operand(recv, false),
            SelfKind::Ref | SelfKind::RefMut => {
                let m = self_kind == SelfKind::RefMut;
                {
                    // autoref `&recv`, or a reborrow `&*recv` of a reference receiver
                    let place = if recv_is_ref { self.place_or_temp(recv).with(Proj::Deref) } else { self.place_or_temp(recv) };
                    base.push(place.local);
                    if m {
                        // two-phase borrow: arguments are evaluated before `&mut recv` is taken
                        let mut ops: Vec<Use> = args.iter().map(|a| self.operand(a, false)).collect();
                        let t = self.temp(Ty::Ref(true, Box::new(recv_ty.clone())));
                        self.assign(&Place::local(t), Rvalue::Ref { mutable: true, place, pos: recv.pos }, recv.pos);
                        ops.insert(0, Use { op: Operand::Move(Place::local(t)), pos: recv.pos });
                        self.flows_sig(&ops, sig_fn);
                        let (flow, base) = match &sig {
                            Some((r, a)) => {
                                let mut f = if *r == 2 { vec![0] } else { vec![] };
                                f.extend(a.iter().cloned());
                                (f, if *r == 1 { base } else { vec![] })
                            }
                            None => (
                                if ret_may_ref && borrowing { vec![0] } else { vec![] },
                                if ret_may_ref && !borrowing { base } else { vec![] },
                            ),
                        };
                        self.assign(dst, Rvalue::Op { ops, flow, base }, pos);
                        return;
                    }
                    let t = self.temp(Ty::Ref(false, Box::new(recv_ty.clone())));
                    self.assign(&Place::local(t), Rvalue::Ref { mutable: false, place, pos: recv.pos }, recv.pos);
                    Use { op: Operand::Move(Place::local(t)), pos: recv.pos }
                }
            }
        };
        let mut ops = vec![recv_use];
        for a in args {
            ops.push(self.operand(a, false));
        }
        self.flows_sig(&ops, sig_fn);
        let keep_fns = holds_fn(&self.ty(e.id));
        let flow: Vec<usize> = if !ret_may_ref {
            vec![]
        } else if self_kind == SelfKind::Value {
            (0..ops.len()).filter(|&i| i == 0 || keep_fns || !matches!(self.ty(args[i - 1].id), Ty::Fn(..))).collect()
        } else if borrowing {
            vec![0]
        } else {
            vec![]
        };
        let base_l = base.clone();
        let base = if ret_may_ref && self_kind != SelfKind::Value && !borrowing { base } else { vec![] };
        let (flow, base) = match &sig {
            Some((r, a)) if self_kind != SelfKind::Value => {
                let mut f = if *r == 2 { vec![0] } else { vec![] };
                f.extend(a.iter().cloned());
                (f, if *r == 1 { base_of(&ops[0], &base_l) } else { vec![] })
            }
            _ => (flow, base),
        };
        self.assign(dst, Rvalue::Op { ops, flow, base }, pos);
    }

    fn macro_into(&mut self, e: &Expr, m: &MacroCall, dst: &Place) {
        let pos = e.pos;
        let fmt_ops = |b: &mut Self, f: &Option<FormatArgs>| -> Vec<Use> {
            match f {
                Some(f) => f.args.iter().map(|a| b.borrowed_arg(a)).collect(),
                None => vec![],
            }
        };
        match m {
            MacroCall::Fmt { name, fmt } => {
                let ops = fmt_ops(self, fmt);
                self.op(dst, ops, false, pos);
                if matches!(name.as_str(), "panic" | "unreachable" | "todo" | "unimplemented") {
                    self.term(Term::Unreachable);
                    self.cur = self.new_block();
                }
            }
            MacroCall::Write { target, fmt, .. } => {
                let p = self.place_or_temp(target);
                let t = self.temp(Ty::unit());
                self.assign(&Place::local(t), Rvalue::Ref { mutable: true, place: p, pos: target.pos }, target.pos);
                let mut ops = vec![Use { op: Operand::Move(Place::local(t)), pos: target.pos }];
                ops.extend(fmt_ops(self, fmt));
                self.op(dst, ops, false, pos);
            }
            MacroCall::Vec(es) => {
                let ops: Vec<Use> = es.iter().map(|x| self.operand(x, false)).collect();
                self.op(dst, ops, true, pos);
            }
            MacroCall::VecRepeat(x, n) => {
                let a = self.operand(x, false);
                let b = self.operand(n, true);
                self.op(dst, vec![a, b], true, pos);
            }
            MacroCall::Assert { cond, fmt, .. } => {
                let c = self.operand(cond, true);
                let ok = self.new_block();
                let fail = self.new_block();
                let t = self.temp(Ty::Bool);
                self.op(&Place::local(t), vec![c], false, cond.pos);
                self.term(Term::Branch(vec![ok, fail]));
                self.cur = fail;
                let ops = fmt_ops(self, fmt);
                let t2 = self.temp(Ty::unit());
                self.op(&Place::local(t2), ops, false, pos);
                self.term(Term::Unreachable);
                self.cur = ok;
                self.konst(dst, pos);
            }
            MacroCall::AssertCmp { left, right, fmt, .. } => {
                let mut ops = vec![self.borrowed_arg(left), self.borrowed_arg(right)];
                ops.extend(fmt_ops(self, fmt));
                self.op(dst, ops, false, pos);
            }
            MacroCall::Matches(x, p, g) => {
                let src = self.place_or_temp(x);
                self.push(Stmt::Read { place: src.clone(), pos: x.pos });
                self.push_scope();
                self.bind_pat(p, &src, None, x.pos);
                if let Some(g) = g {
                    let u = self.operand(g, true);
                    let t = self.temp(Ty::Bool);
                    self.op(&Place::local(t), vec![u], false, g.pos);
                }
                self.pop_scope(pos);
                self.konst(dst, pos);
            }
        }
    }

    // ------------------------------------------------------------ conditions and patterns

    /// Branch to `t` when the condition holds (pattern bindings are made there), else to `f`.
    fn cond(&mut self, c: &Expr, t: Bb, f: Bb) {
        match &c.kind {
            ExprKind::Binary(BinOp::And, a, b) => {
                let mid = self.new_block();
                self.cond(a, mid, f);
                self.cur = mid;
                self.cond(b, t, f);
            }
            ExprKind::Binary(BinOp::Or, a, b) => {
                let mid = self.new_block();
                self.cond(a, t, mid);
                self.cur = mid;
                self.cond(b, t, f);
            }
            ExprKind::Let(p, x) => {
                let src = self.place_or_temp(x);
                self.push(Stmt::Read { place: src.clone(), pos: x.pos });
                let bind = self.new_block();
                self.term(Term::Branch(vec![bind, f]));
                self.cur = bind;
                self.bind_pat(p, &src, None, x.pos);
                self.goto(t);
            }
            _ => {
                let u = self.operand(c, true);
                let tmp = self.temp(Ty::Bool);
                self.op(&Place::local(tmp), vec![u], false, c.pos);
                self.term(Term::Branch(vec![t, f]));
            }
        }
    }

    fn match_into(&mut self, scrut: &Expr, arms: &[Arm], dst: &Place) {
        let src = self.place_or_temp(scrut);
        self.push(Stmt::Read { place: src.clone(), pos: scrut.pos });
        let blocks: Vec<Bb> = arms.iter().map(|_| self.new_block()).collect();
        let join = self.new_block();
        self.term(Term::Branch(blocks.clone()));
        for (arm, bb) in arms.iter().zip(blocks) {
            self.cur = bb;
            self.push_scope();
            self.bind_pat(&arm.pat, &src, None, scrut.pos);
            if let Some(g) = &arm.guard {
                let u = self.operand(g, true);
                let t = self.temp(Ty::Bool);
                self.op(&Place::local(t), vec![u], false, g.pos);
            }
            self.expr_into(&arm.body, dst);
            self.pop_scope(arm.body.pos);
            self.goto(join);
        }
        self.cur = join;
    }

    /// Bind the variables of pattern `p` matched against `src`. `mode` is the
    /// default binding mode (`Some(mutable)` = by reference); moves out of the
    /// scrutinee are reported at `mpos`.
    fn bind_pat(&mut self, p: &Pat, src: &Place, mode: Option<bool>, mpos: Pos) {
        let pty = self.ck.t.raw_ty.get(&p.id).cloned().unwrap_or_else(Ty::unit);
        match &p.kind {
            PatKind::Wild | PatKind::Rest => {}
            PatKind::Lit(_) | PatKind::Range(..) | PatKind::Path(_) => self.push(Stmt::Read { place: src.clone(), pos: p.pos }),
            PatKind::Ident { by_ref, sub, .. } => {
                if self.ck.t.res.contains_key(&p.id) {
                    self.push(Stmt::Read { place: src.clone(), pos: p.pos });
                    return;
                }
                let lid = match self.ck.t.binds.get(&p.id) {
                    Some(l) => *l,
                    None => return,
                };
                let l = self.bind_local(lid);
                let rv = match (by_ref, mode) {
                    (ByRef::RefMut, _) => Rvalue::Ref { mutable: true, place: src.clone(), pos: p.pos },
                    (ByRef::Ref, _) => Rvalue::Ref { mutable: false, place: src.clone(), pos: p.pos },
                    (ByRef::No, Some(m)) if !matches!(pty, Ty::Ref(..)) => Rvalue::Ref { mutable: m, place: src.clone(), pos: p.pos },
                    _ => {
                        let copy = self.is_copy(&pty);
                        Rvalue::Use(Use { op: if copy { Operand::Copy(src.clone()) } else { Operand::Move(src.clone()) }, pos: mpos })
                    }
                };
                self.assign(&Place::local(l), rv, p.pos);
                if let Some(s) = sub {
                    self.bind_pat(s, src, mode, mpos);
                }
            }
            PatKind::Ref(inner, _) => self.bind_pat(inner, &src.with(Proj::Deref), None, mpos),
            PatKind::Tuple(ps) | PatKind::TupleStruct(_, ps) => {
                let (base, mode) = self.auto_deref(src, &pty, mode);
                let total = self.arity(p, &pty, ps.len());
                let rest = ps.iter().position(|x| matches!(x.kind, PatKind::Rest));
                for (i, sp) in ps.iter().enumerate() {
                    let idx = match rest {
                        Some(r) if i > r => total - (ps.len() - i),
                        _ => i,
                    };
                    self.bind_pat(sp, &base.with(Proj::Field(idx as u32)), mode, mpos);
                }
            }
            PatKind::Struct(_, fps, _) => {
                let (base, mode) = self.auto_deref(src, &pty, mode);
                let names: Vec<String> = match self.ck.t.res.get(&p.id) {
                    Some(Res::Variant(VariantRef::Adt(a, i))) => {
                        self.ck.adts[*a as usize].variants[*i as usize].fields.iter().map(|f| f.0.clone()).collect()
                    }
                    Some(Res::StructCtor(a)) => self.ck.adts[*a as usize].variants[0].fields.iter().map(|f| f.0.clone()).collect(),
                    _ => vec![],
                };
                for (name, fp) in fps {
                    let idx = names.iter().position(|n| n == name).unwrap_or(0);
                    self.bind_pat(fp, &base.with(Proj::Field(idx as u32)), mode, mpos);
                }
            }
            PatKind::Slice(ps) => {
                let (base, mode) = self.auto_deref(src, &pty, mode);
                for sp in ps {
                    match &sp.kind {
                        PatKind::Ident { sub: Some(s), .. } if matches!(s.kind, PatKind::Rest) => {
                            if let Some(&lid) = self.ck.t.binds.get(&sp.id) {
                                let l = self.bind_local(lid);
                                let rv = Rvalue::Ref { mutable: mode == Some(true), place: base.clone(), pos: sp.pos };
                                self.assign(&Place::local(l), rv, sp.pos);
                            }
                        }
                        _ => self.bind_pat(sp, &base.with(Proj::Index), mode, mpos),
                    }
                }
            }
            PatKind::Or(alts) => {
                if let Some(a) = alts.first() {
                    self.bind_pat(a, src, mode, mpos);
                }
            }
        }
    }

    fn auto_deref(&self, src: &Place, t: &Ty, mode: Option<bool>) -> (Place, Option<bool>) {
        let mut base = src.clone();
        let mut mode = mode;
        let mut t = t.clone();
        while let Ty::Ref(m, inner) = t {
            base = base.with(Proj::Deref);
            mode = Some(m && mode != Some(false));
            t = *inner;
        }
        (base, mode)
    }

    fn arity(&self, p: &Pat, t: &Ty, n: usize) -> usize {
        match self.ck.t.res.get(&p.id) {
            Some(Res::Variant(VariantRef::Adt(a, i))) => return self.ck.adts[*a as usize].variants[*i as usize].fields.len(),
            Some(Res::StructCtor(a)) => return self.ck.adts[*a as usize].variants[0].fields.len(),
            _ => {}
        }
        match t.strip() {
            Ty::Tuple(ts) => ts.len(),
            _ => n,
        }
    }
}

type Stmt0 = crate::ast::Stmt;

/// The locals whose loans are "behind" a receiver operand: the autoref'd place's
/// root (in `base`), else the receiver operand itself.
fn base_of(recv: &Use, base: &[Local]) -> Vec<Local> {
    if !base.is_empty() {
        return base.to_vec();
    }
    recv.place().map(|p| vec![p.local]).unwrap_or_default()
}

/// Named lifetimes of a parameter type; `generic`: it mentions a type parameter
/// or a trait object / `impl Trait` (which may hide references).
fn ty_lifetimes(t: &TypeExpr, gens: &[String], out: &mut Vec<String>, generic: &mut bool) {
    match t {
        TypeExpr::Path(p) => {
            if p.segs.len() == 1 && gens.contains(&p.segs[0].name) {
                *generic = true;
            }
            for s in &p.segs {
                for l in &s.lifetimes {
                    if l.trim_start_matches('\'') != "static" {
                        out.push(l.clone());
                    }
                }
                for g in &s.generics {
                    ty_lifetimes(g, gens, out, generic);
                }
                for (_, g) in &s.assoc {
                    ty_lifetimes(g, gens, out, generic);
                }
            }
        }
        TypeExpr::Ref(_, i, _, l) => {
            if let Some(l) = l {
                let n = l.trim_start_matches('\'');
                if n != "static" && n != "_" {
                    out.push(l.clone());
                }
            }
            ty_lifetimes(i, gens, out, generic);
        }
        TypeExpr::Slice(i, _) | TypeExpr::Array(i, _, _) => ty_lifetimes(i, gens, out, generic),
        TypeExpr::Tuple(ts, _) => ts.iter().for_each(|x| ty_lifetimes(x, gens, out, generic)),
        TypeExpr::Fn(..) | TypeExpr::Dyn(..) | TypeExpr::Impl(..) => *generic = true,
        TypeExpr::Never(_) | TypeExpr::Infer(_) => {}
    }
}

/// A constant expression that rustc promotes to a `'static` value when borrowed.
fn is_const_expr(ck: &Checked, e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Lit(_) => true,
        // `&NULL` with `const NULL: Value = Value::Null;`, `&i64::MAX`, `&Value::Null`
        ExprKind::Path(_) => matches!(ck.t.res.get(&e.id), Some(Res::Const(_) | Res::NumConst(_) | Res::Variant(_))),
        ExprKind::Unary(UnOp::Neg, x) => is_const_expr(ck, x),
        ExprKind::Array(es) | ExprKind::Tuple(es) => !es.is_empty() && es.iter().all(|x| is_const_expr(ck, x)),
        _ => false,
    }
}

/// Values of this type can carry closures or lazily hold their arguments.
fn holds_fn(t: &Ty) -> bool {
    match t {
        Ty::Fn(..) | Ty::Dyn(_) | Ty::Param(_) | Ty::Var(_) | Ty::App(Con::Iter, _) => true,
        Ty::Tuple(ts) | Ty::App(_, ts) | Ty::Inst(_, ts) => ts.iter().any(holds_fn),
        Ty::Ref(_, x) | Ty::Array(x, _) => holds_fn(x),
        _ => false,
    }
}

/// Is `e` a place expression (its value lives in a local, not a temporary)?
pub fn is_place_expr(ck: &Checked, e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Path(_) => matches!(ck.t.res.get(&e.id), Some(Res::Local(_))),
        ExprKind::Field(..) | ExprKind::TupleField(..) | ExprKind::Unary(UnOp::Deref, _) => true,
        ExprKind::Index(b, _, _) => !matches!(ck.t.ty.get(&b.id), Some(Ty::App(Con::HashMap, _)) | Some(Ty::App(Con::BTreeMap, _))),
        _ => false,
    }
}

fn field_index(ck: &Checked, t: &Ty, name: &str) -> u32 {
    match t.strip() {
        Ty::Adt(a) | Ty::Inst(a, _) => ck.adts[*a as usize].variants[0].fields.iter().position(|f| f.0 == name).unwrap_or(0) as u32,
        Ty::App(Con::Rc, a) => field_index(ck, &a[0], name),
        Ty::App(Con::Range, _) | Ty::App(Con::RangeInclusive, _) if name == "end" => 1,
        _ => 0,
    }
}

/// A declared return type that borrows (contains a reference or a borrowing iterator).
fn contains_ref_like(t: &Ty) -> bool {
    match t {
        Ty::Ref(..) | Ty::Str => true,
        Ty::App(Con::Iter, _) | Ty::App(Con::Entry, _) => true,
        Ty::Tuple(ts) | Ty::App(_, ts) | Ty::Inst(_, ts) => ts.iter().any(contains_ref_like),
        Ty::Array(e, _) => contains_ref_like(e),
        _ => false,
    }
}

/// Locals of `body` that some operand moves out of (the place's root).
fn moved_roots(body: &Body) -> std::collections::HashSet<Local> {
    let mut out = std::collections::HashSet::new();
    let mut note = |u: &Use| {
        if let Operand::Move(p) = &u.op {
            if !p.through_deref() {
                out.insert(p.local);
            }
        }
    };
    for b in &body.blocks {
        for st in &b.stmts {
            if let Stmt::Assign { rv, .. } = st {
                match rv {
                    Rvalue::Use(u) => note(u),
                    Rvalue::Op { ops, .. } => ops.iter().for_each(&mut note),
                    Rvalue::Ref { .. } => {}
                }
            }
        }
    }
    out
}
