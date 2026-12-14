//! Type checker for the hrust subset: name resolution, inference by unification,
//! method resolution against user impls and the built-in signature table.

use std::collections::{HashMap, HashSet};

use crate::ast::*;
use crate::builtins;
use crate::diag::{Diag, Pos};
use crate::lexer;
use crate::parser;
use crate::types::*;

pub type FnId = u32;
pub type LocalId = u32;
pub type AdtId = u32;
pub type ConstId = u32;
pub type TraitId = u32;
pub type ParamId = u32;
pub type ImplId = u32;

/// A trait: a user trait or a std trait known to the checker by name.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TraitRef {
    User(TraitId),
    Std(String),
}

#[derive(Clone, Debug)]
pub struct ParamDef {
    pub name: String,
    pub bounds: Vec<TraitRef>,
    /// associated type bindings from bounds: `I: Iterator<Item = u32>`
    pub assoc: Vec<(String, Ty)>,
}

#[derive(Clone, Debug)]
pub struct TraitMethod {
    pub name: String,
    /// declared signature (generics: the trait's `Self` parameter first); the
    /// default body when `has_default`
    pub fn_id: FnId,
    pub has_default: bool,
}

#[derive(Clone, Debug)]
pub struct TraitDef {
    pub name: String,
    pub pos: Pos,
    pub self_param: ParamId,
    /// generic parameters of the trait (`trait Repo<T>`), after `Self`
    pub generics: Vec<ParamId>,
    pub supers: Vec<TraitRef>,
    pub methods: Vec<TraitMethod>,
    pub assoc_types: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct ImplDef {
    pub trait_: Option<TraitRef>,
    /// generic arguments of the implemented trait (`impl Repo<User> for Db`)
    pub trait_args: Vec<Ty>,
    /// generic arguments of the trait for the overlap check, std traits included
    /// (`impl From<i32> for S`, `impl Add<f64> for V`; an omitted `Rhs` is `Self`)
    pub header_args: Vec<Ty>,
    pub generics: Vec<ParamId>,
    pub self_ty: Ty,
    /// the self type is written `Box<T>` (`self_ty` is `T`)
    pub boxed: bool,
    /// the self type is a reference `&X` / `&mut X` (`Some(mutable)`); kept
    /// after `self_ty` loses its references
    pub self_ref: Option<bool>,
    pub methods: HashMap<String, FnId>,
    pub assoc: Vec<(String, Ty)>,
    pub pos: Pos,
}

/// Implicit conversion recorded on an expression node.
#[derive(Clone, Debug, PartialEq)]
pub enum Coerce {
    /// concrete value (or `&mut` to it) to `dyn Trait`
    Dyn { src: Ty, trait_: TraitId, mut_ref: bool },
    /// user type implementing `Iterator` to a built-in iterator
    Iter { src: Ty },
}

#[derive(Clone, Debug)]
pub struct VariantDef {
    pub name: String,
    pub fields: Vec<(String, Ty)>,
    pub kind: FieldsKind,
    pub disc: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldsKind {
    Named,
    Tuple,
    Unit,
}

#[derive(Clone, Debug)]
pub struct AdtDef {
    pub name: String,
    pub is_enum: bool,
    pub variants: Vec<VariantDef>,
    pub derives: HashSet<String>,
    pub display: Option<FnId>,
    /// manual `impl Debug`
    pub debug: Option<FnId>,
    pub default_fn: Option<FnId>,
    pub from: Vec<(Ty, FnId)>,
    pub methods: HashMap<String, FnId>,
    pub consts: HashMap<String, ConstId>,
    pub pos: Pos,
    pub generics: Vec<ParamId>,
}

#[derive(Clone, Debug)]
pub struct FnDef {
    pub name: String,
    pub params: Vec<Ty>,
    pub ret: Ty,
    pub self_kind: Option<SelfKind>,
    pub decl: FnDecl,
    pub owner: Option<AdtId>,
    /// local ids of parameters (self first), filled when the body is checked
    pub param_pats: Vec<Pat>,
    /// generic parameters (impl's first); non-empty = compiled per instance
    pub generics: Vec<ParamId>,
    /// type parameter names in scope (incl. `Fn`-bounded ones mapped to their `Fn` type)
    pub env: Vec<(String, Ty)>,
    pub self_ty: Option<Ty>,
    /// associated types in scope (`Self::Item`)
    pub assoc: Vec<(String, Ty)>,
    pub has_body: bool,
    /// module the function is declared in
    pub module: String,
    /// how the result borrows from each parameter (self first), from the
    /// signature's lifetimes: 0 = not at all, 1 = from the data behind the
    /// reference (`&mut Parser<'a>` -> `&'a str`), 2 = from the reference itself;
    /// `None` when the signature names no lifetimes in its result
    pub ret_flow: Option<Vec<u8>>,
    /// parameter and return types with reference levels (`params`/`ret` are stripped)
    pub raw_params: Vec<Ty>,
    pub raw_ret: Ty,
}

#[derive(Clone, Debug)]
pub struct ConstDef {
    pub name: String,
    pub ty: Ty,
    pub expr: Expr,
    /// module the constant is declared in
    pub module: String,
}

#[derive(Clone, Debug)]
pub struct LocalInfo {
    pub name: String,
    pub ty: Ty,
    pub mutable: bool,
    pub depth: usize,
    /// declared by `let x = <owned value>` or a by-value parameter: a use in a
    /// move context may move the value out of the register.
    pub owned: bool,
}

#[derive(Clone, Debug)]
pub struct ClosureInfo {
    /// (captured local, captured by mutable reference)
    pub captures: Vec<(LocalId, bool)>,
    pub is_move: bool,
    pub params: Vec<Ty>,
    pub ret: Ty,
}

#[derive(Clone, Debug, PartialEq)]
pub enum VariantRef {
    Adt(AdtId, u32),
    Builtin(Con, u32),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Aux {
    None,
    Int(IntTy),
    Float(FloatTy),
    Ty(Ty),
}

#[derive(Clone, Debug, PartialEq)]
pub enum ConstVal {
    Int(i128, IntTy),
    Float(f64, FloatTy),
    Char(char),
}

#[derive(Clone, Debug, PartialEq)]
pub enum MethodTarget {
    User(FnId),
    Native(String, Aux),
    /// trait method on a generic receiver: resolved per instance by the compiler
    /// (instance args in `Tables::inst`: the `Self` type, then the method's own)
    Trait(TraitId, String),
    /// trait method on `dyn Trait`: dispatched on the runtime tag
    Dyn(TraitId, String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Res {
    Local(LocalId),
    Fn(FnId),
    Const(ConstId),
    Variant(VariantRef),
    StructCtor(AdtId),
    Native(String, Aux),
    NumConst(ConstVal),
    Method {
        target: MethodTarget,
        self_kind: SelfKind,
        recv_iter: bool,
    },
    Try {
        option: bool,
        conv: Option<FnId>,
    },
    /// user `impl Default` or derive(Default) or builtin default of the type
    Default(Ty),
}

#[derive(Default)]
pub struct Tables {
    pub ty: HashMap<NodeId, Ty>,
    pub res: HashMap<NodeId, Res>,
    pub binds: HashMap<NodeId, LocalId>,
    pub closures: HashMap<NodeId, ClosureInfo>,
    /// expressions whose value is (or contains) a reference: never owned temporaries
    pub borrowed: HashSet<NodeId>,
    /// for-loops: item type of the iteration
    pub locals: Vec<LocalInfo>,
    /// generic instance arguments of a call / path / method-call node
    pub inst: HashMap<NodeId, Vec<Ty>>,
    /// final types with reference levels kept (`ty` and `locals` strip them for the compiler)
    pub raw_ty: HashMap<NodeId, Ty>,
    /// built-in method calls whose result borrows the receiver (the signature
    /// returns `&..`, an iterator or an entry), as opposed to returning `T`
    pub borrowing_calls: HashSet<NodeId>,
    pub raw_locals: Vec<Ty>,
    pub coerce: HashMap<NodeId, Coerce>,
}

pub struct Checked {
    /// type errors in function bodies; those bodies are left out (`has_body = false`)
    pub errors: Vec<Diag>,
    /// per user type: some field holds a reference (`struct P<'a> { s: &'a str }`)
    pub adt_refs: Vec<bool>,
    pub files: Vec<String>,
    pub sources: Vec<String>,
    pub adts: Vec<AdtDef>,
    pub traits: Vec<TraitDef>,
    pub impls: Vec<ImplDef>,
    pub params: Vec<ParamDef>,
    pub fns: Vec<FnDef>,
    pub consts: Vec<ConstDef>,
    pub t: Tables,
    pub main: FnId,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum VarKind {
    General,
    Int,
    Float,
}

struct VarInfo {
    bound: Option<Ty>,
    kind: VarKind,
}

struct MethodSig {
    kind: String,
    name: String,
    self_kind: SelfKind,
    generics: Vec<String>,
    params: Vec<TypeExpr>,
    ret: Option<TypeExpr>,
}

#[derive(Clone)]
enum Import {
    Std(String),
    Variant(AdtId, u32),
    Adt(AdtId),
    Module(String),
}

struct LoopCx {
    label: Option<String>,
    ty: Option<Ty>,
    has_break: bool,
    closure_depth: usize,
}

struct ClosureCx {
    id: NodeId,
    ret: Ty,
    captures: Vec<(LocalId, bool)>,
    depth: usize,
}

#[derive(Clone)]
enum Pending {
    IntLit(Ty, u128, bool, Pos),
    Trait(Ty, &'static str, Pos),
    Collect(NodeId, Ty, Ty, Pos),
    Sum(NodeId, Ty, Ty, bool, Pos),
    Parse(NodeId, Ty, Ty, Pos),
    Into(NodeId, Ty, Ty, Pos),
    Default(NodeId, Ty, Pos),
    From(NodeId, Ty, Ty, Pos),
    Bound(Ty, TraitRef, Pos),
    /// iterator type, required item type
    IterItem(Ty, Ty, Pos),
    /// `IntoIterator` type (a collection, a reference to one, an iterator), required item type
    IntoItem(Ty, Ty, Pos),
    /// `T: Trait<A, B>`: unify the arguments of the impl found for `T` with `A, B`
    TraitArgs(Ty, TraitId, Vec<Ty>, Pos),
}

pub struct Checker {
    /// fresh type variables of `AsPath` / `AsOsStr` parameters of built-in
    /// signatures (checked as `AsRef<Path>` / `AsRef<OsStr>` by `check_args`)
    path_params: Vec<(u32, &'static str)>,
    adts: Vec<AdtDef>,
    traits: Vec<TraitDef>,
    impls: Vec<ImplDef>,
    params: Vec<ParamDef>,
    trait_by_name: HashMap<String, TraitId>,
    /// associated types in scope (`Self::Item`)
    assoc_env: Vec<(String, Ty)>,
    /// default binding mode inside a pattern: `Some(mutable)` = bind by reference
    pat_ref: Option<bool>,
    /// the next `check_args` checks reference levels (parameters declared by the program)
    strict_args: bool,
    /// nodes typed in the current body (dropped if the body has an error)
    cur_nodes: Vec<NodeId>,
    /// lifetime arguments of the impl's self type (`impl<'a> Parser<'a>`)
    impl_lts: Vec<String>,
    /// orphan-rule errors of trait impls: (impl index, overlaps a std impl, error)
    orphan_errs: Vec<(usize, bool, Diag)>,
    /// inherent impls on types of std (E0116, E0390)
    inherent_errs: Vec<Diag>,
    /// per generic call: for each generic `T`, the fewest references above a
    /// parameter typed `T` (`&T` = 1); the unifier binds `T` to the argument's
    /// whole type, references included
    inst_ref_levels: HashMap<NodeId, Vec<Option<u32>>>,
    /// type errors of function bodies (checking continues with the next body)
    body_errors: Vec<Diag>,
    /// expected result of the method call being resolved (picks among impls of a generic trait)
    method_expected: Option<Ty>,
    fns: Vec<FnDef>,
    consts: Vec<ConstDef>,
    adt_by_name: HashMap<String, AdtId>,
    fn_by_name: HashMap<String, FnId>,
    const_by_name: HashMap<String, ConstId>,
    imports: HashMap<String, Import>,
    vars: Vec<VarInfo>,
    t: Tables,
    scopes: Vec<Vec<(String, LocalId)>>,
    loops: Vec<LoopCx>,
    closures: Vec<ClosureCx>,
    ret_ty: Ty,
    self_ty: Option<Ty>,
    generic_env: HashMap<String, Ty>,
    pending: Vec<Pending>,
    sigs: Vec<MethodSig>,
    assoc_sigs: Vec<MethodSig>,
    /// typing a builtin signature: std type names need no `use`
    in_builtin_sig: bool,
    /// file ids of battery sources (only they may call `hrust_rt::*` leaf natives)
    battery_files: Vec<u32>,
    uninit_locals: HashSet<LocalId>,
    node_pos: HashMap<NodeId, Pos>,
    deferred_uses: Vec<(String, UseDecl)>,
    /// current module (`""` = crate root); the name maps below are its view
    cur_mod: String,
    /// per module: simple name -> absolute key of items it can name directly
    overlay: HashMap<String, Vec<(String, String)>>,
    /// items by absolute key (`crate::geo::Circle`)
    g_adt: HashMap<String, AdtId>,
    g_fn: HashMap<String, FnId>,
    g_const: HashMap<String, ConstId>,
    g_trait: HashMap<String, TraitId>,
    /// `use` imports (std items, enum variants) of the other modules
    mod_imports: HashMap<String, HashMap<String, Import>>,
    deferring_uses: bool,
    /// capabilities granted to the program (`--allow-*`)
    pub perms: crate::perms::Permissions,
    /// functions of the embedding host (`module::name`, parameters, result):
    /// calls become the native `host.call:INDEX`
    pub host_fns: Vec<(String, Vec<Ty>, Ty)>,
}

type CResult<T> = Result<T, Diag>;

/// A resolved trait bound with its associated type bindings.
type Bound = (TraitRef, Vec<(String, Ty)>);

/// (native key, self kind, parameter types, return type, receiver kind)
type BuiltinMethod = (String, SelfKind, Vec<Ty>, Ty, &'static str);

const STD_ITEMS: &[(&str, &str)] = &[
    ("collections::HashMap", "HashMap"),
    ("collections::HashSet", "HashSet"),
    ("collections::BTreeMap", "BTreeMap"),
    ("collections::BTreeSet", "BTreeSet"),
    ("collections::VecDeque", "VecDeque"),
    ("collections::hash_map::HashMap", "HashMap"),
    ("collections::hash_map::Entry", "Entry"),
    ("collections::btree_map::BTreeMap", "BTreeMap"),
    ("collections", "mod:collections"),
    ("fmt", "mod:fmt"),
    ("fmt::Display", "Display"),
    ("fmt::Debug", "Debug"),
    ("fmt::Formatter", "Formatter"),
    ("fmt::Result", "fmt::Result"),
    ("fmt::Error", "fmt::Error"),
    ("fmt::Write", "fmt::Write"),
    ("cmp", "mod:cmp"),
    ("cmp::Ordering", "Ordering"),
    ("cmp::max", "max"),
    ("cmp::min", "min"),
    ("cmp::Reverse", "Reverse"),
    ("mem", "mod:mem"),
    ("mem::swap", "swap"),
    ("mem::replace", "replace"),
    ("mem::take", "take"),
    ("num::ParseIntError", "ParseIntError"),
    ("num::ParseFloatError", "ParseFloatError"),
    ("num", "mod:num"),
    ("str::FromStr", "FromStr"),
    ("string::String", "String"),
    ("string::FromUtf8Error", "FromUtf8Error"),
    ("string::ToString", "ToString"),
    ("vec::Vec", "Vec"),
    ("result::Result", "Result"),
    ("option::Option", "Option"),
    ("boxed::Box", "Box"),
    ("convert::From", "From"),
    ("convert::Into", "Into"),
    ("ops", "mod:ops"),
    ("ops::Range", "Range"),
    ("ops::RangeInclusive", "RangeInclusive"),
    ("ops::Add", "Add"),
    ("ops::Sub", "Sub"),
    ("ops::Mul", "Mul"),
    ("ops::Div", "Div"),
    ("ops::Rem", "Rem"),
    ("ops::BitAnd", "BitAnd"),
    ("ops::BitOr", "BitOr"),
    ("ops::BitXor", "BitXor"),
    ("ops::Shl", "Shl"),
    ("ops::Shr", "Shr"),
    ("ops::Neg", "Neg"),
    ("ops::Not", "Not"),
    ("ops::AddAssign", "AddAssign"),
    ("ops::SubAssign", "SubAssign"),
    ("ops::MulAssign", "MulAssign"),
    ("ops::DivAssign", "DivAssign"),
    ("ops::RemAssign", "RemAssign"),
    ("ops::Index", "Index"),
    ("ops::IndexMut", "IndexMut"),
    ("iter", "mod:iter"),
    ("iter::repeat", "repeat"),
    ("iter::once", "once"),
    ("iter::successors", "successors"),
    ("iter::from_fn", "from_fn"),
    ("iter::FromIterator", "FromIterator"),
    ("iter::Iterator", "Iterator"),
    ("iter::IntoIterator", "IntoIterator"),
    ("f64", "mod:f64"),
    ("f32", "mod:f32"),
    ("f64::consts", "mod:f64::consts"),
    ("f32::consts", "mod:f32::consts"),
    ("f64::consts::PI", "f64::PI"),
    ("f64::consts::E", "f64::E"),
    ("f64::consts::TAU", "f64::TAU"),
    ("f64::consts::SQRT_2", "f64::SQRT_2"),
    ("f64::consts::LN_2", "f64::LN_2"),
    ("f64::consts::LN_10", "f64::LN_10"),
    ("f64::consts::FRAC_PI_2", "f64::FRAC_PI_2"),
    ("f64::consts::FRAC_PI_4", "f64::FRAC_PI_4"),
    ("f32::consts::PI", "f32::PI"),
    ("f32::consts::E", "f32::E"),
    ("f32::consts::TAU", "f32::TAU"),
    ("process", "mod:process"),
    ("rc", "mod:rc"),
    ("rc::Rc", "Rc"),
    ("rc::Weak", "Weak"),
    ("cell", "mod:cell"),
    ("cell::RefCell", "RefCell"),
    ("cell::Cell", "Cell"),
    ("hash", "mod:hash"),
    ("hash::Hash", "Hash"),
    ("sync", "mod:sync"),
    ("sync::Arc", "Arc"),
    ("sync::Mutex", "Mutex"),
    ("sync::RwLock", "RwLock"),
    ("sync::mpsc", "mod:sync::mpsc"),
    ("sync::mpsc::channel", "mpsc::channel"),
    ("sync::mpsc::sync_channel", "mpsc::channel"),
    ("sync::mpsc::Sender", "Sender"),
    ("sync::mpsc::SyncSender", "Sender"),
    ("sync::mpsc::Receiver", "Receiver"),
    ("sync::atomic", "mod:sync::atomic"),
    ("sync::atomic::Ordering", "AtomicOrdering"),
    ("sync::atomic::AtomicUsize", "AtomicUsize"),
    ("sync::atomic::AtomicIsize", "AtomicIsize"),
    ("sync::atomic::AtomicU64", "AtomicU64"),
    ("sync::atomic::AtomicI64", "AtomicI64"),
    ("sync::atomic::AtomicU32", "AtomicU32"),
    ("sync::atomic::AtomicI32", "AtomicI32"),
    ("sync::atomic::AtomicBool", "AtomicBool"),
    ("thread", "mod:thread"),
    ("thread::spawn", "thread::spawn"),
    ("thread::sleep", "thread::sleep"),
    ("thread::scope", "thread::scope"),
    ("thread::yield_now", "thread::yield_now"),
    ("thread::JoinHandle", "JoinHandle"),
    ("thread::Scope", "Scope"),
    ("time", "mod:time"),
    ("time::Duration", "Duration"),
    ("time::Instant", "Instant"),
    ("time::SystemTime", "SystemTime"),
    ("time::UNIX_EPOCH", "time::UNIX_EPOCH"),
    ("fs", "mod:fs"),
    ("fs::read_to_string", "fs::read_to_string"),
    ("fs::write", "fs::write"),
    ("fs::read", "fs::read"),
    ("fs::create_dir", "fs::create_dir"),
    ("fs::create_dir_all", "fs::create_dir_all"),
    ("fs::remove_file", "fs::remove_file"),
    ("fs::remove_dir", "fs::remove_dir"),
    ("fs::remove_dir_all", "fs::remove_dir_all"),
    ("fs::rename", "fs::rename"),
    ("fs::copy", "fs::copy"),
    ("fs::exists", "fs::exists"),
    ("fs::read_dir", "fs::read_dir"),
    ("fs::metadata", "fs::metadata"),
    ("fs::symlink_metadata", "fs::symlink_metadata"),
    ("fs::File", "File"),
    ("fs::ReadDir", "ReadDir"),
    ("fs::DirEntry", "DirEntry"),
    ("fs::Metadata", "Metadata"),
    ("fs::FileType", "FileType"),
    ("path", "mod:path"),
    ("path::Path", "Path"),
    ("path::PathBuf", "PathBuf"),
    ("path::StripPrefixError", "StripPrefixError"),
    ("ffi", "mod:ffi"),
    ("ffi::OsStr", "OsStr"),
    ("ffi::OsString", "OsString"),
    ("borrow", "mod:borrow"),
    ("borrow::Cow", "Cow"),
    ("env", "mod:env"),
    ("env::var", "env::var"),
    ("env::vars", "env::vars"),
    ("env::args", "env::args"),
    ("io", "mod:io"),
    ("io::Result", "io::Result"),
    ("io::Error", "io::Error"),
    ("io::stdin", "io::stdin"),
    ("io::stdout", "io::stdout"),
    ("io::Read", "trait:io::Read"),
    ("io::Write", "trait:io::Write"),
    ("io::BufRead", "trait:io::BufRead"),
    ("io::prelude", "mod:io::prelude"),
    ("io::prelude::Read", "trait:io::Read"),
    ("io::prelude::Write", "trait:io::Write"),
    ("io::prelude::BufRead", "trait:io::BufRead"),
    ("io::BufReader", "BufReader"),
    ("process", "mod:process"),
    ("process::exit", "process::exit"),
];

const PRELUDE: &[&str] = &[
    "IntoIterator",
    "Vec",
    "String",
    "Option",
    "Some",
    "None",
    "Result",
    "Ok",
    "Err",
    "Box",
    "Default",
    "From",
    "Into",
    "ToString",
    "Iterator",
    "IntoIterator",
    "Clone",
    "Copy",
    "PartialEq",
    "Eq",
    "PartialOrd",
    "Ord",
    "drop",
    "FromIterator",
    "DoubleEndedIterator",
    "ExactSizeIterator",
    "Extend",
    "TryFrom",
    "TryInto",
    "AsRef",
    "Send",
    "Sync",
    "Sized",
    "Fn",
    "FnMut",
    "FnOnce",
    "Hash",
];

fn int_lit_fits(v: u128, neg: bool, t: IntTy) -> bool {
    if neg {
        (v as i128).checked_neg().map(|n| n >= t.min()).unwrap_or(false) || (t.signed() && v as i128 == -t.min())
    } else {
        (v as i128) <= t.max()
    }
}

impl Default for Checker {
    fn default() -> Self {
        Self::new()
    }
}

impl Checker {
    pub fn new() -> Checker {
        let mut c = Checker {
            path_params: vec![],
            adts: vec![],
            traits: vec![],
            impls: vec![],
            params: vec![],
            trait_by_name: HashMap::new(),
            assoc_env: vec![],
            pat_ref: None,
            strict_args: false,
            cur_nodes: vec![],
            impl_lts: vec![],
            orphan_errs: vec![],
            inherent_errs: vec![],
            inst_ref_levels: HashMap::new(),
            body_errors: vec![],
            method_expected: None,
            fns: vec![],
            consts: vec![],
            adt_by_name: HashMap::new(),
            fn_by_name: HashMap::new(),
            const_by_name: HashMap::new(),
            imports: HashMap::new(),
            vars: vec![],
            t: Tables::default(),
            scopes: vec![],
            loops: vec![],
            closures: vec![],
            ret_ty: Ty::unit(),
            self_ty: None,
            generic_env: HashMap::new(),
            pending: vec![],
            sigs: vec![],
            assoc_sigs: vec![],
            in_builtin_sig: false,
            battery_files: vec![],
            uninit_locals: HashSet::new(),
            node_pos: HashMap::new(),
            deferred_uses: vec![],
            cur_mod: String::new(),
            overlay: HashMap::new(),
            g_adt: HashMap::new(),
            g_fn: HashMap::new(),
            g_const: HashMap::new(),
            g_trait: HashMap::new(),
            mod_imports: HashMap::new(),
            deferring_uses: false,
            perms: crate::perms::Permissions::default(),
            host_fns: vec![],
        };
        c.sigs = parse_sigs(builtins::METHODS);
        c.assoc_sigs = parse_sigs(builtins::ASSOC);
        c
    }

    fn adt_name(&self, id: u32) -> String {
        self.adts.get(id as usize).map(|a| a.name.clone()).unwrap_or_else(|| "?".into())
    }

    pub fn show(&self, t: &Ty) -> String {
        let z = self.zonk(t);
        let names = |id: u32| self.adt_name(id);
        let other = |k: char, id: u32| match k {
            'p' => self.params.get(id as usize).map(|p| p.name.clone()).unwrap_or_default(),
            _ => self.traits.get(id as usize).map(|t| t.name.clone()).unwrap_or_default(),
        };
        TyDisplay { ty: &z, adt_names: &names, other_names: &other }.to_string()
    }

    // ------------------------------------------------------------ inference vars

    fn fresh(&mut self) -> Ty {
        self.vars.push(VarInfo { bound: None, kind: VarKind::General });
        Ty::Var(self.vars.len() as u32 - 1)
    }
    fn fresh_int(&mut self) -> Ty {
        self.vars.push(VarInfo { bound: None, kind: VarKind::Int });
        Ty::Var(self.vars.len() as u32 - 1)
    }
    fn fresh_float(&mut self) -> Ty {
        self.vars.push(VarInfo { bound: None, kind: VarKind::Float });
        Ty::Var(self.vars.len() as u32 - 1)
    }

    /// Shallow resolve: follow var bindings and strip references.
    pub fn resolve(&self, t: &Ty) -> Ty {
        let mut t = t.clone();
        loop {
            match t {
                Ty::Var(v) => match &self.vars[v as usize].bound {
                    Some(b) => t = b.clone(),
                    None => return t,
                },
                Ty::Ref(_, inner) => t = *inner,
                _ => return t,
            }
        }
    }

    /// Resolve vars but keep the outer reference (for mutability checks).
    fn resolve_keep_ref(&self, t: &Ty) -> Ty {
        let mut t = t.clone();
        loop {
            match t {
                Ty::Var(v) => match &self.vars[v as usize].bound {
                    Some(b) => t = b.clone(),
                    None => return t,
                },
                _ => return t,
            }
        }
    }

    /// Check that a capability was granted (`--allow-*`), else H013.
    fn require(&self, cap: &str, what: &str, pos: Pos) -> CResult<()> {
        let ok = match cap {
            "fs" => self.perms.any_fs(),
            "read" => self.perms.read.is_some(),
            "write" => self.perms.write.is_some(),
            "env" => self.perms.env.is_some(),
            "time" => self.perms.time,
            "net" => self.perms.net.is_some(),
            "run" => self.perms.run.is_some(),
            _ => false,
        };
        if ok {
            Ok(())
        } else {
            let (needs, help) = match cap {
                "fs" => ("file access", "run with `--allow-read` and/or `--allow-write`"),
                "read" => ("read access", "run with `--allow-read` (`--allow-read=PATH` limits it to PATH)"),
                "write" => ("write access", "run with `--allow-write` (`--allow-write=PATH` limits it to PATH)"),
                "net" => ("network access", "run with `--allow-net` (`--allow-net=HOST` limits it to HOST)"),
                "run" => ("permission to run programs", "run with `--allow-run` (`--allow-run=PROGRAM` limits it to PROGRAM)"),
                "env" => ("environment access", "run with `--allow-env` (`--allow-env=NAME` limits it to NAME)"),
                "time" => ("the real clock", "run with `--allow-time`"),
                _ => ("a permission", "see `hrust help`"),
            };
            Err(Diag::new("H013", format!("`{}` needs {}", what, needs), pos).with_help(help))
        }
    }

    /// Resolve and look through `Rc<T>` (auto-deref for fields, indexing, methods).
    fn strip_rc(&self, t: &Ty) -> Ty {
        let mut cur = self.resolve(t);
        while let Ty::App(Con::Rc, a) = &cur {
            cur = self.resolve(&a[0]);
        }
        cur
    }

    fn var_kind(&self, t: &Ty) -> Option<VarKind> {
        match self.resolve(t) {
            Ty::Var(v) => Some(self.vars[v as usize].kind),
            _ => None,
        }
    }

    pub fn zonk(&self, t: &Ty) -> Ty {
        match t {
            Ty::Var(v) => match &self.vars[*v as usize].bound {
                Some(b) => self.zonk(b),
                None => t.clone(),
            },
            Ty::Ref(m, i) => Ty::Ref(*m, Box::new(self.zonk(i))),
            Ty::Tuple(ts) => Ty::Tuple(ts.iter().map(|x| self.zonk(x)).collect()),
            Ty::Array(e, n) => Ty::Array(Box::new(self.zonk(e)), *n),
            Ty::App(c, ts) => Ty::App(*c, ts.iter().map(|x| self.zonk(x)).collect()),
            Ty::Fn(ps, r) => Ty::Fn(ps.iter().map(|x| self.zonk(x)).collect(), Box::new(self.zonk(r))),
            Ty::Inst(a, ts) => Ty::Inst(*a, ts.iter().map(|x| self.zonk(x)).collect()),
            _ => t.clone(),
        }
    }

    /// Fully resolved type with references stripped everywhere (for the compiler).
    pub fn final_ty(&self, t: &Ty) -> Ty {
        strip_all(&self.zonk(t))
    }

    fn occurs(&self, v: u32, t: &Ty) -> bool {
        match self.resolve_keep_ref(t) {
            Ty::Var(w) => w == v,
            Ty::Ref(_, i) => self.occurs(v, &i),
            Ty::Tuple(ts) | Ty::App(_, ts) | Ty::Inst(_, ts) => ts.iter().any(|x| self.occurs(v, x)),
            Ty::Array(e, _) => self.occurs(v, &e),
            Ty::Fn(ps, r) => ps.iter().any(|x| self.occurs(v, x)) || self.occurs(v, &r),
            _ => false,
        }
    }

    fn unify(&mut self, a: &Ty, b: &Ty, pos: Pos) -> CResult<()> {
        if self.unify_inner(a, b) {
            Ok(())
        } else {
            Err(Diag::new("H003", format!("mismatched types: expected `{}`, found `{}`", self.show(a), self.show(b)), pos))
        }
    }

    fn bind(&mut self, v: u32, t: &Ty) -> bool {
        let kind = self.vars[v as usize].kind;
        let tt = match (kind, t) {
            (VarKind::General, Ty::Ref(..)) => t.clone(),
            _ => self.resolve(t),
        };
        let tt = if matches!(tt, Ty::Ref(..)) && self.occurs(v, &tt) { strip_top(&tt) } else { tt };
        if let Ty::Var(w) = self.resolve(&tt) {
            if w == v {
                return true;
            }
        }
        match (&kind, &tt) {
            (VarKind::Int, Ty::Int(_)) | (VarKind::Float, Ty::Float(_)) | (VarKind::General, _) => {}
            (VarKind::Int, _) | (VarKind::Float, _) => return false,
        }
        if self.occurs(v, &tt) {
            return false;
        }
        self.vars[v as usize].bound = Some(tt);
        true
    }

    fn unify_inner(&mut self, a: &Ty, b: &Ty) -> bool {
        let (a0, b0) = (a, b);
        let a = self.resolve(a);
        let b = self.resolve(b);
        match (&a, &b) {
            (Ty::Never, _) | (_, Ty::Never) => true,
            (Ty::Var(x), Ty::Var(y)) => {
                if x == y {
                    return true;
                }
                let kx = self.vars[*x as usize].kind;
                let ky = self.vars[*y as usize].kind;
                match (kx, ky) {
                    (VarKind::General, _) => {
                        let kb = match self.resolve_keep_ref(b0) {
                            r @ Ty::Ref(..) if !self.occurs(*x, &r) => r,
                            _ => b.clone(),
                        };
                        self.vars[*x as usize].bound = Some(kb);
                        true
                    }
                    (_, VarKind::General) => {
                        let ka = match self.resolve_keep_ref(a0) {
                            r @ Ty::Ref(..) if !self.occurs(*y, &r) => r,
                            _ => a.clone(),
                        };
                        self.vars[*y as usize].bound = Some(ka);
                        true
                    }
                    (k1, k2) if k1 == k2 => {
                        self.vars[*x as usize].bound = Some(b.clone());
                        true
                    }
                    _ => false,
                }
            }
            // keep the reference level on the bound type (the borrow checker needs it)
            (Ty::Var(x), _) => {
                let kb = self.resolve_keep_ref(b0);
                self.bind(*x, &kb)
            }
            (_, Ty::Var(y)) => {
                let ka = self.resolve_keep_ref(a0);
                self.bind(*y, &ka)
            }
            (Ty::Int(x), Ty::Int(y)) => x == y,
            (Ty::Float(x), Ty::Float(y)) => x == y,
            (Ty::Bool, Ty::Bool) | (Ty::Char, Ty::Char) | (Ty::Str, Ty::Str) => true,
            // String derefs to str: accepted in both directions (lenient, see spec §1)
            (Ty::Str, Ty::App(Con::String, _)) | (Ty::App(Con::String, _), Ty::Str) => true,
            // likewise `PathBuf` / `Path`, `OsString` / `OsStr`, `Cow<str>` / `str`
            (Ty::App(c1, _), Ty::App(c2, _)) if owned_borrowed(*c1, *c2) => true,
            (Ty::Str, Ty::App(Con::CowStr, _)) | (Ty::App(Con::CowStr, _), Ty::Str) => true,
            (Ty::Tuple(x), Ty::Tuple(y)) => x.len() == y.len() && x.iter().zip(y.iter()).all(|(p, q)| self.unify_inner(p, q)),
            (Ty::Array(x, n), Ty::Array(y, m)) => n == m && self.unify_inner(x, y),
            (Ty::Array(x, _), Ty::App(Con::Slice, ys)) | (Ty::App(Con::Slice, ys), Ty::Array(x, _)) => self.unify_inner(x, &ys[0]),
            (Ty::Array(x, _), Ty::App(Con::Vec, ys)) | (Ty::App(Con::Vec, ys), Ty::Array(x, _)) => self.unify_inner(x, &ys[0]),
            (Ty::App(Con::Vec, xs), Ty::App(Con::Slice, ys)) | (Ty::App(Con::Slice, xs), Ty::App(Con::Vec, ys)) => {
                self.unify_inner(&xs[0], &ys[0])
            }
            (Ty::App(Con::Range, xs), Ty::App(Con::RangeInclusive, ys)) | (Ty::App(Con::RangeInclusive, xs), Ty::App(Con::Range, ys)) => {
                self.unify_inner(&xs[0], &ys[0])
            }
            (Ty::App(c1, xs), Ty::App(c2, ys)) => {
                c1 == c2 && xs.len() == ys.len() && xs.iter().zip(ys.iter()).all(|(p, q)| self.unify_inner(p, q))
            }
            (Ty::Adt(x), Ty::Adt(y)) => x == y,
            (Ty::Param(x), Ty::Param(y)) | (Ty::Dyn(x), Ty::Dyn(y)) => x == y,
            (Ty::Inst(x, xs), Ty::Inst(y, ys)) => {
                x == y && xs.len() == ys.len() && xs.iter().zip(ys.iter()).all(|(p, q)| self.unify_inner(p, q))
            }
            (Ty::Fn(p1, r1), Ty::Fn(p2, r2)) => {
                p1.len() == p2.len() && p1.iter().zip(p2.iter()).all(|(p, q)| self.unify_inner(p, q)) && self.unify_inner(r1, r2)
            }
            _ => false,
        }
    }

    /// Structural compatibility test without binding anything.
    fn can_unify(&self, a: &Ty, b: &Ty) -> bool {
        let a = self.resolve(a);
        let b = self.resolve(b);
        match (&a, &b) {
            (Ty::Never, _) | (_, Ty::Never) => true,
            (Ty::Var(x), other) | (other, Ty::Var(x)) => match self.vars[*x as usize].kind {
                VarKind::General => true,
                VarKind::Int => matches!(other, Ty::Int(_) | Ty::Var(_)),
                VarKind::Float => matches!(other, Ty::Float(_) | Ty::Var(_)),
            },
            (Ty::Int(x), Ty::Int(y)) => x == y,
            (Ty::Float(x), Ty::Float(y)) => x == y,
            (Ty::Bool, Ty::Bool) | (Ty::Char, Ty::Char) | (Ty::Str, Ty::Str) => true,
            (Ty::Str, Ty::App(Con::String, _)) | (Ty::App(Con::String, _), Ty::Str) => true,
            (Ty::App(c1, _), Ty::App(c2, _)) if owned_borrowed(*c1, *c2) => true,
            (Ty::Str, Ty::App(Con::CowStr, _)) | (Ty::App(Con::CowStr, _), Ty::Str) => true,
            (Ty::Tuple(x), Ty::Tuple(y)) => x.len() == y.len() && x.iter().zip(y.iter()).all(|(p, q)| self.can_unify(p, q)),
            (Ty::Array(x, _), Ty::Array(y, _)) => self.can_unify(x, y),
            (Ty::App(c1, xs), Ty::App(c2, ys)) => {
                let slice_like = |c: &Con| matches!(c, Con::Vec | Con::Slice);
                (c1 == c2 || (slice_like(c1) && slice_like(c2)))
                    && xs.len() == ys.len()
                    && xs.iter().zip(ys.iter()).all(|(p, q)| self.can_unify(p, q))
            }
            (Ty::Adt(x), Ty::Adt(y)) => x == y,
            (Ty::Param(x), Ty::Param(y)) | (Ty::Dyn(x), Ty::Dyn(y)) => x == y,
            (Ty::Inst(x, xs), Ty::Inst(y, ys)) => x == y && xs.iter().zip(ys.iter()).all(|(p, q)| self.can_unify(p, q)),
            (Ty::Fn(p1, _), Ty::Fn(p2, _)) => p1.len() == p2.len(),
            _ => false,
        }
    }

    // ------------------------------------------------------------ items

    fn new_adt(&mut self, name: &str, is_enum: bool, derives: &[String], pos: Pos, generics: &[GenericParam]) -> CResult<()> {
        if self.adt_by_name.contains_key(name) || self.trait_by_name.contains_key(name) {
            return Err(Diag::new("H011", format!("the name `{}` is defined multiple times", name), pos));
        }
        let gs = generics.iter().map(|g| self.new_param(&g.name)).collect();
        let id = self.adts.len() as u32;
        self.adt_by_name.insert(name.to_string(), id);
        self.adt_by_name.insert(self.abs(name), id);
        self.g_adt.insert(self.abs(name), id);
        self.adts.push(AdtDef {
            name: name.to_string(),
            is_enum,
            variants: vec![],
            derives: derives.iter().cloned().collect(),
            display: None,
            debug: None,
            default_fn: None,
            from: vec![],
            methods: HashMap::new(),
            consts: HashMap::new(),
            pos,
            generics: gs,
        });
        Ok(())
    }

    /// Switch the name views (`adt_by_name`, `fn_by_name`, ..., `imports`) to module `m`.
    fn enter_mod(&mut self, m: &str) {
        if m == self.cur_mod {
            return;
        }
        let imps = std::mem::take(&mut self.imports);
        self.mod_imports.insert(std::mem::replace(&mut self.cur_mod, m.to_string()), imps);
        self.imports = self.mod_imports.remove(m).unwrap_or_default();
        self.rebuild_views();
    }

    fn rebuild_views(&mut self) {
        let ov = self.overlay.get(&self.cur_mod).cloned().unwrap_or_default();
        let mk = |g: &HashMap<String, u32>| {
            let mut v = g.clone();
            for (name, key) in &ov {
                if let Some(&id) = g.get(key) {
                    v.insert(name.clone(), id);
                }
            }
            v
        };
        self.adt_by_name = mk(&self.g_adt);
        self.fn_by_name = mk(&self.g_fn);
        self.const_by_name = mk(&self.g_const);
        self.trait_by_name = mk(&self.g_trait);
    }

    fn abs(&self, name: &str) -> String {
        crate::modules::abs_key(&self.cur_mod, name)
    }

    fn new_param(&mut self, name: &str) -> ParamId {
        self.params.push(ParamDef { name: name.to_string(), bounds: vec![], assoc: vec![] });
        self.params.len() as u32 - 1
    }

    /// Generic environment of a user type's parameters (for its field types).
    fn adt_env(&self, a: AdtId) -> HashMap<String, Ty> {
        self.adts[a as usize].generics.iter().map(|p| (self.params[*p as usize].name.clone(), Ty::Param(*p))).collect()
    }

    /// Declare generic parameters in the current environment and resolve their
    /// bounds; `Fn`-bounded parameters map to their `Fn` type and are not generic.
    fn declare_generics(&mut self, gs: &[GenericParam]) -> CResult<Vec<ParamId>> {
        let mut ids = Vec::new();
        let mut fn_bounded = Vec::new();
        for g in gs {
            if let Some(TypeExpr::Fn(..)) = g.bounds.iter().find(|b| matches!(b, TypeExpr::Fn(..))) {
                fn_bounded.push(g);
                continue;
            }
            let id = self.new_param(&g.name);
            self.generic_env.insert(g.name.clone(), Ty::Param(id));
            ids.push((id, g));
        }
        for g in fn_bounded {
            let fb = g.bounds.iter().find(|b| matches!(b, TypeExpr::Fn(..))).unwrap();
            let t = self.ty_of(fb)?;
            self.generic_env.insert(g.name.clone(), t);
        }
        for (id, g) in &ids {
            for b in &g.bounds {
                if let Some((tr, assoc)) = self.bound_of(b)? {
                    let p = &mut self.params[*id as usize];
                    if !p.bounds.contains(&tr) {
                        p.bounds.push(tr);
                    }
                    p.assoc.extend(assoc);
                }
            }
        }
        Ok(ids.into_iter().map(|x| x.0).collect())
    }

    /// A trait bound; `None` for markers that need no checking (`Sized`, `Send`, ...).
    fn bound_of(&mut self, b: &TypeExpr) -> CResult<Option<Bound>> {
        let p = match b {
            TypeExpr::Path(p) => p,
            _ => return Err(Diag::new("H010", "unsupported trait bound", b.pos())),
        };
        let names = p.names();
        if names.len() == 1 {
            if let Some(&t) = self.trait_by_name.get(names[0]) {
                // trait arguments are kept as `#<trait>#<k>` bindings
                let mut assoc = Vec::new();
                for (k, g) in p.segs[0].generics.iter().enumerate() {
                    let ty = self.ty_of(g)?;
                    assoc.push((format!("#{}#{}", t, k), ty));
                }
                return Ok(Some((TraitRef::User(t), assoc)));
            }
        }
        let canon = self.canon_path(&names).unwrap_or_else(|| names.join("::"));
        let std = match canon.as_str() {
            "Sized" | "Send" | "Sync" | "Unpin" => return Ok(None),
            "Display" | "Debug" | "Clone" | "Copy" | "PartialEq" | "Eq" | "PartialOrd" | "Ord" | "Hash" | "Default" => canon.clone(),
            "ToString" => "Display".to_string(),
            c if op_method(c).is_some() => {
                let mut assoc = Vec::new();
                for (n, t) in &p.segs.last().unwrap().assoc {
                    let ty = self.ty_of(t)?;
                    assoc.push((n.clone(), ty));
                }
                return Ok(Some((TraitRef::Std(c.to_string()), assoc)));
            }
            "Iterator" | "IntoIterator" => {
                let mut assoc = Vec::new();
                for (n, t) in &p.segs.last().unwrap().assoc {
                    let ty = self.ty_of(t)?;
                    assoc.push((n.clone(), ty));
                }
                return Ok(Some((TraitRef::Std(canon.clone()), assoc)));
            }
            _ => {
                if self.adt_by_name.contains_key(names[0]) {
                    return Err(Diag::new("H006", format!("expected trait, found type `{}`", names.join("::")), p.pos));
                }
                if names.len() == 1 && !PRELUDE.contains(&names[0]) && canon == names[0] {
                    return Err(Diag::new("H002", format!("cannot find trait `{}` in this scope", names[0]), p.pos));
                }
                return Err(Diag::new("H010", format!("bound `{}` is not supported", names.join("::")), p.pos));
            }
        };
        Ok(Some((TraitRef::Std(std), vec![])))
    }

    pub fn check_program(mut self, prog: &Program) -> CResult<Checked> {
        // std overlays need their capability by mention (`use std::process::Command`)
        let mut caps = prog.caps.clone();
        caps.sort_by_key(|c| (c.2.file, c.2.line, c.2.col));
        for (cap, what, pos) in &caps {
            self.require(cap, what, *pos)?;
        }
        self.battery_files = prog.battery_files.clone();
        let flat = crate::modules::flatten(prog)?;
        self.overlay = flat.overlay;
        let items = flat.items;
        // pass 1: ADT and trait names
        for (m, item) in &items {
            self.enter_mod(m);
            match item {
                Item::Struct(s) => self.new_adt(&s.name, false, &s.derives, s.pos, &s.generics)?,
                Item::Enum(e) => self.new_adt(&e.name, true, &e.derives, e.pos, &e.generics)?,
                Item::Trait(t) => {
                    if self.adt_by_name.contains_key(&t.name) || self.trait_by_name.contains_key(&t.name) {
                        return Err(Diag::new("H011", format!("the name `{}` is defined multiple times", t.name), t.pos));
                    }
                    let sp = self.new_param("Self");
                    let tgens: Vec<ParamId> = t.generics.iter().map(|g| self.new_param(&g.name)).collect();
                    let tid = self.traits.len() as u32;
                    self.trait_by_name.insert(t.name.clone(), tid);
                    self.trait_by_name.insert(self.abs(&t.name), tid);
                    self.g_trait.insert(self.abs(&t.name), tid);
                    self.traits.push(TraitDef {
                        name: t.name.clone(),
                        pos: t.pos,
                        self_param: sp,
                        generics: tgens,
                        supers: vec![],
                        methods: vec![],
                        assoc_types: t.assoc_types.iter().map(|x| x.0.clone()).collect(),
                    });
                }
                _ => {}
            }
        }
        for (m, item) in &items {
            self.enter_mod(m);
            if let Item::Use(u) = item {
                self.add_use(u)?;
            }
        }
        // pass 2: ADT fields, bounds of type parameters
        for (m, item) in &items {
            self.enter_mod(m);
            match item {
                Item::Struct(s) => {
                    let id = self.adt_by_name[&s.name];
                    self.generic_env = self.adt_env(id);
                    self.bounds_for(id, &s.generics)?;
                    let (fields, kind) = self.fields_of(&s.fields)?;
                    self.adts[id as usize].variants = vec![VariantDef { name: s.name.clone(), fields, kind, disc: 0 }];
                    self.generic_env.clear();
                }
                Item::Enum(e) => {
                    let id = self.adt_by_name[&e.name];
                    self.generic_env = self.adt_env(id);
                    self.bounds_for(id, &e.generics)?;
                    let mut vs = Vec::new();
                    let mut next_disc: i64 = 0;
                    let mut seen = HashSet::new();
                    for v in &e.variants {
                        if !seen.insert(v.name.clone()) {
                            return Err(Diag::new("H011", format!("variant `{}` is defined multiple times", v.name), v.pos));
                        }
                        let (fields, kind) = self.fields_of(&v.fields)?;
                        let disc = match &v.disc {
                            Some(d) => self.const_eval_int(d)? as i64,
                            None => next_disc,
                        };
                        next_disc = disc + 1;
                        vs.push(VariantDef { name: v.name.clone(), fields, kind, disc });
                    }
                    self.adts[id as usize].variants = vs;
                    self.generic_env.clear();
                }
                _ => {}
            }
        }
        let deferred = std::mem::take(&mut self.deferred_uses);
        self.deferring_uses = true;
        for (m, u) in &deferred {
            self.enter_mod(m);
            self.add_use(u)?;
        }
        // traits: supertraits and method signatures
        for (m, item) in &items {
            self.enter_mod(m);
            if let Item::Trait(t) = item {
                self.declare_trait(t)?;
            }
        }
        for (m, item) in &items {
            self.enter_mod(m);
            match item {
                Item::Const(c) => {
                    let ty = self.ty_of(&c.ty)?;
                    if self.const_by_name.contains_key(&c.name) || self.fn_by_name.contains_key(&c.name) {
                        return Err(Diag::new("H011", format!("the name `{}` is defined multiple times", c.name), c.pos));
                    }
                    let cid = self.consts.len() as u32;
                    self.const_by_name.insert(c.name.clone(), cid);
                    self.const_by_name.insert(self.abs(&c.name), cid);
                    self.g_const.insert(self.abs(&c.name), cid);
                    self.consts.push(ConstDef { name: c.name.clone(), ty, expr: c.value.clone(), module: self.cur_mod.clone() });
                }
                Item::Fn(f) => {
                    if self.fn_by_name.contains_key(&f.name) {
                        return Err(Diag::new("H011", format!("the name `{}` is defined multiple times", f.name), f.pos));
                    }
                    let id = self.declare_fn(f, None, None, &[], true)?;
                    self.fn_by_name.insert(f.name.clone(), id);
                    self.fn_by_name.insert(self.abs(&f.name), id);
                    self.g_fn.insert(self.abs(&f.name), id);
                }
                _ => {}
            }
        }
        for (m, item) in &items {
            self.enter_mod(m);
            if let Item::Impl(im) = item {
                self.declare_impl(im)?;
            }
        }
        if let Some(d) = Diag::many(self.coherence_and_orphan_errors()) {
            return Err(d);
        }
        // consts bodies
        for i in 0..self.consts.len() {
            let c = self.consts[i].clone();
            self.enter_mod(&c.module);
            self.begin_body(c.ty.clone(), None);
            let t = self.check_expr(&c.expr, Some(&c.ty))?;
            self.unify(&c.ty, &t, c.expr.pos)?;
            self.end_body()?;
        }
        // fn bodies: an error ends its body; the other bodies are still checked
        let mut errors = Vec::new();
        for i in 0..self.fns.len() {
            self.cur_nodes.clear();
            if let Err(d) = self.check_fn(i as FnId) {
                errors.push(d);
                // forget the failed body: it is neither finalized nor borrow-checked
                for id in std::mem::take(&mut self.cur_nodes) {
                    self.t.ty.remove(&id);
                    self.t.res.remove(&id);
                    self.t.inst.remove(&id);
                    self.t.coerce.remove(&id);
                    self.t.closures.remove(&id);
                    self.node_pos.remove(&id);
                }
                self.fns[i].has_body = false;
                self.pending.clear();
                self.closures.clear();
                self.loops.clear();
                self.generic_env.clear();
                self.assoc_env.clear();
                self.pat_ref = None;
                self.strict_args = false;
            }
        }
        self.body_errors = errors;
        self.enter_mod("");
        let main = match self.fn_by_name.get("main") {
            Some(m) => *m,
            None => return Err(Diag::new("H002", "`main` function not found", Pos { line: 1, col: 1, file: 0, site: None })),
        };
        let mf = &self.fns[main as usize];
        if !mf.params.is_empty() {
            return Err(Diag::new("H003", "`main` function cannot take parameters", mf.decl.pos));
        }
        // finalize: zonk tables, report unresolved
        let mut keys: Vec<NodeId> = self.t.ty.keys().cloned().collect();
        keys.sort();
        for k in keys {
            let z = self.final_ty(&self.t.ty[&k]);
            if has_var(&z) {
                let pos = self.node_pos.get(&k).cloned().unwrap_or_default();
                return Err(Diag::new("H005", format!("type annotations needed: cannot infer type `{}`", self.show(&z)), pos));
            }
            let raw = self.zonk(&self.t.ty[&k]);
            self.t.raw_ty.insert(k, raw);
            self.t.ty.insert(k, z);
        }
        for l in 0..self.t.locals.len() {
            let raw = self.zonk(&self.t.locals[l].ty);
            self.t.raw_locals.push(raw);
            let z = self.final_ty(&self.t.locals[l].ty);
            self.t.locals[l].ty = z;
        }
        let mut closures = std::mem::take(&mut self.t.closures);
        for c in closures.values_mut() {
            c.params = c.params.iter().map(|p| self.final_ty(p)).collect();
            c.ret = self.final_ty(&c.ret);
        }
        self.t.closures = closures;
        let ik: Vec<NodeId> = self.t.inst.keys().cloned().collect();
        // with `impl Tr for &X` in the program, `T = &X` keeps its reference so
        // the instance dispatches to that impl (rustc); otherwise instances
        // see types without references
        let ref_impls = self.impls.iter().any(|im| im.self_ref.is_some());
        for k in ik {
            let levels = self.inst_ref_levels.get(&k).cloned().unwrap_or_default();
            let z: Vec<Ty> = self.t.inst[&k]
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    let mut z = self.zonk(t);
                    match levels.get(i).cloned().flatten() {
                        Some(n) if ref_impls => {
                            for _ in 0..n {
                                if let Ty::Ref(_, x) = z {
                                    z = *x;
                                }
                            }
                            match z {
                                Ty::Ref(m, inner) => Ty::Ref(m, Box::new(strip_all(&inner))),
                                z => strip_all(&z),
                            }
                        }
                        _ => strip_all(&z),
                    }
                })
                .collect();
            if z.iter().any(has_var) {
                let pos = self.node_pos.get(&k).cloned().unwrap_or_default();
                return Err(Diag::new("H005", "type annotations needed: cannot infer a generic argument", pos));
            }
            self.t.inst.insert(k, z);
        }
        let ck: Vec<NodeId> = self.t.coerce.keys().cloned().collect();
        for k in ck {
            let c = match self.t.coerce[&k].clone() {
                Coerce::Dyn { src, trait_, mut_ref } => Coerce::Dyn { src: self.final_ty(&src), trait_, mut_ref },
                Coerce::Iter { src } => Coerce::Iter { src: self.final_ty(&src) },
            };
            self.t.coerce.insert(k, c);
        }
        let resk: Vec<NodeId> = self.t.res.keys().cloned().collect();
        for k in resk {
            let r = self.t.res[&k].clone();
            let r2 = match r {
                Res::Native(n, Aux::Ty(t)) => Res::Native(n, Aux::Ty(self.final_ty(&t))),
                Res::Method { target: MethodTarget::Native(n, Aux::Ty(t)), self_kind, recv_iter } => {
                    Res::Method { target: MethodTarget::Native(n, Aux::Ty(self.final_ty(&t))), self_kind, recv_iter }
                }
                Res::Default(t) => Res::Default(self.final_ty(&t)),
                other => other,
            };
            self.t.res.insert(k, r2);
        }
        let adt_refs: Vec<bool> =
            self.adts.iter().map(|a| a.variants.iter().any(|v| v.fields.iter().any(|f| contains_ref(&f.1)))).collect();
        for f in self.fns.iter_mut() {
            f.raw_params = f.params.clone();
            f.raw_ret = f.ret.clone();
            f.params = f.params.iter().map(strip_all).collect();
            f.ret = strip_all(&f.ret);
        }
        for a in self.adts.iter_mut() {
            for v in a.variants.iter_mut() {
                for f in v.fields.iter_mut() {
                    f.1 = strip_all(&f.1);
                }
            }
        }
        for c in self.consts.iter_mut() {
            c.ty = strip_all(&c.ty);
        }
        for im in self.impls.iter_mut() {
            im.self_ty = strip_all(&im.self_ty);
            for a in im.assoc.iter_mut() {
                a.1 = strip_all(&a.1);
            }
        }
        Ok(Checked {
            errors: std::mem::take(&mut self.body_errors),
            adt_refs,
            files: prog.files.clone(),
            sources: prog.sources.clone(),
            adts: self.adts,
            traits: self.traits,
            impls: self.impls,
            params: self.params,
            fns: self.fns,
            consts: self.consts,
            t: self.t,
            main,
        })
    }

    fn add_use(&mut self, u: &UseDecl) -> CResult<()> {
        for (path, alias, pos) in &u.entries {
            let pos = *pos;
            let first = path.first().map(|s| s.as_str()).unwrap_or("");
            if first == "std" || first == "core" || first == "alloc" {
                let rest = path[1..].join("::");
                // capabilities are required by mention, not by reachability
                if rest == "fs" || rest.starts_with("fs::") {
                    for cap in fs_caps(rest.trim_start_matches("fs").trim_start_matches("::")) {
                        self.require(cap, &format!("std::{}", rest), pos)?;
                    }
                }
                if rest == "env::var" || rest == "env::vars" {
                    self.require("env", &format!("std::{}", rest), pos)?;
                }
                match STD_ITEMS.iter().find(|(p, _)| *p == rest) {
                    Some((_, canon)) => match alias {
                        Some(a) => {
                            let imp = if let Some(m) = canon.strip_prefix("mod:") {
                                Import::Module(m.to_string())
                            } else {
                                Import::Std(canon.to_string())
                            };
                            self.imports.insert(a.clone(), imp);
                        }
                        None => {
                            // glob import of a std module: import all its items
                            let prefix = format!("{}::", rest);
                            for (p, canon) in STD_ITEMS {
                                if let Some(name) = p.strip_prefix(&prefix) {
                                    if !name.contains("::") && !canon.starts_with("mod:") {
                                        self.imports.insert(name.to_string(), Import::Std(canon.to_string()));
                                    }
                                }
                            }
                        }
                    },
                    None => {
                        if rest.starts_with("io")
                            || rest.starts_with("fs")
                            || rest.starts_with("env")
                            || rest.starts_with("process")
                            || rest.starts_with("thread")
                            || rest.starts_with("time")
                            || rest.starts_with("net")
                        {
                            return Err(Diag::new("H010", format!("`std::{}` is not available in hrust", rest), pos));
                        }
                        return Err(Diag::new("H010", format!("`std::{}` is not supported", rest), pos));
                    }
                }
                continue;
            }
            let (first, rest) = if first == "crate" || first == "self" {
                (path.get(1).map(|s| s.as_str()).unwrap_or(""), &path[2.min(path.len())..])
            } else {
                (first, &path[1..])
            };
            if let Some(&adt) = self.adt_by_name.get(first) {
                if rest.is_empty() {
                    if let Some(a) = alias {
                        self.imports.insert(a.clone(), Import::Adt(adt));
                    }
                    continue;
                }
                if rest.len() == 1 && self.adts[adt as usize].is_enum && self.adts[adt as usize].variants.is_empty() && !self.deferring_uses
                {
                    // variants are not known yet: resolve after the item types
                    self.deferred_uses.push((self.cur_mod.clone(), u.clone()));
                    continue;
                }
                if rest.len() == 1 && self.adts[adt as usize].is_enum {
                    let vn = &rest[0];
                    let idx = self.enum_variant_names(adt).iter().position(|n| n == vn);
                    match idx {
                        Some(i) => {
                            self.imports.insert(alias.clone().unwrap_or(vn.clone()), Import::Variant(adt, i as u32));
                        }
                        None => return Err(Diag::new("H002", format!("no variant `{}` in enum `{}`", vn, first), pos)),
                    }
                    continue;
                }
                if rest.is_empty() && alias.is_none() && self.adts[adt as usize].variants.is_empty() && !self.deferring_uses {
                    self.deferred_uses.push((self.cur_mod.clone(), u.clone()));
                    continue;
                }
            }
            if alias.is_none() && rest.is_empty() {
                if let Some(&adt) = self.adt_by_name.get(first) {
                    let _ = adt;
                    continue;
                }
            }
            if alias.is_none() {
                if let Some(&adt) = self.adt_by_name.get(first) {
                    let names = self.enum_variant_names(adt);
                    for (i, n) in names.iter().enumerate() {
                        self.imports.insert(n.clone(), Import::Variant(adt, i as u32));
                    }
                    continue;
                }
            }
            return Err(Diag::new("H002", format!("unresolved import `{}`", path.join("::")), pos));
        }
        Ok(())
    }

    fn enum_variant_names(&self, adt: AdtId) -> Vec<String> {
        // variants may not be filled yet: read from adt def if available
        self.adts[adt as usize].variants.iter().map(|v| v.name.clone()).collect::<Vec<_>>()
    }

    fn fields_of(&mut self, f: &Fields) -> CResult<(Vec<(String, Ty)>, FieldsKind)> {
        Ok(match f {
            Fields::Named(fs) => {
                let mut out = Vec::new();
                let mut seen = HashSet::new();
                for (n, t, p) in fs {
                    if !seen.insert(n.clone()) {
                        return Err(Diag::new("H011", format!("field `{}` is already declared", n), *p));
                    }
                    out.push((n.clone(), self.ty_of(t)?));
                }
                (out, FieldsKind::Named)
            }
            Fields::Tuple(ts) => {
                let mut out = Vec::new();
                for (i, t) in ts.iter().enumerate() {
                    out.push((i.to_string(), self.ty_of(t)?));
                }
                (out, FieldsKind::Tuple)
            }
            Fields::Unit => (vec![], FieldsKind::Unit),
        })
    }

    fn bounds_for(&mut self, a: AdtId, gs: &[GenericParam]) -> CResult<()> {
        let ids = self.adts[a as usize].generics.clone();
        for (id, g) in ids.iter().zip(gs.iter()) {
            for b in &g.bounds {
                if let Some((tr, assoc)) = self.bound_of(b)? {
                    self.params[*id as usize].bounds.push(tr);
                    self.params[*id as usize].assoc.extend(assoc);
                }
            }
        }
        Ok(())
    }

    /// Declare a function signature. `outer` are the enclosing impl's/trait's
    /// generic parameters (already in `generic_env`).
    fn declare_fn(&mut self, f: &FnDecl, owner: Option<AdtId>, self_ty: Option<Ty>, outer: &[ParamId], has_body: bool) -> CResult<FnId> {
        let saved_env = self.generic_env.clone();
        let own = self.declare_generics(&f.generics)?;
        let saved_self = self.self_ty.clone();
        if self_ty.is_some() {
            self.self_ty = self_ty.clone();
        }
        let mut params = Vec::new();
        if let Some((k, _)) = f.self_param {
            let st = match &self_ty {
                Some(t) => t.clone(),
                None => return Err(Diag::new("H002", "`self` parameter is only allowed in impls and traits", f.pos)),
            };
            params.push(match k {
                SelfKind::Value => st,
                SelfKind::Ref => Ty::Ref(false, Box::new(st)),
                SelfKind::RefMut => Ty::Ref(true, Box::new(st)),
            });
        }
        for p in &f.params {
            params.push(self.ty_of(&p.ty)?);
        }
        let ret = match &f.ret {
            Some(t) => self.ty_of(t)?,
            None => Ty::unit(),
        };
        let env: Vec<(String, Ty)> = self.generic_env.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        self.generic_env = saved_env;
        let ret_flow = sig_flows(f, &self.impl_lts)?;
        self.self_ty = saved_self;
        let name = match (&owner, &self_ty) {
            (Some(o), _) => format!("{}::{}", self.adts[*o as usize].name, f.name),
            (None, Some(t)) => format!("<{}>::{}", self.show(t), f.name),
            (None, None) => f.name.clone(),
        };
        let mut generics = outer.to_vec();
        generics.extend(own);
        self.fns.push(FnDef {
            name,
            params,
            ret,
            self_kind: f.self_param.map(|x| x.0),
            decl: f.clone(),
            owner,
            param_pats: vec![],
            generics,
            env,
            self_ty,
            assoc: self.assoc_env.clone(),
            has_body,
            module: self.cur_mod.clone(),
            raw_params: vec![],
            raw_ret: Ty::unit(),
            ret_flow,
        });
        Ok(self.fns.len() as u32 - 1)
    }

    fn declare_trait(&mut self, t: &TraitDecl) -> CResult<()> {
        let tid = self.trait_by_name[&t.name];
        let sp = self.traits[tid as usize].self_param;
        let mut supers = Vec::new();
        for b in &t.supertraits {
            if let Some((tr, _)) = self.bound_of(b)? {
                supers.push(tr);
            }
        }
        self.params[sp as usize].bounds.push(TraitRef::User(tid));
        self.traits[tid as usize].supers = supers;
        let tgens = self.traits[tid as usize].generics.clone();
        // `Self: Trait<T, ..>` inside the trait
        for (k, g) in tgens.iter().enumerate() {
            self.params[sp as usize].assoc.push((format!("#{}#{}", tid, k), Ty::Param(*g)));
        }
        let saved_env = self.generic_env.clone();
        for g in &tgens {
            self.generic_env.insert(self.params[*g as usize].name.clone(), Ty::Param(*g));
        }
        for (g, gp) in tgens.iter().zip(t.generics.iter()) {
            for b in &gp.bounds {
                if let Some((tr, assoc)) = self.bound_of(b)? {
                    self.params[*g as usize].bounds.push(tr);
                    self.params[*g as usize].assoc.extend(assoc);
                }
            }
        }
        let mut outer = vec![sp];
        outer.extend(tgens.iter().cloned());
        let mut seen = HashSet::new();
        for (m, has_body) in &t.methods {
            if !seen.insert(m.name.clone()) {
                self.generic_env = saved_env;
                return Err(Diag::new("H011", format!("duplicate definitions with name `{}`", m.name), m.pos));
            }
            let id = self.declare_fn(m, None, Some(Ty::Param(sp)), &outer, *has_body)?;
            self.fns[id as usize].name = format!("{}::{}", t.name, m.name);
            self.traits[tid as usize].methods.push(TraitMethod { name: m.name.clone(), fn_id: id, has_default: *has_body });
        }
        self.generic_env = saved_env;
        Ok(())
    }

    fn declare_impl(&mut self, im: &ImplDecl) -> CResult<()> {
        let saved_env = std::mem::take(&mut self.generic_env);
        let gs = self.declare_generics(&im.generics)?;
        let self_ty = self.ty_of(&im.ty)?;
        let self_ref = match &self_ty {
            Ty::Ref(m, _) => Some(*m),
            _ => None,
        };
        self.impl_lts = match &im.ty {
            TypeExpr::Path(p) => p.segs.last().map(|s| s.lifetimes.clone()).unwrap_or_default(),
            _ => vec![],
        };
        let adt = match &self_ty {
            Ty::Adt(a) | Ty::Inst(a, _) => Some(*a),
            _ => None,
        };
        let trait_name = match &im.trait_ {
            Some(t) => Some(self.trait_canon(t)?),
            None => None,
        };
        let mut trait_args = Vec::new();
        if let (Some(TraitRef::User(tid)), Some(tp)) = (&trait_name, &im.trait_) {
            let want = self.traits[*tid as usize].generics.len();
            let given = &tp.segs.last().unwrap().generics;
            if given.len() != want {
                return Err(Diag::new("H004", format!("trait takes {} generic arguments but {} were supplied", want, given.len()), tp.pos));
            }
            for g in given {
                let t = self.ty_of(g)?;
                trait_args.push(t);
            }
        }
        let header_args = match (&trait_name, &im.trait_) {
            (Some(TraitRef::Std(n)), Some(tp)) => {
                let mut v = Vec::new();
                for g in &tp.segs.last().unwrap().generics {
                    v.push(self.ty_of(g)?);
                }
                if v.is_empty() && op_method(n).is_some() && !matches!(n.as_str(), "Neg" | "Not") {
                    v.push(self_ty.clone());
                }
                v
            }
            _ => trait_args.clone(),
        };
        // the orphan rule and inherent impls on std types, all reported as rustc does
        let foreign = match &trait_name {
            Some(TraitRef::Std(n)) => self
                .orphan_error(im, &gs, &self_ty, &header_args)
                .map(|d| (d, self.overlaps_std_impl(n, &self_ty, is_box(&im.ty), &header_args))),
            Some(TraitRef::User(_)) => None,
            None => self.inherent_error(im, &self_ty).map(|d| (d, false)),
        };
        if let Some((d, early)) = foreign {
            if trait_name.is_some() {
                // kept (without items) for the overlap check
                self.orphan_errs.push((self.impls.len(), early, d));
                self.impls.push(ImplDef {
                    trait_: trait_name,
                    trait_args,
                    header_args,
                    generics: gs,
                    self_ty,
                    boxed: is_box(&im.ty),
                    self_ref,
                    methods: HashMap::new(),
                    assoc: vec![],
                    pos: im.pos,
                });
            } else {
                self.inherent_errs.push(d);
            }
            self.impl_lts.clear();
            self.generic_env = saved_env;
            return Ok(());
        }
        let adt_inherent = match (adt, &trait_name) {
            (Some(a), None) => a,
            (None, None) => {
                return Err(Diag::new(
                    "H010",
                    "inherent impl blocks are only supported for structs and enums defined in the program",
                    im.pos,
                ))
            }
            (_, Some(_)) => u32::MAX,
        };
        let plain_adt = match &self_ty {
            Ty::Adt(a) => Some(*a),
            _ => None,
        };
        self.self_ty = Some(self_ty.clone());
        let mut assoc = Vec::new();
        for (n, te, _) in &im.assoc_types {
            let t = self.ty_of(te)?;
            assoc.push((n.clone(), t));
        }
        self.assoc_env = assoc.clone();
        for c in &im.consts {
            if trait_name.is_some() {
                return Err(Diag::new("H010", "associated constants in trait impls are not supported", c.pos));
            }
            let ty = self.ty_of(&c.ty)?;
            let id = self.consts.len() as u32;
            self.consts.push(ConstDef { name: c.name.clone(), ty, expr: c.value.clone(), module: self.cur_mod.clone() });
            self.adts[adt_inherent as usize].consts.insert(c.name.clone(), id);
        }
        let mut methods = HashMap::new();
        for f in &im.fns {
            let id = self.declare_fn(f, adt, Some(self_ty.clone()), &gs, true)?;
            if methods.insert(f.name.clone(), id).is_some() {
                return Err(Diag::new("H011", format!("duplicate definitions with name `{}`", f.name), f.pos));
            }
            match &trait_name {
                None => {
                    if self.adts[adt_inherent as usize].methods.insert(f.name.clone(), id).is_some() {
                        return Err(Diag::new("H011", format!("duplicate definitions with name `{}`", f.name), f.pos));
                    }
                }
                Some(TraitRef::Std(t)) => {
                    let ok = matches!(
                        (t.as_str(), f.name.as_str()),
                        ("Display", "fmt") | ("Debug", "fmt") | ("Default", "default") | ("From", "from") | ("Iterator", "next")
                    ) || op_method(t) == Some(f.name.as_str());
                    if !ok || (t == "From" && self.fns[id as usize].params.len() != 1) {
                        return Err(Diag::new("H014", format!("method `{}` is not a member of trait `{}`", f.name, t), f.pos));
                    }
                    if let Some(a) = plain_adt {
                        match t.as_str() {
                            "Display" => self.adts[a as usize].display = Some(id),
                            "Debug" => {
                                self.adts[a as usize].debug = Some(id);
                                self.adts[a as usize].derives.insert("Debug".to_string());
                            }
                            "Default" => self.adts[a as usize].default_fn = Some(id),
                            "From" => {
                                let from_ty = self.fns[id as usize].params[0].clone();
                                self.adts[a as usize].from.push((from_ty, id));
                            }
                            _ => {}
                        }
                    } else if t == "From" {
                        return Err(Diag::new("H010", "`impl From` is supported for non-generic structs and enums", im.pos));
                    } else if t == "Debug" {
                        return Err(Diag::new("H010", "manual `impl Debug` is supported for non-generic structs and enums", im.pos));
                    }
                }
                Some(TraitRef::User(tid)) => {
                    let tr = &self.traits[*tid as usize];
                    let decl = match tr.methods.iter().find(|m| m.name == f.name) {
                        Some(m) => m.fn_id,
                        None => {
                            return Err(Diag::new("H014", format!("method `{}` is not a member of trait `{}`", f.name, tr.name), f.pos))
                        }
                    };
                    let d = &self.fns[decl as usize];
                    if d.self_kind != self.fns[id as usize].self_kind || d.params.len() != self.fns[id as usize].params.len() {
                        return Err(Diag::new(
                            "H014",
                            format!("method `{}` has an incompatible signature for trait `{}`", f.name, tr.name),
                            f.pos,
                        ));
                    }
                }
            }
        }
        // required items
        match &trait_name {
            Some(TraitRef::User(tid)) => {
                let tr = self.traits[*tid as usize].clone();
                for m in &tr.methods {
                    if !m.has_default && !methods.contains_key(&m.name) {
                        return Err(Diag::new("H014", format!("not all trait items implemented, missing: `{}`", m.name), im.pos));
                    }
                }
                for at in &tr.assoc_types {
                    if !assoc.iter().any(|x| &x.0 == at) {
                        return Err(Diag::new("H014", format!("not all trait items implemented, missing: `{}`", at), im.pos));
                    }
                }
            }
            Some(TraitRef::Std(t)) if t == "Iterator" && (!methods.contains_key("next") || !assoc.iter().any(|x| x.0 == "Item")) => {
                return Err(Diag::new("H014", "not all trait items implemented, missing: `Item`, `next`", im.pos));
            }
            _ => {}
        }
        self.impls.push(ImplDef {
            trait_: trait_name,
            trait_args,
            header_args,
            generics: gs,
            self_ty,
            boxed: is_box(&im.ty),
            self_ref,
            methods,
            assoc,
            pos: im.pos,
        });
        self.self_ty = None;
        self.assoc_env.clear();
        self.impl_lts.clear();
        self.generic_env = saved_env;
        Ok(())
    }

    fn trait_canon(&self, p: &Path) -> CResult<TraitRef> {
        let names = p.names();
        if names.len() == 1 {
            if let Some(&t) = self.trait_by_name.get(names[0]) {
                return Ok(TraitRef::User(t));
            }
        }
        let canon = self.canon_path(&names);
        match canon.as_deref() {
            Some("Display") | Some("Debug") | Some("Default") | Some("From") | Some("Iterator") => Ok(TraitRef::Std(canon.unwrap())),
            Some(c) if op_method(c).is_some() => Ok(TraitRef::Std(c.to_string())),
            Some(c @ ("Clone" | "Copy" | "PartialEq" | "Eq" | "PartialOrd" | "Ord" | "Hash")) => {
                Err(Diag::new("H010", format!("manual `impl {}` is not supported; use #[derive({})]", c, c), p.pos))
            }
            _ => {
                if names.len() == 1 && canon.is_none() {
                    return Err(Diag::new("H002", format!("cannot find trait `{}` in this scope", names[0]), p.pos));
                }
                Err(Diag::new("H010", format!("implementing trait `{}` is not supported", names.join("::")), p.pos))
            }
        }
    }

    /// Canonical name of a std/prelude path, or None.
    fn canon_path(&self, names: &[&str]) -> Option<String> {
        if names.is_empty() {
            return None;
        }
        let first = names[0];
        if self.in_builtin_sig && names.len() == 1 && !self.imports.contains_key(first) {
            if let Some((_, c)) = STD_ITEMS.iter().find(|(_, c)| *c == first) {
                return Some(c.to_string());
            }
        }
        if first == "std" || first == "core" || first == "alloc" {
            let rest = names[1..].join("::");
            return STD_ITEMS.iter().find(|(p, _)| *p == rest).map(|(_, c)| c.trim_start_matches("mod:").to_string());
        }
        if let Some(imp) = self.imports.get(first) {
            match imp {
                Import::Module(m) => {
                    if names.len() == 1 {
                        return Some(m.clone());
                    }
                    let rest = format!("{}::{}", m, names[1..].join("::"));
                    return STD_ITEMS.iter().find(|(p, _)| *p == rest).map(|(_, c)| c.trim_start_matches("mod:").to_string());
                }
                Import::Std(s) if names.len() == 1 => return Some(s.clone()),
                Import::Std(s) => return Some(format!("{}::{}", s, names[1..].join("::"))),
                _ => return None,
            }
        }
        if names.len() == 1 && PRELUDE.contains(&first) {
            return Some(first.to_string());
        }
        None
    }

    // ------------------------------------------------------------ types from syntax

    pub fn ty_of(&mut self, t: &TypeExpr) -> CResult<Ty> {
        self.ty_of_env(t, None)
    }

    fn ty_of_env(&mut self, t: &TypeExpr, env: Option<&HashMap<String, Ty>>) -> CResult<Ty> {
        Ok(match t {
            TypeExpr::Ref(m, inner, _, _) => Ty::Ref(*m, Box::new(self.ty_of_env(inner, env)?)),
            TypeExpr::Tuple(ts, _) => Ty::Tuple(ts.iter().map(|x| self.ty_of_env(x, env)).collect::<CResult<_>>()?),
            TypeExpr::Array(e, n, _) => {
                let et = self.ty_of_env(e, env)?;
                let n = self.const_eval_int(n)?;
                Ty::Array(Box::new(et), n as usize)
            }
            TypeExpr::Slice(e, _) => Ty::App(Con::Slice, vec![self.ty_of_env(e, env)?]),
            TypeExpr::Fn(ps, r, _) => {
                let ps = ps.iter().map(|x| self.ty_of_env(x, env)).collect::<CResult<_>>()?;
                let r = match r {
                    Some(r) => self.ty_of_env(r, env)?,
                    None => Ty::unit(),
                };
                Ty::Fn(ps, Box::new(r))
            }
            TypeExpr::Never(_) => Ty::Never,
            TypeExpr::Infer(_) => self.fresh(),
            TypeExpr::Path(p) => self.ty_of_path(p, env)?,
            TypeExpr::Dyn(bounds, pos) => {
                let mut tr = None;
                for b in bounds {
                    if let TypeExpr::Path(p) = b {
                        if p.segs.len() == 1 {
                            if let Some(&t) = self.trait_by_name.get(p.last()) {
                                if tr.is_some() {
                                    return Err(Diag::new("H010", "only one non-marker trait is allowed in `dyn`", *pos));
                                }
                                tr = Some(t);
                                continue;
                            }
                        }
                    }
                    return Err(Diag::new("H010", "`dyn` is supported for traits defined in the program (and `dyn Fn`)", *pos));
                }
                match tr {
                    Some(t) => Ty::Dyn(t),
                    None => return Err(Diag::new("H010", "`dyn` needs a trait", *pos)),
                }
            }
            TypeExpr::Impl(bounds, pos) => {
                for b in bounds {
                    if let TypeExpr::Path(p) = b {
                        if self.canon_path(&p.names()).as_deref() == Some("Iterator") {
                            let item = match p.segs.last().unwrap().assoc.iter().find(|x| x.0 == "Item") {
                                Some((_, t)) => self.ty_of_env(t, env)?,
                                None => return Err(Diag::new("H010", "`impl Iterator` needs `<Item = T>`", *pos)),
                            };
                            return Ok(Ty::iter(item));
                        }
                    }
                }
                return Err(Diag::new("H010", "`impl Trait` in this position is supported for `Iterator` and `Fn` traits", *pos));
            }
        })
    }

    fn generic_args(&mut self, seg: &PathSeg, n: usize, env: Option<&HashMap<String, Ty>>) -> CResult<Vec<Ty>> {
        if seg.generics.is_empty() {
            return Ok((0..n).map(|_| self.fresh()).collect());
        }
        if seg.generics.len() != n {
            return Err(Diag::new(
                "H004",
                format!("`{}` takes {} generic arguments but {} were supplied", seg.name, n, seg.generics.len()),
                seg.pos,
            ));
        }
        seg.generics.iter().map(|g| self.ty_of_env(g, env)).collect()
    }

    fn ty_of_path(&mut self, p: &Path, env: Option<&HashMap<String, Ty>>) -> CResult<Ty> {
        let last = p.segs.last().unwrap();
        if p.segs.len() == 1 {
            let n = last.name.as_str();
            if let Some(env) = env {
                if let Some(t) = env.get(n) {
                    return Ok(t.clone());
                }
                match n {
                    "Pattern" => return Ok(self.fresh()),
                    "AsPath" | "AsOsStr" => {
                        let v = self.fresh();
                        if let Ty::Var(id) = v {
                            self.path_params.push((id, if n == "AsPath" { "AsRef<Path>" } else { "AsRef<OsStr>" }));
                        }
                        return Ok(v);
                    }
                    "CowStr" => return Ok(Ty::App(Con::CowStr, vec![])),
                    "PathDisplay" => return Ok(Ty::App(Con::PathDisplay, vec![])),
                    "ReadDir" => return Ok(read_dir_ty()),
                    "Iter" => {
                        let a = self.generic_args(last, 1, Some(env))?;
                        return Ok(Ty::App(Con::Iter, a));
                    }
                    "Entry" => {
                        let a = self.generic_args(last, 2, Some(env))?;
                        return Ok(Ty::App(Con::Entry, a));
                    }
                    "Range" => {
                        let a = self.generic_args(last, 1, Some(env))?;
                        return Ok(Ty::App(Con::Range, a));
                    }
                    "FmtError" => return Ok(Ty::App(Con::FmtError, vec![])),
                    "Ordering" => return Ok(Ty::ordering()),
                    "Rc" | "Weak" | "RefCell" | "Cell" | "Mutex" | "RwLock" | "Atomic" | "Sender" | "Receiver" | "JoinHandle" => {
                        let c = match n {
                            "Rc" => Con::Rc,
                            "Weak" => Con::Weak,
                            "RefCell" => Con::RefCell,
                            "Mutex" => Con::Mutex,
                            "RwLock" => Con::RwLock,
                            "Atomic" => Con::Atomic,
                            "Sender" => Con::Sender,
                            "Receiver" => Con::Receiver,
                            "JoinHandle" => Con::JoinHandle,
                            _ => Con::Cell,
                        };
                        let a = self.generic_args(last, 1, Some(env))?;
                        return Ok(Ty::App(c, a));
                    }
                    "Duration" | "AtomicOrdering" | "PoisonError" | "RecvError" | "TryRecvError" | "JoinError" | "Scope" | "Instant"
                    | "SystemTime" | "SystemTimeError" | "IoError" | "Stdin" | "Stdout" => {
                        let c = match n {
                            "Instant" => Con::Instant,
                            "SystemTime" => Con::SystemTime,
                            "SystemTimeError" => Con::SystemTimeError,
                            "IoError" => Con::IoError,
                            "FromUtf8Error" => Con::Utf8Error,
                            "Stdin" => Con::Stdin,
                            "Stdout" => Con::Stdout,
                            "Duration" => Con::Duration,
                            "AtomicOrdering" => Con::AtomicOrdering,
                            "PoisonError" => Con::PoisonError,
                            "RecvError" => Con::RecvError,
                            "TryRecvError" => Con::TryRecvError,
                            "Scope" => Con::Scope,
                            _ => Con::JoinError,
                        };
                        return Ok(Ty::App(c, vec![]));
                    }
                    "SendError" => {
                        let a = self.generic_args(last, 1, Some(env))?;
                        return Ok(Ty::App(Con::SendError, a));
                    }
                    _ => {}
                }
            }
            if let Some(t) = self.generic_env.get(n) {
                return Ok(t.clone());
            }
            if let Some(i) = IntTy::from_name(n) {
                return Ok(Ty::Int(i));
            }
            match n {
                "i128" | "u128" => return Err(Diag::new("H010", "128-bit integers are not supported", p.pos)),
                "f64" => return Ok(Ty::Float(FloatTy::F64)),
                "f32" => return Ok(Ty::Float(FloatTy::F32)),
                "bool" => return Ok(Ty::Bool),
                "char" => return Ok(Ty::Char),
                "str" => return Ok(Ty::Str),
                "Self" => match &self.self_ty {
                    Some(t) => return Ok(t.clone()),
                    None => return Err(Diag::new("H002", "`Self` is only available in impls", p.pos)),
                },
                _ => {}
            }
            let adt = self.adt_by_name.get(n).cloned().or_else(|| match self.imports.get(n) {
                Some(Import::Adt(id)) => Some(*id),
                _ => None,
            });
            if let Some(id) = adt {
                let ng = self.adts[id as usize].generics.len();
                if ng == 0 {
                    if !last.generics.is_empty() {
                        return Err(Diag::new(
                            "H004",
                            format!("struct takes 0 generic arguments but {} were supplied", last.generics.len()),
                            p.pos,
                        ));
                    }
                    return Ok(Ty::Adt(id));
                }
                if last.generics.len() != ng {
                    return Err(Diag::new(
                        "H004",
                        format!("missing generics for `{}`: expected {} generic argument{}", n, ng, if ng == 1 { "" } else { "s" }),
                        p.pos,
                    ));
                }
                let args = last.generics.iter().map(|g| self.ty_of_env(g, env)).collect::<CResult<Vec<_>>>()?;
                return Ok(Ty::Inst(id, args));
            }
            if self.trait_by_name.contains_key(n) {
                return Err(Diag::new("H010", format!("trait objects need `dyn`: write `dyn {}`", n), p.pos));
            }
        }
        if p.segs.len() == 2 && p.segs[0].generics.is_empty() {
            // `Self::Item`, `T::Item`
            let (owner, item) = (p.segs[0].name.as_str(), p.segs[1].name.as_str());
            let ot = if owner == "Self" { self.self_ty.clone() } else { self.generic_env.get(owner).cloned() };
            if let Some(ot) = ot {
                if owner == "Self" {
                    if let Some((_, t)) = self.assoc_env.iter().find(|x| x.0 == item) {
                        return Ok(t.clone());
                    }
                }
                if let Ty::Param(pid) = ot {
                    if let Some((_, t)) = self.params[pid as usize].assoc.iter().find(|x| x.0 == item) {
                        return Ok(t.clone());
                    }
                }
                return Err(Diag::new("H010", format!("associated type `{}::{}` is not supported here", owner, item), p.pos));
            }
        }
        let names = p.names();
        let canon = self.canon_path(&names);
        let c = match canon.as_deref() {
            Some(c) => c.to_string(),
            None => {
                let known =
                    ["HashMap", "HashSet", "BTreeMap", "BTreeSet", "VecDeque", "Ordering", "ParseIntError", "ParseFloatError", "Formatter"];
                if names.len() == 1 && known.contains(&names[0]) {
                    return Err(Diag::new(
                        "H012",
                        format!("cannot find type `{}` in this scope (add `use std::...::{};`)", names[0], names[0]),
                        p.pos,
                    ));
                }
                return Err(Diag::new("H002", format!("cannot find type `{}` in this scope", names.join("::")), p.pos));
            }
        };
        Ok(match c.as_str() {
            "Vec" => Ty::App(Con::Vec, self.generic_args(last, 1, env)?),
            "String" => Ty::string(),
            "Option" => Ty::App(Con::Option, self.generic_args(last, 1, env)?),
            "Result" => {
                if last.generics.len() == 1 {
                    return Err(Diag::new("H010", "type aliases of `Result` are not supported", p.pos));
                }
                Ty::App(Con::Result, self.generic_args(last, 2, env)?)
            }
            "Box" => {
                let a = self.generic_args(last, 1, env)?;
                a[0].clone()
            }
            "Range" => Ty::App(Con::Range, self.generic_args(last, 1, env)?),
            "RangeInclusive" => Ty::App(Con::RangeInclusive, self.generic_args(last, 1, env)?),
            "HashMap" => Ty::App(Con::HashMap, self.generic_args(last, 2, env)?),
            "HashSet" => Ty::App(Con::HashSet, self.generic_args(last, 1, env)?),
            "BTreeMap" => Ty::App(Con::BTreeMap, self.generic_args(last, 2, env)?),
            "BTreeSet" => Ty::App(Con::BTreeSet, self.generic_args(last, 1, env)?),
            "VecDeque" => Ty::App(Con::Deque, self.generic_args(last, 1, env)?),
            "Rc" | "rc::Rc" => Ty::App(Con::Rc, self.generic_args(last, 1, env)?),
            "Weak" | "rc::Weak" => Ty::App(Con::Weak, self.generic_args(last, 1, env)?),
            "RefCell" | "cell::RefCell" => Ty::App(Con::RefCell, self.generic_args(last, 1, env)?),
            "Cell" | "cell::Cell" => Ty::App(Con::Cell, self.generic_args(last, 1, env)?),
            "Arc" | "sync::Arc" => Ty::App(Con::Rc, self.generic_args(last, 1, env)?),
            "Mutex" | "sync::Mutex" => Ty::App(Con::Mutex, self.generic_args(last, 1, env)?),
            "RwLock" | "sync::RwLock" => Ty::App(Con::RwLock, self.generic_args(last, 1, env)?),
            "Sender" | "sync::mpsc::Sender" => Ty::App(Con::Sender, self.generic_args(last, 1, env)?),
            "Receiver" | "sync::mpsc::Receiver" => Ty::App(Con::Receiver, self.generic_args(last, 1, env)?),
            "JoinHandle" | "thread::JoinHandle" => Ty::App(Con::JoinHandle, self.generic_args(last, 1, env)?),
            "Duration" | "time::Duration" => Ty::App(Con::Duration, vec![]),
            "Instant" | "time::Instant" => Ty::App(Con::Instant, vec![]),
            "SystemTime" | "time::SystemTime" => Ty::App(Con::SystemTime, vec![]),
            "io::Error" => Ty::App(Con::IoError, vec![]),
            "FromUtf8Error" => Ty::App(Con::Utf8Error, vec![]),
            "Path" => Ty::App(Con::Path, vec![]),
            "PathBuf" => Ty::App(Con::PathBuf, vec![]),
            "OsStr" => Ty::App(Con::OsStr, vec![]),
            "OsString" => Ty::App(Con::OsString, vec![]),
            "StripPrefixError" => Ty::App(Con::StripPrefixError, vec![]),
            "File" => Ty::App(Con::File, vec![]),
            "DirEntry" => Ty::App(Con::DirEntry, vec![]),
            "Metadata" => Ty::App(Con::Metadata, vec![]),
            "FileType" => Ty::App(Con::FileType, vec![]),
            "ReadDir" => read_dir_ty(),
            "BufReader" => {
                let a = self.generic_args(last, 1, env)?;
                if !matches!(self.resolve(&a[0]), Ty::App(Con::File, _) | Ty::Var(_)) {
                    return Err(Diag::new("H010", "`BufReader` is supported over `File` only", p.pos));
                }
                Ty::App(Con::BufReader, a)
            }
            "Cow" => {
                let a = self.generic_args(last, 1, env)?;
                if !matches!(self.resolve(&a[0]), Ty::Str | Ty::Var(_)) {
                    return Err(Diag::new("H010", "`Cow` is supported as `Cow<str>` only", p.pos));
                }
                Ty::App(Con::CowStr, vec![])
            }
            "io::Result" => {
                let a = self.generic_args(last, 1, env)?;
                Ty::result(a[0].clone(), Ty::App(Con::IoError, vec![]))
            }
            "AtomicOrdering" => Ty::App(Con::AtomicOrdering, vec![]),
            "AtomicUsize" => Ty::App(Con::Atomic, vec![Ty::Int(IntTy::Usize)]),
            "AtomicIsize" => Ty::App(Con::Atomic, vec![Ty::Int(IntTy::Isize)]),
            "AtomicU64" => Ty::App(Con::Atomic, vec![Ty::Int(IntTy::U64)]),
            "AtomicI64" => Ty::App(Con::Atomic, vec![Ty::Int(IntTy::I64)]),
            "AtomicU32" => Ty::App(Con::Atomic, vec![Ty::Int(IntTy::U32)]),
            "AtomicI32" => Ty::App(Con::Atomic, vec![Ty::Int(IntTy::I32)]),
            "AtomicBool" => Ty::App(Con::Atomic, vec![Ty::Bool]),
            "Ordering" => Ty::ordering(),
            "ParseIntError" => Ty::App(Con::ParseIntError, vec![]),
            "ParseFloatError" => Ty::App(Con::ParseFloatError, vec![]),
            "Formatter" | "fmt::Formatter" => Ty::App(Con::Formatter, vec![]),
            "fmt::Result" => Ty::result(Ty::unit(), Ty::App(Con::FmtError, vec![])),
            "fmt::Error" => Ty::App(Con::FmtError, vec![]),
            other => return Err(Diag::new("H010", format!("type `{}` is not supported", other), p.pos)),
        })
    }

    fn const_eval_int(&mut self, e: &Expr) -> CResult<i128> {
        match &e.kind {
            ExprKind::Lit(Lit::Int(v, _)) => Ok(*v as i128),
            ExprKind::Unary(UnOp::Neg, x) => Ok(-self.const_eval_int(x)?),
            ExprKind::Binary(op, a, b) => {
                let a = self.const_eval_int(a)?;
                let b = self.const_eval_int(b)?;
                Ok(match op {
                    BinOp::Add => a + b,
                    BinOp::Sub => a - b,
                    BinOp::Mul => a * b,
                    BinOp::Div if b != 0 => a / b,
                    BinOp::Rem if b != 0 => a % b,
                    BinOp::Shl => a << (b & 63),
                    _ => return Err(Diag::new("H010", "unsupported constant expression", e.pos)),
                })
            }
            ExprKind::Path(p) if p.segs.len() == 1 => match self.const_by_name.get(p.last()) {
                Some(&c) => {
                    let ex = self.consts[c as usize].expr.clone();
                    self.const_eval_int(&ex)
                }
                None => Err(Diag::new("H002", format!("cannot find constant `{}`", p.last()), e.pos)),
            },
            ExprKind::Cast(x, _) => self.const_eval_int(x),
            _ => Err(Diag::new("H010", "array lengths must be integer constants", e.pos)),
        }
    }

    // ------------------------------------------------------------ bodies

    fn begin_body(&mut self, ret: Ty, self_ty: Option<Ty>) {
        self.scopes = vec![vec![]];
        self.loops.clear();
        self.closures.clear();
        self.ret_ty = ret;
        self.self_ty = self_ty;
        self.pending.clear();
    }

    fn end_body(&mut self) -> CResult<()> {
        self.process_pending(false)?;
        // default numeric vars
        for v in 0..self.vars.len() {
            if self.vars[v].bound.is_none() {
                match self.vars[v].kind {
                    VarKind::Int => self.vars[v].bound = Some(Ty::Int(IntTy::I32)),
                    VarKind::Float => self.vars[v].bound = Some(Ty::Float(FloatTy::F64)),
                    VarKind::General => {}
                }
            }
        }
        self.process_pending(true)?;
        Ok(())
    }

    fn check_fn(&mut self, id: FnId) -> CResult<()> {
        let f = self.fns[id as usize].clone();
        if !f.has_body {
            return Ok(());
        }
        self.enter_mod(&f.module);
        let self_ty = f.self_ty.clone();
        self.begin_body(f.ret.clone(), self_ty.clone());
        self.generic_env = f.env.iter().cloned().collect();
        self.assoc_env = f.assoc.clone();
        let mut pats = Vec::new();
        let mut pi = 0;
        if let Some((_, m)) = f.decl.self_param {
            let pat =
                Pat { id: 0, pos: f.decl.pos, kind: PatKind::Ident { name: "self".into(), mutable: m, by_ref: ByRef::No, sub: None } };
            let lid = self.new_local("self", f.params[0].clone(), m);
            self.t.locals[lid as usize].owned = !matches!(f.params[0], Ty::Ref(..));
            self.t.binds.insert(u32::MAX - id, lid);
            pats.push(pat);
            pi = 1;
        }
        for (k, p) in f.decl.params.iter().enumerate() {
            let t = f.params[pi + k].clone();
            self.check_pat(&p.pat, &t, true)?;
            if !matches!(t, Ty::Ref(..)) {
                self.mark_owned(&p.pat);
            }
            pats.push(p.pat.clone());
        }
        let body_ty = self.check_block(&f.decl.body, Some(&f.ret))?;
        let pos = f.decl.body.tail.as_ref().map(|t| t.pos).unwrap_or(f.decl.body.pos);
        if !self.block_diverges(&f.decl.body, &body_ty) {
            self.unify(&f.ret, &body_ty, pos)?;
        }
        self.end_body()?;
        self.fns[id as usize].param_pats = pats;
        self.generic_env.clear();
        self.assoc_env.clear();
        Ok(())
    }

    fn block_diverges(&self, _b: &Block, t: &Ty) -> bool {
        matches!(self.resolve(t), Ty::Never)
    }

    fn new_local(&mut self, name: &str, ty: Ty, mutable: bool) -> LocalId {
        let id = self.t.locals.len() as u32;
        self.t.locals.push(LocalInfo { name: name.to_string(), ty, mutable, depth: self.closures.len(), owned: false });
        self.scopes.last_mut().unwrap().push((name.to_string(), id));
        id
    }

    fn lookup_local(&self, name: &str) -> Option<LocalId> {
        for s in self.scopes.iter().rev() {
            for (n, id) in s.iter().rev() {
                if n == name {
                    return Some(*id);
                }
            }
        }
        None
    }

    fn note_capture(&mut self, lid: LocalId, mutated: bool) {
        let depth = self.t.locals[lid as usize].depth;
        for c in self.closures.iter_mut().skip(depth) {
            if c.depth > depth {
                if let Some(e) = c.captures.iter_mut().find(|x| x.0 == lid) {
                    e.1 |= mutated;
                } else {
                    c.captures.push((lid, mutated));
                }
            }
        }
    }

    fn set_ty(&mut self, id: NodeId, t: &Ty, pos: Pos) {
        self.cur_nodes.push(id);
        self.t.ty.insert(id, t.clone());
        self.node_pos.insert(id, pos);
    }

    fn check_block(&mut self, b: &Block, expected: Option<&Ty>) -> CResult<Ty> {
        self.scopes.push(vec![]);
        let mut diverges = false;
        for s in &b.stmts {
            if self.check_stmt(s)? {
                diverges = true;
            }
            self.process_pending(false)?;
        }
        let t = match &b.tail {
            Some(e) => {
                let t = self.check_expr(e, expected)?;
                if matches!(self.resolve(&t), Ty::Never) {
                    Ty::Never
                } else {
                    t
                }
            }
            None => {
                if diverges {
                    Ty::Never
                } else {
                    Ty::unit()
                }
            }
        };
        self.scopes.pop();
        Ok(t)
    }

    /// Returns true if the statement diverges.
    fn check_stmt(&mut self, s: &Stmt) -> CResult<bool> {
        if crate::budget::exceeded() {
            return Err(crate::budget::error(Pos::default()));
        }
        match s {
            Stmt::Empty => Ok(false),
            Stmt::Expr(e, semi) => {
                let unit = Ty::unit();
                let t = self.check_expr(e, if *semi { None } else { Some(&unit) })?;
                if !*semi {
                    let rt = self.resolve(&t);
                    if !matches!(rt, Ty::Never) && !rt.is_unit() && !matches!(rt, Ty::Var(_)) {
                        return Err(Diag::new("H003", format!("mismatched types: expected `()`, found `{}`", self.show(&t)), e.pos));
                    }
                    if matches!(rt, Ty::Var(_)) {
                        self.unify(&Ty::unit(), &t, e.pos)?;
                    }
                }
                Ok(matches!(self.resolve(&t), Ty::Never))
            }
            Stmt::Let { pat, ty, init, els, pos } => {
                let declared = match ty {
                    Some(t) => Some(self.ty_of(t)?),
                    None => None,
                };
                let t = match init {
                    Some(e) => {
                        let it = self.check_expr(e, declared.as_ref())?;
                        match &declared {
                            Some(d) => {
                                self.check_level(d, &it, e.pos)?;
                                self.unify(d, &it, e.pos)?;
                                d.clone()
                            }
                            None => it,
                        }
                    }
                    None => match declared {
                        Some(d) => d,
                        None => self.fresh(),
                    },
                };
                let diverges = init.is_some() && matches!(self.resolve(&t), Ty::Never);
                if let Some(eb) = els {
                    let et = self.check_block(eb, None)?;
                    if !matches!(self.resolve(&et), Ty::Never) {
                        return Err(Diag::new("H003", "`else` clause of `let...else` does not diverge", eb.pos));
                    }
                }
                let t = if matches!(self.resolve(&t), Ty::Never) { self.fresh() } else { t };
                let is_ref = matches!(self.resolve_keep_ref(&t), Ty::Ref(..));
                self.check_pat(pat, &t, els.is_none())?;
                if els.is_none() {
                    self.process_pending(false)?;
                    let pty = self.final_ty(&t);
                    if !has_var(&pty) {
                        let ex = crate::exhaust::Ex { adts: &self.adts, t: &self.t };
                        let rows = vec![vec![ex.lower(pat, &pty)]];
                        if ex.useful(rows, std::slice::from_ref(&pty)) {
                            return Err(Diag::new("H009", "refutable pattern in local binding (use `let ... else` or `if let`)", pat.pos));
                        }
                    }
                }
                if init.is_none() {
                    self.mark_uninit(pat);
                } else if !is_ref {
                    self.mark_owned(pat);
                }
                let _ = pos;
                Ok(diverges)
            }
        }
    }

    fn mark_owned(&mut self, p: &Pat) {
        if let PatKind::Ident { by_ref: ByRef::No, sub: None, .. } = &p.kind {
            if let Some(l) = self.t.binds.get(&p.id) {
                self.t.locals[*l as usize].owned = true;
            }
        }
    }

    fn mark_uninit(&mut self, p: &Pat) {
        if let Some(l) = self.t.binds.get(&p.id) {
            self.uninit_locals.insert(*l);
        }
    }

    // ------------------------------------------------------------ patterns

    /// Patterns with Rust's default binding modes: matching a `&T` / `&mut T` value
    /// against a non-reference pattern binds the parts by reference.
    fn check_pat(&mut self, p: &Pat, expected: &Ty, irrefutable: bool) -> CResult<()> {
        let saved = self.pat_ref;
        match &p.kind {
            PatKind::Tuple(_) | PatKind::Slice(_) | PatKind::TupleStruct(..) | PatKind::Struct(..) => {
                if let Ty::Ref(m, _) = self.resolve_keep_ref(expected) {
                    self.pat_ref = Some(!matches!(saved, Some(false)) && m);
                }
            }
            PatKind::Ref(..) => self.pat_ref = None,
            _ => {}
        }
        let r = self.check_pat_inner(p, expected, irrefutable);
        self.pat_ref = saved;
        r
    }

    fn check_pat_inner(&mut self, p: &Pat, expected: &Ty, irrefutable: bool) -> CResult<()> {
        self.set_ty(p.id, expected, p.pos);
        let rt = self.resolve(expected);
        match &p.kind {
            PatKind::Wild | PatKind::Rest => Ok(()),
            PatKind::Ident { name, mutable, by_ref, sub } => {
                if sub.is_none() && *by_ref == ByRef::No && !*mutable {
                    if let Some(r) = self.resolve_pat_path(&[name.as_str()], p.pos)? {
                        if irrefutable {
                            if let Res::Variant(_) = &r {
                                // refutable pattern in irrefutable position; rustc also rejects unless single variant
                            }
                        }
                        let vt = self.variant_value_ty(&r, p.pos)?;
                        self.unify(expected, &vt, p.pos)?;
                        self.t.res.insert(p.id, r);
                        return Ok(());
                    }
                }
                let ty = match by_ref {
                    ByRef::RefMut => Ty::Ref(true, Box::new(expected.clone())),
                    ByRef::Ref => Ty::Ref(false, Box::new(expected.clone())),
                    ByRef::No => match (self.pat_ref, self.resolve_keep_ref(expected)) {
                        (Some(m), t) if !matches!(t, Ty::Ref(..)) => Ty::Ref(m, Box::new(expected.clone())),
                        _ => expected.clone(),
                    },
                };
                let lid = self.new_local(name, ty, *mutable);
                self.t.binds.insert(p.id, lid);
                if let Some(s) = sub {
                    self.check_pat(s, expected, irrefutable)?;
                }
                Ok(())
            }
            PatKind::Lit(e) => {
                let t = self.check_expr(e, Some(expected))?;
                self.unify(expected, &t, p.pos)
            }
            PatKind::Range(lo, hi, _) => {
                if let Some(lo) = lo {
                    let t = self.check_expr(lo, Some(expected))?;
                    self.unify(expected, &t, p.pos)?;
                }
                if let Some(hi) = hi {
                    let t = self.check_expr(hi, Some(expected))?;
                    self.unify(expected, &t, p.pos)?;
                }
                Ok(())
            }
            PatKind::Tuple(ps) => {
                let has_rest = ps.iter().any(|x| matches!(x.kind, PatKind::Rest));
                let elems = match &rt {
                    Ty::Tuple(ts) => ts.clone(),
                    Ty::Var(_) if !has_rest => {
                        let ts: Vec<Ty> = ps.iter().map(|_| self.fresh()).collect();
                        self.unify(expected, &Ty::Tuple(ts.clone()), p.pos)?;
                        ts
                    }
                    _ => {
                        return Err(Diag::new("H003", format!("mismatched types: expected `{}`, found tuple", self.show(expected)), p.pos))
                    }
                };
                self.check_seq_pats(ps, &elems, p.pos, irrefutable)
            }
            PatKind::Slice(ps) => {
                let elem = match &rt {
                    Ty::Array(e, _) => (**e).clone(),
                    Ty::App(Con::Slice, a) | Ty::App(Con::Vec, a) => a[0].clone(),
                    Ty::Var(_) => {
                        let e = self.fresh();
                        self.unify(expected, &Ty::App(Con::Slice, vec![e.clone()]), p.pos)?;
                        e
                    }
                    _ => return Err(Diag::new("H003", format!("expected an array or slice, found `{}`", self.show(expected)), p.pos)),
                };
                for sp in ps {
                    match &sp.kind {
                        PatKind::Rest => {}
                        PatKind::Ident { sub: Some(s), .. } if matches!(s.kind, PatKind::Rest) => {
                            let st = Ty::App(Con::Slice, vec![elem.clone()]);
                            self.check_pat(sp, &st, irrefutable)?;
                        }
                        _ => self.check_pat(sp, &elem, irrefutable)?,
                    }
                }
                Ok(())
            }
            PatKind::Ref(inner, _) => {
                let inner_t = match self.resolve_keep_ref(expected) {
                    Ty::Ref(_, x) => *x,
                    other => other,
                };
                self.check_pat(inner, &inner_t, irrefutable)
            }
            PatKind::Or(ps) => {
                // all alternatives must bind the same names; bind in the first, re-resolve in others
                let before: Vec<(String, LocalId)> = self.scopes.last().unwrap().clone();
                self.check_pat(&ps[0], expected, irrefutable)?;
                let after_first: Vec<(String, LocalId)> = self.scopes.last().unwrap()[before.len()..].to_vec();
                for alt in &ps[1..] {
                    let mark = self.scopes.last().unwrap().len();
                    self.check_pat(alt, expected, irrefutable)?;
                    let added: Vec<(String, LocalId)> = self.scopes.last_mut().unwrap().drain(mark..).collect();
                    if added.len() != after_first.len() {
                        return Err(Diag::new("H009", "variable is not bound in all patterns", alt.pos));
                    }
                    // map alternative bindings onto the first alternative's locals
                    for (n, lid) in added {
                        match after_first.iter().find(|(m, _)| *m == n) {
                            Some((_, first_lid)) => {
                                let t1 = self.t.locals[*first_lid as usize].ty.clone();
                                let t2 = self.t.locals[lid as usize].ty.clone();
                                self.unify(&t1, &t2, alt.pos)?;
                                for v in self.t.binds.values_mut() {
                                    if *v == lid {
                                        *v = *first_lid;
                                    }
                                }
                            }
                            None => return Err(Diag::new("H009", format!("variable `{}` is not bound in all patterns", n), alt.pos)),
                        }
                    }
                }
                Ok(())
            }
            PatKind::Path(path) => {
                let names = path.names();
                let r = match self.resolve_pat_path(&names, p.pos)? {
                    Some(r) => r,
                    None => {
                        return Err(Diag::new(
                            "H002",
                            format!("cannot find unit variant, struct or constant `{}`", names.join("::")),
                            p.pos,
                        ))
                    }
                };
                let vt = self.variant_value_ty(&r, p.pos)?;
                self.unify(expected, &vt, p.pos)?;
                self.t.res.insert(p.id, r);
                Ok(())
            }
            PatKind::TupleStruct(path, ps) => {
                let names = path.names();
                let r = match self.resolve_pat_path(&names, p.pos)? {
                    Some(r) => r,
                    None => return Err(Diag::new("H002", format!("cannot find tuple struct or variant `{}`", names.join("::")), p.pos)),
                };
                let (owner, fields) = self.variant_fields(&r, p.pos)?;
                self.unify(expected, &owner, p.pos)?;
                self.t.res.insert(p.id, r);
                self.check_seq_pats(ps, &fields, p.pos, irrefutable)
            }
            PatKind::Struct(path, fps, rest) => {
                let names = path.names();
                let r = match self.resolve_pat_path(&names, p.pos)? {
                    Some(r) => r,
                    None => return Err(Diag::new("H002", format!("cannot find struct or variant `{}`", names.join("::")), p.pos)),
                };
                let field_names = self.variant_field_names(&r);
                let (owner, fields) = self.variant_fields(&r, p.pos)?;
                self.unify(expected, &owner, p.pos)?;
                self.t.res.insert(p.id, r);
                for (fname, fp) in fps {
                    match field_names.iter().position(|n| n == fname) {
                        Some(i) => self.check_pat(fp, &fields[i], irrefutable)?,
                        None => return Err(Diag::new("H002", format!("no field `{}`", fname), fp.pos)),
                    }
                }
                if !rest && fps.len() < field_names.len() {
                    return Err(Diag::new("H009", "pattern does not mention all fields (use `..`)", p.pos));
                }
                Ok(())
            }
        }
    }

    fn check_seq_pats(&mut self, ps: &[Pat], elems: &[Ty], pos: Pos, irrefutable: bool) -> CResult<()> {
        let rest = ps.iter().position(|x| matches!(x.kind, PatKind::Rest));
        match rest {
            None => {
                if ps.len() != elems.len() {
                    return Err(Diag::new(
                        "H004",
                        format!("this pattern has {} fields, but the corresponding type has {} fields", ps.len(), elems.len()),
                        pos,
                    ));
                }
                for (sp, t) in ps.iter().zip(elems.iter()) {
                    self.check_pat(sp, t, irrefutable)?;
                }
            }
            Some(r) => {
                let after = ps.len() - r - 1;
                if r + after > elems.len() {
                    return Err(Diag::new("H004", "pattern has too many fields", pos));
                }
                for i in 0..r {
                    self.check_pat(&ps[i], &elems[i], irrefutable)?;
                }
                for j in 0..after {
                    self.check_pat(&ps[r + 1 + j], &elems[elems.len() - after + j], irrefutable)?;
                }
            }
        }
        Ok(())
    }

    /// Resolve a path used in a pattern: variants, unit structs, consts.
    fn resolve_pat_path(&mut self, names: &[&str], pos: Pos) -> CResult<Option<Res>> {
        if names.len() == 1 {
            let n = names[0];
            match n {
                "None" => return Ok(Some(Res::Variant(VariantRef::Builtin(Con::Option, 0)))),
                "Some" => return Ok(Some(Res::Variant(VariantRef::Builtin(Con::Option, 1)))),
                "Ok" => return Ok(Some(Res::Variant(VariantRef::Builtin(Con::Result, 0)))),
                "Err" => return Ok(Some(Res::Variant(VariantRef::Builtin(Con::Result, 1)))),
                _ => {}
            }
            if let Some(Import::Variant(a, i)) = self.imports.get(n) {
                return Ok(Some(Res::Variant(VariantRef::Adt(*a, *i))));
            }
            if let Some(Import::Std(s)) = self.imports.get(n) {
                let _ = s;
            }
            if let Some(&a) = self.adt_by_name.get(n) {
                if !self.adts[a as usize].is_enum {
                    return Ok(Some(Res::StructCtor(a)));
                }
            }
            if n == "Self" {
                if let Some(Ty::Adt(a) | Ty::Inst(a, _)) = self.self_ty.clone() {
                    if !self.adts[a as usize].is_enum {
                        return Ok(Some(Res::StructCtor(a)));
                    }
                }
            }
            if let Some(&c) = self.const_by_name.get(n) {
                return Ok(Some(Res::Const(c)));
            }
            return Ok(None);
        }
        if names.len() == 2 {
            let owner = names[0];
            let adt = if owner == "Self" {
                match &self.self_ty {
                    Some(Ty::Adt(a) | Ty::Inst(a, _)) => Some(*a),
                    _ => None,
                }
            } else {
                self.adt_by_name.get(owner).cloned().or_else(|| match self.imports.get(owner) {
                    Some(Import::Adt(a)) => Some(*a),
                    _ => None,
                })
            };
            if let Some(a) = adt {
                if let Some(i) = self.adts[a as usize].variants.iter().position(|v| v.name == names[1]) {
                    if self.adts[a as usize].is_enum {
                        return Ok(Some(Res::Variant(VariantRef::Adt(a, i as u32))));
                    }
                }
                if let Some(&c) = self.adts[a as usize].consts.get(names[1]) {
                    return Ok(Some(Res::Const(c)));
                }
                return Err(Diag::new("H002", format!("no variant or associated item named `{}` found for `{}`", names[1], owner), pos));
            }
        }
        let canon = self.canon_path(&names[..names.len() - 1]);
        let last = names[names.len() - 1];
        match (canon.as_deref(), last) {
            (Some("AtomicOrdering"), v @ ("Relaxed" | "Release" | "Acquire" | "AcqRel" | "SeqCst")) => {
                let k = ["Relaxed", "Release", "Acquire", "AcqRel", "SeqCst"].iter().position(|x| *x == v).unwrap() as u32;
                return Ok(Some(Res::Variant(VariantRef::Builtin(Con::AtomicOrdering, k))));
            }
            (Some("Ordering"), "Less") => return Ok(Some(Res::Variant(VariantRef::Builtin(Con::Ordering, 0)))),
            (Some("Ordering"), "Equal") => return Ok(Some(Res::Variant(VariantRef::Builtin(Con::Ordering, 1)))),
            (Some("Ordering"), "Greater") => return Ok(Some(Res::Variant(VariantRef::Builtin(Con::Ordering, 2)))),
            (Some("Option"), "Some") => return Ok(Some(Res::Variant(VariantRef::Builtin(Con::Option, 1)))),
            (Some("Option"), "None") => return Ok(Some(Res::Variant(VariantRef::Builtin(Con::Option, 0)))),
            (Some("Result"), "Ok") => return Ok(Some(Res::Variant(VariantRef::Builtin(Con::Result, 0)))),
            (Some("Result"), "Err") => return Ok(Some(Res::Variant(VariantRef::Builtin(Con::Result, 1)))),
            _ => {}
        }
        if let Some(c) = self.num_const(names) {
            return Ok(Some(Res::NumConst(c)));
        }
        Ok(None)
    }

    fn num_const(&self, names: &[&str]) -> Option<ConstVal> {
        let canon = if names.len() >= 2 {
            let c = self.canon_path(&names[..names.len() - 1]).unwrap_or_else(|| names[..names.len() - 1].join("::"));
            format!("{}::{}", c, names[names.len() - 1])
        } else {
            match self.imports.get(names[0]) {
                Some(Import::Std(s)) => s.clone(),
                _ => return None,
            }
        };
        let (ty, name) = canon.rsplit_once("::")?;
        let ty = ty.trim_start_matches("std::").trim_start_matches("core::");
        let ty = ty.trim_end_matches("::consts");
        if let Some(it) = IntTy::from_name(ty) {
            return match name {
                "MAX" => Some(ConstVal::Int(it.max(), it)),
                "MIN" => Some(ConstVal::Int(it.min(), it)),
                "BITS" => Some(ConstVal::Int(it.bits() as i128, IntTy::U32)),
                _ => None,
            };
        }
        let ft = match ty {
            "f64" => FloatTy::F64,
            "f32" => FloatTy::F32,
            "char" => {
                return match name {
                    "MAX" => Some(ConstVal::Char(char::MAX)),
                    "REPLACEMENT_CHARACTER" => Some(ConstVal::Char('\u{FFFD}')),
                    _ => None,
                }
            }
            _ => return None,
        };
        let v = match name {
            "MAX" => {
                if ft == FloatTy::F32 {
                    f32::MAX as f64
                } else {
                    f64::MAX
                }
            }
            "MIN" => {
                if ft == FloatTy::F32 {
                    f32::MIN as f64
                } else {
                    f64::MIN
                }
            }
            "MIN_POSITIVE" => {
                if ft == FloatTy::F32 {
                    f32::MIN_POSITIVE as f64
                } else {
                    f64::MIN_POSITIVE
                }
            }
            "EPSILON" => {
                if ft == FloatTy::F32 {
                    f32::EPSILON as f64
                } else {
                    f64::EPSILON
                }
            }
            "INFINITY" => f64::INFINITY,
            "NEG_INFINITY" => f64::NEG_INFINITY,
            "NAN" => f64::NAN,
            "PI" => std::f64::consts::PI,
            "E" => std::f64::consts::E,
            "TAU" => std::f64::consts::TAU,
            "SQRT_2" => std::f64::consts::SQRT_2,
            "LN_2" => std::f64::consts::LN_2,
            "LN_10" => std::f64::consts::LN_10,
            "FRAC_PI_2" => std::f64::consts::FRAC_PI_2,
            "FRAC_PI_4" => std::f64::consts::FRAC_PI_4,
            _ => return None,
        };
        let v = if ft == FloatTy::F32 { v as f32 as f64 } else { v };
        Some(ConstVal::Float(v, ft))
    }

    /// A fresh instance of a user type: `Adt(a)`, or `Inst(a, vars)` for generic ones.
    fn adt_fresh(&mut self, a: AdtId) -> (Ty, Vec<Ty>) {
        let n = self.adts[a as usize].generics.len();
        if n == 0 {
            return (Ty::Adt(a), vec![]);
        }
        let vs: Vec<Ty> = (0..n).map(|_| self.fresh()).collect();
        (Ty::Inst(a, vs.clone()), vs)
    }

    /// (user type, generic arguments) of a resolved type.
    fn adt_parts(&self, t: &Ty) -> Option<(AdtId, Vec<Ty>)> {
        match self.resolve(t) {
            Ty::Adt(a) => Some((a, vec![])),
            Ty::Inst(a, args) => Some((a, args)),
            _ => None,
        }
    }

    fn field_tys(&self, a: AdtId, i: u32, args: &[Ty]) -> Vec<Ty> {
        variant_field_tys(&self.adts, a, i, args)
    }

    fn variant_value_ty(&mut self, r: &Res, pos: Pos) -> CResult<Ty> {
        Ok(match r {
            Res::Variant(VariantRef::Adt(a, i)) => {
                let v = &self.adts[*a as usize].variants[*i as usize];
                if v.kind != FieldsKind::Unit {
                    return Err(Diag::new("H009", format!("expected unit variant, found variant `{}` with fields", v.name), pos));
                }
                self.adt_fresh(*a).0
            }
            Res::Variant(VariantRef::Builtin(Con::Option, 0)) => {
                let t = self.fresh();
                Ty::option(t)
            }
            Res::Variant(VariantRef::Builtin(Con::Ordering, _)) => Ty::ordering(),
            Res::Variant(VariantRef::Builtin(Con::AtomicOrdering, _)) => Ty::App(Con::AtomicOrdering, vec![]),
            Res::Variant(VariantRef::Builtin(_, _)) => return Err(Diag::new("H009", "expected unit variant, found tuple variant", pos)),
            Res::StructCtor(a) => {
                if self.adts[*a as usize].variants[0].kind != FieldsKind::Unit {
                    return Err(Diag::new("H009", "expected unit struct", pos));
                }
                self.adt_fresh(*a).0
            }
            Res::Const(c) => self.consts[*c as usize].ty.clone(),
            Res::NumConst(ConstVal::Int(_, t)) => Ty::Int(*t),
            Res::NumConst(ConstVal::Float(_, t)) => Ty::Float(*t),
            Res::NumConst(ConstVal::Char(_)) => Ty::Char,
            _ => return Err(Diag::new("H009", "invalid pattern", pos)),
        })
    }

    /// (type of the whole value, field types) of a variant/struct with fields.
    fn variant_fields(&mut self, r: &Res, pos: Pos) -> CResult<(Ty, Vec<Ty>)> {
        Ok(match r {
            Res::Variant(VariantRef::Adt(a, i)) => {
                let (t, args) = self.adt_fresh(*a);
                (t, self.field_tys(*a, *i, &args))
            }
            Res::StructCtor(a) => {
                let (t, args) = self.adt_fresh(*a);
                (t, self.field_tys(*a, 0, &args))
            }
            Res::Variant(VariantRef::Builtin(Con::Option, 1)) => {
                let t = self.fresh();
                (Ty::option(t.clone()), vec![t])
            }
            Res::Variant(VariantRef::Builtin(Con::Result, i)) => {
                let t = self.fresh();
                let e = self.fresh();
                let f = if *i == 0 { t.clone() } else { e.clone() };
                (Ty::result(t, e), vec![f])
            }
            _ => return Err(Diag::new("H009", "expected tuple struct or tuple variant", pos)),
        })
    }

    fn variant_field_names(&self, r: &Res) -> Vec<String> {
        match r {
            Res::Variant(VariantRef::Adt(a, i)) => {
                self.adts[*a as usize].variants[*i as usize].fields.iter().map(|f| f.0.clone()).collect()
            }
            Res::StructCtor(a) => self.adts[*a as usize].variants[0].fields.iter().map(|f| f.0.clone()).collect(),
            _ => vec![],
        }
    }

    // ------------------------------------------------------------ expressions

    pub fn check_expr(&mut self, e: &Expr, expected: Option<&Ty>) -> CResult<Ty> {
        let t = self.check_expr_inner(e, expected)?;
        let t = match expected {
            Some(ex) => self.coerce_to(e, t, ex)?,
            None => t,
        };
        self.set_ty(e.id, &t, e.pos);
        if contains_ref(&self.zonk(&t)) {
            self.t.borrowed.insert(e.id);
        }
        Ok(t)
    }

    /// Implicit conversions at coercion sites: a concrete type to `dyn Trait`, a
    /// user iterator to a built-in iterator. The node keeps the source type.
    fn coerce_to(&mut self, e: &Expr, t: Ty, expected: &Ty) -> CResult<Ty> {
        let ex = self.resolve(expected);
        let tr = self.resolve(&t);
        match (&ex, &tr) {
            (Ty::Dyn(d), _) if !matches!(tr, Ty::Dyn(_) | Ty::Var(_) | Ty::Never) => {
                let mut_ref = matches!(self.resolve_keep_ref(&t), Ty::Ref(true, _));
                self.pending.push(Pending::Bound(tr.clone(), TraitRef::User(*d), e.pos));
                self.t.coerce.insert(e.id, Coerce::Dyn { src: tr.clone(), trait_: *d, mut_ref });
                Ok(match self.resolve_keep_ref(&t) {
                    Ty::Ref(m, _) => Ty::Ref(m, Box::new(Ty::Dyn(*d))),
                    _ => Ty::Dyn(*d),
                })
            }
            (Ty::App(Con::Iter, a), Ty::Adt(_) | Ty::Inst(..)) => {
                if let Some(item) = self.user_iter_item(&tr, e.pos)? {
                    self.unify(&a[0], &item, e.pos)?;
                    self.t.coerce.insert(e.id, Coerce::Iter { src: tr.clone() });
                    return Ok(Ty::iter(item));
                }
                Ok(t)
            }
            _ => Ok(t),
        }
    }

    fn check_expr_inner(&mut self, e: &Expr, expected: Option<&Ty>) -> CResult<Ty> {
        match &e.kind {
            ExprKind::Lit(l) => Ok(match l {
                Lit::Int(v, s) => {
                    let t = match s.as_deref() {
                        None => match expected.map(|x| self.resolve(x)) {
                            Some(Ty::Int(i)) => Ty::Int(i),
                            Some(Ty::Float(_)) => {
                                return Err(Diag::new("H003", "mismatched types: expected float, found integer (write `1.0`)", e.pos))
                            }
                            _ => self.fresh_int(),
                        },
                        Some("f64") => Ty::Float(FloatTy::F64),
                        Some("f32") => Ty::Float(FloatTy::F32),
                        Some(x) => match IntTy::from_name(x) {
                            Some(i) => Ty::Int(i),
                            None => return Err(Diag::new("H010", format!("invalid suffix `{}` for number literal", x), e.pos)),
                        },
                    };
                    self.pending.push(Pending::IntLit(t.clone(), *v, false, e.pos));
                    t
                }
                Lit::Float(_, s) => match s.as_deref() {
                    Some("f32") => Ty::Float(FloatTy::F32),
                    Some("f64") => Ty::Float(FloatTy::F64),
                    _ => match expected.map(|x| self.resolve(x)) {
                        Some(Ty::Float(f)) => Ty::Float(f),
                        _ => self.fresh_float(),
                    },
                },
                Lit::Str(_) => Ty::Ref(false, Box::new(Ty::Str)),
                Lit::Char(_) => Ty::Char,
                Lit::Byte(_) => Ty::Int(IntTy::U8),
                Lit::Bool(_) => Ty::Bool,
            }),
            ExprKind::Path(p) => self.check_path_expr(e, p, expected),
            ExprKind::Unary(op, x) => match op {
                UnOp::Neg => {
                    if let ExprKind::Lit(Lit::Int(v, _)) = &x.kind {
                        let t = self.check_expr(x, expected)?;
                        // replace pending literal check with negative one
                        if let Some(Pending::IntLit(_, _, neg, _)) =
                            self.pending.iter_mut().rev().find(|p| matches!(p, Pending::IntLit(_, vv, _, _) if vv == v))
                        {
                            *neg = true;
                        }
                        return Ok(t);
                    }
                    let t = self.check_expr(x, expected)?;
                    let rt = self.resolve(&t);
                    if matches!(rt, Ty::Adt(_) | Ty::Inst(..)) {
                        if let Some(r) = self.op_impl(e, "Neg", &t, None)? {
                            return Ok(r);
                        }
                    }
                    match rt {
                        Ty::Int(i) if !i.signed() => {
                            Err(Diag::new("H006", format!("cannot apply unary operator `-` to type `{}`", i.name()), e.pos))
                        }
                        Ty::Int(_) | Ty::Float(_) | Ty::Var(_) => Ok(strip_top(&t)),
                        _ => Err(Diag::new("H006", format!("cannot apply unary operator `-` to type `{}`", self.show(&t)), e.pos)),
                    }
                }
                UnOp::Not => {
                    let t = self.check_expr(x, expected)?;
                    if matches!(self.resolve(&t), Ty::Adt(_) | Ty::Inst(..)) {
                        if let Some(r) = self.op_impl(e, "Not", &t, None)? {
                            return Ok(r);
                        }
                    }
                    match self.resolve(&t) {
                        Ty::Bool | Ty::Int(_) | Ty::Var(_) => Ok(strip_top(&t)),
                        _ => Err(Diag::new("H006", format!("cannot apply unary operator `!` to type `{}`", self.show(&t)), e.pos)),
                    }
                }
                UnOp::Deref => {
                    let t = self.check_expr(x, None)?;
                    match self.resolve_keep_ref(&t) {
                        Ty::Ref(_, inner) => Ok(*inner),
                        Ty::App(Con::Rc, a) => Ok(a[0].clone()),
                        other => Ok(other),
                    }
                }
            },
            ExprKind::Ref(m, x) => {
                let inner_exp = expected.map(|t| self.resolve(t)).filter(|t| !matches!(t, Ty::Dyn(_)));
                let t = self.check_expr(x, inner_exp.as_ref())?;
                if *m {
                    self.check_place_mut(x)?;
                }
                Ok(Ty::Ref(*m, Box::new(t)))
            }
            ExprKind::Binary(op, l, r) => self.check_binary(e, *op, l, r, expected),
            ExprKind::Assign(l, r) => {
                let lt = self.check_expr(l, None)?;
                let rt = self.check_expr(r, Some(&lt))?;
                self.unify(&lt, &rt, r.pos)?;
                self.check_place_mut_assign(l)?;
                Ok(Ty::unit())
            }
            ExprKind::AssignOp(op, l, r) => {
                let lt = self.check_expr(l, None)?;
                let lr = self.resolve(&lt);
                if matches!(lr, Ty::Adt(_) | Ty::Inst(..)) {
                    let rt = self.check_expr(r, None)?;
                    let tr = bin_trait(*op, true).unwrap_or("AddAssign");
                    if self.op_impl(e, tr, &lt, Some(&rt))?.is_none() {
                        return Err(Diag::new(
                            "H006",
                            format!("binary assignment operation cannot be applied to type `{}` (no `impl {}`)", self.show(&lt), tr),
                            e.pos,
                        ));
                    }
                    self.check_place_mut_assign(l)?;
                    return Ok(Ty::unit());
                }
                if *op == BinOp::Add && matches!(lr, Ty::App(Con::String, _)) {
                    let rt = self.check_expr(r, None)?;
                    self.unify(&Ty::Str, &rt, r.pos)?;
                } else if matches!(op, BinOp::Shl | BinOp::Shr) {
                    let rt = self.check_expr(r, None)?;
                    if !matches!(self.resolve(&rt), Ty::Int(_) | Ty::Var(_)) {
                        return Err(Diag::new("H003", "shift amount must be an integer", r.pos));
                    }
                } else {
                    let rt = self.check_expr(r, Some(&lt))?;
                    self.unify(&lt, &rt, r.pos)?;
                    let k = self.resolve(&lt);
                    let ok = match op {
                        BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor => matches!(k, Ty::Int(_) | Ty::Bool | Ty::Var(_)),
                        _ => matches!(k, Ty::Int(_) | Ty::Float(_) | Ty::Var(_)),
                    };
                    if !ok {
                        return Err(Diag::new(
                            "H006",
                            format!("binary assignment operation cannot be applied to type `{}`", self.show(&lt)),
                            e.pos,
                        ));
                    }
                }
                self.check_place_mut_assign(l)?;
                Ok(Ty::unit())
            }
            ExprKind::Call(callee, args) => self.check_call(e, callee, args, expected),
            ExprKind::MethodCall { recv, name, name_pos, generics, args } => {
                // the hooks between batteries (`__hrust_*`) are not part of std
                if name.starts_with("__hrust_") && !self.battery_files.contains(&name_pos.file) {
                    return Err(Diag::new("H002", format!("no method named `{}` found", name), *name_pos));
                }
                self.check_method_call(e, recv, name, *name_pos, generics, args, expected)
            }
            ExprKind::Field(x, name) => {
                let t = self.check_expr(x, None)?;
                let rt = self.strip_rc(&t);
                match rt {
                    Ty::Adt(a) | Ty::Inst(a, _) => {
                        let args = match &rt {
                            Ty::Inst(_, xs) => xs.clone(),
                            _ => vec![],
                        };
                        let adt = &self.adts[a as usize];
                        if adt.is_enum {
                            return Err(Diag::new("H002", format!("no field `{}` on enum `{}`", name, adt.name), e.pos));
                        }
                        match adt.variants[0].fields.iter().position(|f| f.0 == *name) {
                            Some(i) => Ok(self.field_tys(a, 0, &args)[i].clone()),
                            None => Err(Diag::new("H002", format!("no field `{}` on type `{}`", name, adt.name), e.pos)),
                        }
                    }
                    Ty::App(Con::Range, a) | Ty::App(Con::RangeInclusive, a) if name == "start" || name == "end" => Ok(a[0].clone()),
                    Ty::Var(_) => Err(Diag::new(
                        "H005",
                        format!("type annotations needed: cannot access field `{}` of a value of unknown type", name),
                        e.pos,
                    )),
                    _ => Err(Diag::new("H002", format!("no field `{}` on type `{}`", name, self.show(&t)), e.pos)),
                }
            }
            ExprKind::TupleField(x, i) => {
                let t = self.check_expr(x, None)?;
                match self.strip_rc(&t) {
                    Ty::Tuple(ts) => match ts.get(*i) {
                        Some(t) => Ok(t.clone()),
                        None => Err(Diag::new("H002", format!("no field `{}` on type `{}`", i, self.show(&t)), e.pos)),
                    },
                    rt @ (Ty::Adt(_) | Ty::Inst(..)) => {
                        let (a, args) = self.adt_parts(&rt).unwrap();
                        let adt = &self.adts[a as usize];
                        if !adt.is_enum && adt.variants[0].kind == FieldsKind::Tuple && *i < adt.variants[0].fields.len() {
                            return Ok(self.field_tys(a, 0, &args)[*i].clone());
                        }
                        Err(Diag::new("H002", format!("no field `{}` on type `{}`", i, adt.name), e.pos))
                    }
                    Ty::Var(_) => Err(Diag::new("H005", "type annotations needed", e.pos)),
                    _ => Err(Diag::new("H002", format!("no field `{}` on type `{}`", i, self.show(&t)), e.pos)),
                }
            }
            ExprKind::Index(base, idx, _) => {
                let bt = self.check_expr(base, None)?;
                let rb = self.strip_rc(&bt);
                let is_range = matches!(idx.kind, ExprKind::Range(..));
                if matches!(rb, Ty::Adt(_) | Ty::Inst(..)) {
                    let it = self.check_expr(idx, None)?;
                    if let Some(r) = self.op_impl(e, "Index", &bt, Some(&it))? {
                        return Ok(match self.resolve_keep_ref(&r) {
                            Ty::Ref(_, x) => *x,
                            other => other,
                        });
                    }
                    return Err(Diag::new(
                        "H006",
                        format!("cannot index into a value of type `{}` (no `impl Index`)", self.show(&bt)),
                        e.pos,
                    ));
                }
                match rb {
                    Ty::App(Con::Vec, a) | Ty::App(Con::Slice, a) | Ty::App(Con::Deque, a) => {
                        self.check_index_arg(idx, is_range)?;
                        Ok(if is_range { Ty::App(Con::Slice, a) } else { a[0].clone() })
                    }
                    Ty::Array(el, _) => {
                        self.check_index_arg(idx, is_range)?;
                        Ok(if is_range { Ty::App(Con::Slice, vec![*el]) } else { *el })
                    }
                    Ty::Str | Ty::App(Con::String, _) => {
                        if !is_range {
                            return Err(Diag::new(
                                "H006",
                                "the type `str` cannot be indexed by an integer (use `.chars()` or a range)",
                                e.pos,
                            ));
                        }
                        self.check_index_arg(idx, true)?;
                        Ok(Ty::Str)
                    }
                    Ty::App(Con::HashMap, a) | Ty::App(Con::BTreeMap, a) => {
                        let kt = self.check_expr(idx, Some(&a[0]))?;
                        self.unify(&a[0], &kt, idx.pos)?;
                        Ok(a[1].clone())
                    }
                    Ty::Var(_) => Err(Diag::new("H005", "type annotations needed: cannot index a value of unknown type", e.pos)),
                    _ => Err(Diag::new("H006", format!("cannot index into a value of type `{}`", self.show(&bt)), e.pos)),
                }
            }
            ExprKind::Struct { path, fields, base } => self.check_struct_lit(e, path, fields, base.as_deref()),
            ExprKind::Tuple(es) => {
                let exp_elems: Option<Vec<Ty>> = match expected.map(|t| self.resolve(t)) {
                    Some(Ty::Tuple(ts)) if ts.len() == es.len() => Some(ts),
                    _ => None,
                };
                let mut ts = Vec::new();
                for (i, x) in es.iter().enumerate() {
                    let ex = exp_elems.as_ref().map(|v| v[i].clone());
                    let t = self.check_expr(x, ex.as_ref())?;
                    if let Some(ex) = &ex {
                        self.unify(ex, &t, x.pos)?;
                    }
                    ts.push(t);
                }
                Ok(Ty::Tuple(ts))
            }
            ExprKind::Array(es) => {
                let el = match expected.map(|t| self.resolve(t)) {
                    Some(Ty::Array(t, _)) => *t,
                    Some(Ty::App(Con::Slice, a)) | Some(Ty::App(Con::Vec, a)) => a[0].clone(),
                    _ => self.fresh(),
                };
                for x in es {
                    let t = self.check_expr(x, Some(&el))?;
                    self.unify(&el, &t, x.pos)?;
                }
                Ok(Ty::Array(Box::new(el), es.len()))
            }
            ExprKind::ArrayRepeat(x, n) => {
                let el = match expected.map(|t| self.resolve(t)) {
                    Some(Ty::Array(t, _)) => *t,
                    _ => self.fresh(),
                };
                let t = self.check_expr(x, Some(&el))?;
                self.unify(&el, &t, x.pos)?;
                let nt = self.check_expr(n, Some(&Ty::usize()))?;
                self.unify(&Ty::usize(), &nt, n.pos)?;
                let len = self.const_eval_int(n)?;
                Ok(Ty::Array(Box::new(el), len as usize))
            }
            ExprKind::Block(b) => self.check_block(b, expected),
            ExprKind::If(c, then, els) => {
                self.scopes.push(vec![]);
                let ct = self.check_expr(c, Some(&Ty::Bool))?;
                self.unify(&Ty::Bool, &ct, c.pos)?;
                match els {
                    None => {
                        let tt = self.check_block(then, Some(&Ty::unit()))?;
                        self.scopes.pop();
                        if !matches!(self.resolve(&tt), Ty::Never) {
                            let p = then.tail.as_ref().map(|t| t.pos).unwrap_or(then.pos);
                            self.unify(&Ty::unit(), &tt, p)?;
                        }
                        Ok(Ty::unit())
                    }
                    Some(eb) => {
                        let res = match expected {
                            Some(t) => t.clone(),
                            None => self.fresh(),
                        };
                        let tt = self.check_block(then, Some(&res))?;
                        self.scopes.pop();
                        let p = then.tail.as_ref().map(|t| t.pos).unwrap_or(then.pos);
                        self.unify(&res, &tt, p)?;
                        let et = self.check_expr(eb, Some(&res))?;
                        let ep = match &eb.kind {
                            ExprKind::Block(b) => b.tail.as_ref().map(|t| t.pos).unwrap_or(b.pos),
                            _ => eb.pos,
                        };
                        self.unify(&res, &et, ep)?;
                        if matches!(self.resolve(&tt), Ty::Never) && matches!(self.resolve(&et), Ty::Never) {
                            return Ok(Ty::Never);
                        }
                        Ok(res)
                    }
                }
            }
            ExprKind::Let(p, x) => {
                let t = self.check_expr(x, None)?;
                self.check_pat(p, &t, false)?;
                Ok(Ty::Bool)
            }
            ExprKind::Match(scrut, arms) => {
                let st = self.check_expr(scrut, None)?;
                let res = match expected {
                    Some(t) => t.clone(),
                    None => self.fresh(),
                };
                let mut all_never = true;
                for arm in arms {
                    self.scopes.push(vec![]);
                    self.check_pat(&arm.pat, &st, false)?;
                    if let Some(g) = &arm.guard {
                        let gt = self.check_expr(g, Some(&Ty::Bool))?;
                        self.unify(&Ty::Bool, &gt, g.pos)?;
                    }
                    let bt = self.check_expr(&arm.body, Some(&res))?;
                    let bp = match &arm.body.kind {
                        ExprKind::Block(b) => b.tail.as_ref().map(|t| t.pos).unwrap_or(b.pos),
                        _ => arm.body.pos,
                    };
                    self.unify(&res, &bt, bp)?;
                    if !matches!(self.resolve(&bt), Ty::Never) {
                        all_never = false;
                    }
                    self.scopes.pop();
                }
                self.process_pending(false)?;
                let sty = self.final_ty(&st);
                if !has_var(&sty) {
                    let ex = crate::exhaust::Ex { adts: &self.adts, t: &self.t };
                    let rows: Vec<Vec<crate::exhaust::SP>> =
                        arms.iter().filter(|a| a.guard.is_none()).map(|a| vec![ex.lower(&a.pat, &sty)]).collect();
                    if ex.useful(rows, std::slice::from_ref(&sty)) {
                        return Err(Diag::new(
                            "H009",
                            format!("non-exhaustive patterns: not all values of `{}` are covered", self.show(&sty)),
                            scrut.pos,
                        ));
                    }
                }
                if arms.is_empty() || all_never {
                    return Ok(Ty::Never);
                }
                Ok(res)
            }
            ExprKind::While(c, body, label) => {
                self.scopes.push(vec![]);
                let ct = self.check_expr(c, Some(&Ty::Bool))?;
                self.unify(&Ty::Bool, &ct, c.pos)?;
                self.loops.push(LoopCx { label: label.clone(), ty: None, has_break: false, closure_depth: self.closures.len() });
                let bt = self.check_block(body, Some(&Ty::unit()))?;
                self.loops.pop();
                self.scopes.pop();
                if !matches!(self.resolve(&bt), Ty::Never) {
                    self.unify(&Ty::unit(), &bt, body.pos)?;
                }
                Ok(Ty::unit())
            }
            ExprKind::Loop(body, label) => {
                let lt = match expected {
                    Some(t) => t.clone(),
                    None => self.fresh(),
                };
                self.loops.push(LoopCx {
                    label: label.clone(),
                    ty: Some(lt.clone()),
                    has_break: false,
                    closure_depth: self.closures.len(),
                });
                let bt = self.check_block(body, Some(&Ty::unit()))?;
                let cx = self.loops.pop().unwrap();
                if !matches!(self.resolve(&bt), Ty::Never) {
                    self.unify(&Ty::unit(), &bt, body.pos)?;
                }
                if !cx.has_break {
                    return Ok(Ty::Never);
                }
                Ok(lt)
            }
            ExprKind::For(p, it, body, label) => {
                let itt = self.check_expr(it, None)?;
                let item = self.iter_item_of(it, &itt, matches!(it.kind, ExprKind::Ref(true, _)))?;
                self.scopes.push(vec![]);
                self.check_pat(p, &item, true)?;
                self.loops.push(LoopCx { label: label.clone(), ty: None, has_break: false, closure_depth: self.closures.len() });
                let bt = self.check_block(body, Some(&Ty::unit()))?;
                self.loops.pop();
                self.scopes.pop();
                if !matches!(self.resolve(&bt), Ty::Never) {
                    self.unify(&Ty::unit(), &bt, body.pos)?;
                }
                Ok(Ty::unit())
            }
            ExprKind::Break(label, val) => {
                let idx = self.find_loop(label, e.pos)?;
                let lty = self.loops[idx].ty.clone();
                self.loops[idx].has_break = true;
                match (val, lty) {
                    (Some(v), Some(lt)) => {
                        let t = self.check_expr(v, Some(&lt))?;
                        self.unify(&lt, &t, v.pos)?;
                    }
                    (Some(v), None) => return Err(Diag::new("H008", "`break` with value from a `while`/`for` loop", v.pos)),
                    (None, Some(lt)) => self.unify(&lt, &Ty::unit(), e.pos)?,
                    (None, None) => {}
                }
                Ok(Ty::Never)
            }
            ExprKind::Continue(label) => {
                self.find_loop(label, e.pos)?;
                Ok(Ty::Never)
            }
            ExprKind::Return(v) => {
                let rt = match self.closures.last() {
                    Some(c) => c.ret.clone(),
                    None => self.ret_ty.clone(),
                };
                match v {
                    Some(v) => {
                        let t = self.check_expr(v, Some(&rt))?;
                        self.unify(&rt, &t, v.pos)?;
                    }
                    None => self.unify(&rt, &Ty::unit(), e.pos)?,
                }
                Ok(Ty::Never)
            }
            ExprKind::Try(x) => {
                let rt = match self.closures.last() {
                    Some(c) => c.ret.clone(),
                    None => self.ret_ty.clone(),
                };
                let inner_exp = match (expected, self.resolve(&rt)) {
                    (Some(ex), Ty::App(Con::Option, _)) => Some(Ty::option(ex.clone())),
                    (Some(ex), Ty::App(Con::Result, _)) => {
                        let e = self.fresh();
                        Some(Ty::result(ex.clone(), e))
                    }
                    _ => None,
                };
                let t = self.check_expr(x, inner_exp.as_ref())?;
                self.process_pending(false)?;
                match self.resolve(&t) {
                    Ty::App(Con::Option, a) => {
                        let inner = self.fresh();
                        self.unify(&rt, &Ty::option(inner), e.pos).map_err(|_| {
                            Diag::new("H008", "the `?` operator can only be used on `Option`s in a function that returns `Option`", e.pos)
                        })?;
                        self.t.res.insert(e.id, Res::Try { option: true, conv: None });
                        Ok(a[0].clone())
                    }
                    Ty::App(Con::Result, a) => {
                        let rr = self.resolve(&rt);
                        let conv = match &rr {
                            Ty::App(Con::Result, b) => {
                                let e2 = self.resolve(&b[1]);
                                if self.can_unify(&a[1], &e2) {
                                    self.unify(&e2, &a[1], e.pos)?;
                                    None
                                } else if let Ty::Adt(adt) = e2 {
                                    let from = self.adts[adt as usize].from.clone();
                                    match from.iter().find(|(ft, _)| self.can_unify(ft, &a[1])) {
                                        Some((ft, fid)) => {
                                            let ft = ft.clone();
                                            self.unify(&ft, &a[1], e.pos)?;
                                            Some(*fid)
                                        }
                                        None => {
                                            return Err(Diag::new(
                                                "H006",
                                                format!(
                                                    "`?` couldn't convert the error to `{}` (no `impl From<{}>`)",
                                                    self.show(&e2),
                                                    self.show(&a[1])
                                                ),
                                                e.pos,
                                            ))
                                        }
                                    }
                                } else {
                                    return Err(Diag::new(
                                        "H006",
                                        format!("`?` couldn't convert the error `{}` to `{}`", self.show(&a[1]), self.show(&e2)),
                                        e.pos,
                                    ));
                                }
                            }
                            Ty::Var(_) => {
                                let ok = self.fresh();
                                self.unify(&rt, &Ty::result(ok, a[1].clone()), e.pos)?;
                                None
                            }
                            _ => {
                                return Err(Diag::new(
                                    "H008",
                                    "the `?` operator can only be used on `Result`s in a function that returns `Result`",
                                    e.pos,
                                ))
                            }
                        };
                        self.t.res.insert(e.id, Res::Try { option: false, conv });
                        Ok(a[0].clone())
                    }
                    Ty::Var(_) => Err(Diag::new("H005", "type annotations needed for `?`", e.pos)),
                    _ => Err(Diag::new(
                        "H006",
                        format!("the `?` operator can only be applied to values of type `Option` or `Result`, found `{}`", self.show(&t)),
                        e.pos,
                    )),
                }
            }
            ExprKind::Closure { params, ret, body, is_move } => {
                let (exp_params, exp_ret) = match expected.map(|t| self.resolve(t)) {
                    Some(Ty::Fn(ps, r)) if ps.len() == params.len() => (Some(ps), Some(*r)),
                    _ => (None, None),
                };
                let mut pts = Vec::new();
                for (i, p) in params.iter().enumerate() {
                    let t = match &p.ty {
                        Some(te) => {
                            let t = self.ty_of(te)?;
                            if let Some(eps) = &exp_params {
                                self.unify(&eps[i], &t, p.pat.pos)?;
                            }
                            t
                        }
                        None => match &exp_params {
                            Some(eps) => eps[i].clone(),
                            None => self.fresh(),
                        },
                    };
                    pts.push(t);
                }
                let rt = match ret {
                    Some(r) => self.ty_of(r)?,
                    None => match exp_ret {
                        Some(r) => r,
                        None => self.fresh(),
                    },
                };
                self.closures.push(ClosureCx { id: e.id, ret: rt.clone(), captures: vec![], depth: self.closures.len() + 1 });
                self.scopes.push(vec![]);
                for (p, t) in params.iter().zip(pts.iter()) {
                    self.check_pat(&p.pat, t, true)?;
                    if !matches!(self.resolve_keep_ref(t), Ty::Ref(..))
                        && p.ty.as_ref().map(|te| !matches!(te, TypeExpr::Ref(..))).unwrap_or(true)
                    {
                        self.mark_owned(&p.pat);
                    }
                }
                let saved_loops = std::mem::take(&mut self.loops);
                let bt = self.check_expr(body, Some(&rt))?;
                self.loops = saved_loops;
                self.unify(&rt, &bt, body.pos)?;
                self.scopes.pop();
                let cx = self.closures.pop().unwrap();
                self.t
                    .closures
                    .insert(cx.id, ClosureInfo { captures: cx.captures, is_move: *is_move, params: pts.clone(), ret: rt.clone() });
                Ok(Ty::Fn(pts, Box::new(rt)))
            }
            ExprKind::Cast(x, te) => {
                let target = self.ty_of(te)?;
                let tr = self.resolve(&target);
                let is_int_lit = match &x.kind {
                    ExprKind::Lit(Lit::Int(_, None)) => true,
                    ExprKind::Unary(UnOp::Neg, inner) => matches!(inner.kind, ExprKind::Lit(Lit::Int(_, None))),
                    _ => false,
                };
                let hint = match tr {
                    Ty::Int(_) if is_int_lit => Some(&target),
                    _ => None,
                };
                let t = self.check_expr(x, hint)?;
                let src = self.resolve(&t);
                let ok_target = matches!(tr, Ty::Int(_) | Ty::Float(_) | Ty::Char | Ty::Bool);
                if !ok_target {
                    return Err(Diag::new("H010", format!("non-primitive cast to `{}`", self.show(&target)), e.pos));
                }
                let ok = match (&src, &tr) {
                    (Ty::Int(_), Ty::Int(_)) | (Ty::Int(_), Ty::Float(_)) | (Ty::Float(_), Ty::Int(_)) | (Ty::Float(_), Ty::Float(_)) => {
                        true
                    }
                    (Ty::Var(_), Ty::Int(_)) | (Ty::Var(_), Ty::Float(_)) => true,
                    (Ty::Char, Ty::Int(_)) | (Ty::Bool, Ty::Int(_)) => true,
                    (Ty::Int(IntTy::U8), Ty::Char) => true,
                    (Ty::Var(_), Ty::Char) => {
                        if self.var_kind(&src) == Some(VarKind::Int) {
                            self.unify(&Ty::Int(IntTy::U8), &src, x.pos)?;
                            true
                        } else {
                            false
                        }
                    }
                    (Ty::Adt(a), Ty::Int(_)) => {
                        let adt = &self.adts[*a as usize];
                        adt.is_enum && adt.variants.iter().all(|v| v.kind == FieldsKind::Unit)
                    }
                    (Ty::Bool, Ty::Bool) | (Ty::Char, Ty::Char) => true,
                    _ => false,
                };
                if !ok {
                    return Err(Diag::new("H006", format!("casting `{}` as `{}` is invalid", self.show(&t), self.show(&target)), e.pos));
                }
                Ok(target)
            }
            ExprKind::Range(lo, hi, incl) => {
                let el = match expected.map(|t| self.resolve(t)) {
                    Some(Ty::App(Con::Range, a)) | Some(Ty::App(Con::RangeInclusive, a)) => a[0].clone(),
                    _ => self.fresh(),
                };
                if let Some(lo) = lo {
                    let t = self.check_expr(lo, Some(&el))?;
                    self.unify(&el, &t, lo.pos)?;
                }
                if let Some(hi) = hi {
                    let t = self.check_expr(hi, Some(&el))?;
                    self.unify(&el, &t, hi.pos)?;
                }
                Ok(Ty::App(if *incl { Con::RangeInclusive } else { Con::Range }, vec![el]))
            }
            ExprKind::Macro(m) => self.check_macro(e, m, expected),
        }
    }

    fn check_index_arg(&mut self, idx: &Expr, is_range: bool) -> CResult<()> {
        let it = self.check_expr(idx, Some(&Ty::usize()))?;
        if is_range {
            self.unify(&Ty::App(Con::Range, vec![Ty::usize()]), &it, idx.pos)
        } else {
            self.unify(&Ty::usize(), &it, idx.pos)
        }
    }

    fn find_loop(&self, label: &Option<String>, pos: Pos) -> CResult<usize> {
        let depth = self.closures.len();
        for i in (0..self.loops.len()).rev() {
            if self.loops[i].closure_depth != depth {
                break;
            }
            match label {
                None => return Ok(i),
                Some(l) if self.loops[i].label.as_ref() == Some(l) => return Ok(i),
                _ => {}
            }
        }
        match label {
            Some(l) => Err(Diag::new("H008", format!("use of undeclared label `'{}`", l), pos)),
            None => Err(Diag::new("H008", "`break`/`continue` outside of a loop", pos)),
        }
    }

    /// Item type when iterating over a value of type `t` in a `for` loop / IntoIterator.
    fn iter_item_ty(&mut self, t: &Ty, by_mut_ref: bool, pos: Pos) -> CResult<Ty> {
        let r = self.resolve(t);
        // iterating a reference yields references (`for x in &v` -> `&T`)
        let level = match self.resolve_keep_ref(t) {
            _ if by_mut_ref => Some(true),
            Ty::Ref(m, _) => Some(m),
            _ => None,
        };
        let wrap = |x: Ty| match level {
            Some(m) => Ty::Ref(m, Box::new(x)),
            None => x,
        };
        let shared = |x: Ty| match level {
            Some(_) => Ty::Ref(false, Box::new(x)),
            None => x,
        };
        Ok(match r {
            Ty::App(Con::Vec, a) | Ty::App(Con::Slice, a) | Ty::App(Con::Deque, a) => wrap(a[0].clone()),
            Ty::Array(el, _) => wrap(*el),
            Ty::App(Con::HashMap, a) | Ty::App(Con::BTreeMap, a) => Ty::Tuple(vec![shared(a[0].clone()), wrap(a[1].clone())]),
            Ty::App(Con::HashSet, a) | Ty::App(Con::BTreeSet, a) => shared(a[0].clone()),
            Ty::App(Con::Iter, a) | Ty::App(Con::Receiver, a) => a[0].clone(),
            Ty::App(Con::Range, a) | Ty::App(Con::RangeInclusive, a) => {
                let el = a[0].clone();
                match self.resolve(&el) {
                    Ty::Int(_) | Ty::Char => {}
                    Ty::Var(_) => {
                        if self.var_kind(&el) != Some(VarKind::Int) {
                            let v = self.fresh_int();
                            self.unify(&el, &v, pos)?;
                        }
                    }
                    _ => return Err(Diag::new("H006", format!("`{}` is not an iterator", self.show(t)), pos)),
                }
                el
            }
            Ty::App(Con::Option, a) => a[0].clone(),
            Ty::App(Con::Result, a) => a[0].clone(),
            Ty::Var(_) => return Err(Diag::new("H005", "type annotations needed: cannot iterate over a value of unknown type", pos)),
            _ => return Err(Diag::new("H006", format!("`{}` is not an iterator", self.show(t)), pos)),
        })
    }

    fn check_binary(&mut self, e: &Expr, op: BinOp, l: &Expr, r: &Expr, expected: Option<&Ty>) -> CResult<Ty> {
        match op {
            BinOp::And | BinOp::Or => {
                let lt = self.check_expr(l, Some(&Ty::Bool))?;
                self.unify(&Ty::Bool, &lt, l.pos)?;
                let rt = self.check_expr(r, Some(&Ty::Bool))?;
                self.unify(&Ty::Bool, &rt, r.pos)?;
                Ok(Ty::Bool)
            }
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                let lt = self.check_expr(l, None)?;
                let rt = self.check_expr(r, Some(&strip_top(&lt)))?;
                // `OsStr: PartialEq<str>` (and the reverse, and `OsString`)
                let os = |t: &Ty| matches!(t, Ty::App(Con::OsStr | Con::OsString, _));
                let (lr, rr) = (self.resolve(&lt), self.resolve(&rt));
                if (os(&lr) && rr == Ty::Str) || (lr == Ty::Str && os(&rr)) {
                    return Ok(Ty::Bool);
                }
                self.unify(&lt, &rt, r.pos)?;
                let tr = if matches!(op, BinOp::Eq | BinOp::Ne) { "PartialEq" } else { "PartialOrd" };
                self.pending.push(Pending::Trait(lt, tr, e.pos));
                Ok(Ty::Bool)
            }
            BinOp::Shl | BinOp::Shr => {
                let lt = self.check_expr(l, expected)?;
                let rt = self.check_expr(r, None)?;
                if !matches!(self.resolve(&lt), Ty::Int(_) | Ty::Var(_)) || !matches!(self.resolve(&rt), Ty::Int(_) | Ty::Var(_)) {
                    return Err(Diag::new("H006", format!("no implementation for `{} << {}`", self.show(&lt), self.show(&rt)), e.pos));
                }
                if let Ty::Var(_) = self.resolve(&rt) {
                    if self.var_kind(&rt) == Some(VarKind::General) {
                        let v = self.fresh_int();
                        self.unify(&v, &rt, r.pos)?;
                    }
                }
                Ok(strip_top(&lt))
            }
            _ => {
                let lt = self.check_expr(l, expected)?;
                let lr = self.resolve(&lt);
                if let Some(tr) = bin_trait(op, false) {
                    let user_l = matches!(self.strip_rc(&lt), Ty::Adt(_) | Ty::Inst(..) | Ty::Param(_));
                    if user_l {
                        if let Ty::Param(pid) = self.resolve(&lt) {
                            // `T: Add<Output = T>`: resolved per instance by the compiler
                            if self.bounds_imply(&self.params[pid as usize].bounds, tr) {
                                let rt = self.check_expr(r, Some(&lt))?;
                                self.unify(&lt, &rt, r.pos)?;
                                let out = self.params[pid as usize].assoc.iter().find(|x| x.0 == "Output").map(|x| x.1.clone());
                                return Ok(out.unwrap_or(Ty::Param(pid)));
                            }
                        }
                        let rt = self.check_expr(r, None)?;
                        if let Some(t) = self.op_impl(e, tr, &lt, Some(&rt))? {
                            return Ok(t);
                        }
                        return Err(Diag::new(
                            "H006",
                            format!("cannot apply binary operator to `{}` and `{}` (no `impl {}`)", self.show(&lt), self.show(&rt), tr),
                            e.pos,
                        ));
                    }
                    // `2.0 * v`: a built-in left operand with a user right operand
                    let simple_r =
                        matches!(r.kind, ExprKind::Path(_) | ExprKind::Call(..) | ExprKind::Struct { .. } | ExprKind::MethodCall { .. });
                    let numeric =
                        matches!(lr, Ty::Int(_) | Ty::Float(_)) || matches!(self.var_kind(&lr), Some(VarKind::Int) | Some(VarKind::Float));
                    if simple_r && numeric {
                        let rt = self.check_expr(r, None)?;
                        if matches!(self.resolve(&rt), Ty::Adt(_) | Ty::Inst(..)) {
                            if let Some(t) = self.op_impl(e, tr, &lt, Some(&rt))? {
                                return Ok(t);
                            }
                        }
                        self.unify(&lt, &rt, r.pos)?;
                        let k = self.resolve(&lt);
                        let ok = match op {
                            BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor => matches!(k, Ty::Int(_) | Ty::Bool | Ty::Var(_)),
                            BinOp::Shl | BinOp::Shr => matches!(k, Ty::Int(_) | Ty::Var(_)),
                            _ => matches!(k, Ty::Int(_) | Ty::Float(_) | Ty::Var(_)),
                        };
                        if !ok {
                            return Err(Diag::new("H006", format!("cannot apply binary operator to type `{}`", self.show(&lt)), e.pos));
                        }
                        return Ok(strip_top(&lt));
                    }
                }
                if op == BinOp::Add && matches!(lr, Ty::App(Con::String, _)) {
                    let rt = self.check_expr(r, None)?;
                    if !matches!(self.resolve_keep_ref(&rt), Ty::Ref(..)) && !matches!(self.resolve(&rt), Ty::Str) {
                        if let Ty::App(Con::String, _) = self.resolve(&rt) {
                            return Err(Diag::new("H003", "mismatched types: expected `&str`, found `String` (borrow it: `&s`)", r.pos));
                        }
                    }
                    self.unify(&Ty::Str, &rt, r.pos)?;
                    return Ok(Ty::string());
                }
                if let Ty::App(c @ (Con::Instant | Con::SystemTime), _) = lr {
                    // `t + d`, `t - d` -> the same kind of time; `Instant - Instant` -> Duration
                    if matches!(op, BinOp::Add | BinOp::Sub) {
                        let rt = self.check_expr(r, None)?;
                        let rr = strip_top(&self.resolve(&rt));
                        if op == BinOp::Sub && c == Con::Instant && matches!(rr, Ty::App(Con::Instant, _)) {
                            return Ok(Ty::App(Con::Duration, vec![]));
                        }
                        self.unify(&Ty::App(Con::Duration, vec![]), &rt, r.pos)?;
                        return Ok(Ty::App(c, vec![]));
                    }
                }
                if let Ty::App(Con::Duration, _) = lr {
                    if matches!(op, BinOp::Add | BinOp::Sub) {
                        let rt = self.check_expr(r, Some(&lt))?;
                        self.unify(&lt, &rt, r.pos)?;
                        return Ok(Ty::App(Con::Duration, vec![]));
                    }
                    if matches!(op, BinOp::Mul | BinOp::Div) {
                        let rt = self.check_expr(r, Some(&Ty::Int(IntTy::U32)))?;
                        self.unify(&Ty::Int(IntTy::U32), &rt, r.pos)?;
                        return Ok(Ty::App(Con::Duration, vec![]));
                    }
                }
                if matches!(lr, Ty::Str) && op == BinOp::Add {
                    return Err(Diag::new("H006", "cannot add `&str` to `&str` (use `.to_string()` or `format!`)", e.pos));
                }
                let rt = self.check_expr(r, Some(&strip_top(&lt)))?;
                self.unify(&lt, &rt, r.pos)?;
                let k = self.resolve(&lt);
                let ok = match op {
                    BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor => matches!(k, Ty::Int(_) | Ty::Bool | Ty::Var(_)),
                    _ => matches!(k, Ty::Int(_) | Ty::Float(_) | Ty::Var(_)),
                };
                if !ok {
                    return Err(Diag::new("H006", format!("cannot apply binary operator to type `{}`", self.show(&lt)), e.pos));
                }
                // std implements arithmetic for `T`, `&T` on either side, not `&&T` (E0369)
                if self.ref_depth(&lt) > 1 || self.ref_depth(&rt) > 1 {
                    let verb = match op {
                        BinOp::Add => "add",
                        BinOp::Sub => "subtract",
                        BinOp::Mul => "multiply",
                        BinOp::Div => "divide",
                        BinOp::Rem => "calculate the remainder of",
                        _ => "apply a binary operator to",
                    };
                    return Err(Diag::new(
                        "H006",
                        format!("cannot {} `{}` to `{}`", verb, self.show_keep_ref(&rt), self.show_keep_ref(&lt)),
                        e.pos,
                    ));
                }
                Ok(strip_top(&lt))
            }
        }
    }

    /// How many `&` a type has on top (`&&i32`: 2).
    fn ref_depth(&self, t: &Ty) -> usize {
        match self.resolve_keep_ref(t) {
            Ty::Ref(_, inner) => 1 + self.ref_depth(&inner),
            _ => 0,
        }
    }

    /// A type with its references, as rustc shows an operand.
    fn show_keep_ref(&self, t: &Ty) -> String {
        match self.resolve_keep_ref(t) {
            Ty::Ref(m, inner) => format!("&{}{}", if m { "mut " } else { "" }, self.show_keep_ref(&inner)),
            // unresolved literals, as rustc names them
            Ty::Var(v) if self.vars[v as usize].kind == VarKind::Int => "{integer}".to_string(),
            Ty::Var(v) if self.vars[v as usize].kind == VarKind::Float => "{float}".to_string(),
            _ => self.show(t),
        }
    }

    /// Place used mutably (`&mut x`, `x.push()`): x must be `mut` or a `&mut` reference.
    fn check_place_mut(&mut self, p: &Expr) -> CResult<()> {
        self.place_mut_inner(p, false)
    }
    fn check_place_mut_assign(&mut self, p: &Expr) -> CResult<()> {
        self.place_mut_inner(p, true)
    }

    fn place_mut_inner(&mut self, p: &Expr, assign: bool) -> CResult<()> {
        match &p.kind {
            ExprKind::Path(path) if path.segs.len() == 1 => {
                if let Some(Res::Local(lid)) = self.t.res.get(&p.id).cloned() {
                    self.note_capture(lid, true);
                    let l = &self.t.locals[lid as usize];
                    let is_mut_ref = matches!(self.resolve_keep_ref(&l.ty), Ty::Ref(true, _));
                    if l.owned && !l.mutable && !is_mut_ref && !self.uninit_locals.contains(&lid) {
                        let msg = if assign {
                            format!("cannot assign twice to immutable variable `{}`", l.name)
                        } else {
                            format!("cannot borrow `{}` as mutable, as it is not declared as mutable", l.name)
                        };
                        return Err(Diag::new("H007", msg, p.pos));
                    }
                }
                Ok(())
            }
            ExprKind::Field(b, _) | ExprKind::TupleField(b, _) | ExprKind::Index(b, _, _) => {
                let bt = self.t.ty.get(&b.id).cloned();
                if let Some(bt) = bt {
                    match self.resolve_keep_ref(&bt) {
                        Ty::Ref(true, _) => {
                            self.mark_captured_mut(b);
                            return Ok(());
                        }
                        Ty::Ref(false, _) if !matches!(b.kind, ExprKind::Path(_)) => {}
                        _ => {}
                    }
                }
                self.place_mut_inner(b, false)
            }
            ExprKind::Unary(UnOp::Deref, b) => {
                self.mark_captured_mut(b);
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn mark_captured_mut(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Path(_) => {
                if let Some(Res::Local(lid)) = self.t.res.get(&e.id).cloned() {
                    self.note_capture(lid, true);
                }
            }
            ExprKind::Field(b, _) | ExprKind::TupleField(b, _) | ExprKind::Index(b, _, _) | ExprKind::Unary(UnOp::Deref, b) => {
                self.mark_captured_mut(b)
            }
            _ => {}
        }
    }

    fn check_path_expr(&mut self, e: &Expr, p: &Path, expected: Option<&Ty>) -> CResult<Ty> {
        let names = p.names();
        if names.len() == 1 {
            let n = names[0];
            if let Some(lid) = self.lookup_local(n) {
                self.t.res.insert(e.id, Res::Local(lid));
                self.note_capture(lid, false);
                return Ok(self.t.locals[lid as usize].ty.clone());
            }
            if let Some(&f) = self.fn_by_name.get(n) {
                self.t.res.insert(e.id, Res::Fn(f));
                let (ps, ret, _) = self.inst_fn(f, e.id, e.pos, &[], &p.segs[0].generics)?;
                return Ok(Ty::Fn(ps, Box::new(ret)));
            }
            if let Some(&c) = self.const_by_name.get(n) {
                self.t.res.insert(e.id, Res::Const(c));
                return Ok(self.consts[c as usize].ty.clone());
            }
        }
        // variants / unit structs / consts / ctor fns as values
        if let Some(r) = self.resolve_pat_path(&names, p.pos).ok().flatten() {
            match &r {
                Res::Variant(VariantRef::Adt(a, i)) => {
                    let v = self.adts[*a as usize].variants[*i as usize].clone();
                    self.t.res.insert(e.id, r.clone());
                    let (at, args) = self.adt_fresh(*a);
                    return Ok(match v.kind {
                        FieldsKind::Unit => at,
                        FieldsKind::Tuple => Ty::Fn(self.field_tys(*a, *i, &args), Box::new(at)),
                        FieldsKind::Named => {
                            return Err(Diag::new("H002", format!("expected value, found struct variant `{}`", names.join("::")), e.pos))
                        }
                    });
                }
                Res::Variant(VariantRef::Builtin(c, i)) => {
                    self.t.res.insert(e.id, r.clone());
                    return Ok(match (c, i) {
                        (Con::Option, 0) => {
                            let t = if let Some(g) = p.segs.last().unwrap().generics.first() {
                                self.ty_of(g)?
                            } else {
                                match expected.map(|x| self.resolve(x)) {
                                    Some(Ty::App(Con::Option, a)) => a[0].clone(),
                                    _ => self.fresh(),
                                }
                            };
                            Ty::option(t)
                        }
                        (Con::Option, _) => {
                            let t = self.fresh();
                            Ty::Fn(vec![t.clone()], Box::new(Ty::option(t)))
                        }
                        (Con::Result, k) => {
                            let t = self.fresh();
                            let er = self.fresh();
                            let arg = if *k == 0 { t.clone() } else { er.clone() };
                            Ty::Fn(vec![arg], Box::new(Ty::result(t, er)))
                        }
                        (Con::Ordering, _) => Ty::ordering(),
                        (Con::AtomicOrdering, _) => Ty::App(Con::AtomicOrdering, vec![]),
                        _ => unreachable!(),
                    });
                }
                Res::StructCtor(a) => {
                    let v = self.adts[*a as usize].variants[0].clone();
                    self.t.res.insert(e.id, r.clone());
                    let (at, args) = self.adt_fresh(*a);
                    return Ok(match v.kind {
                        FieldsKind::Unit => at,
                        FieldsKind::Tuple => Ty::Fn(self.field_tys(*a, 0, &args), Box::new(at)),
                        FieldsKind::Named => {
                            return Err(Diag::new("H002", format!("expected value, found struct `{}`", names.join("::")), e.pos))
                        }
                    });
                }
                Res::Const(c) => {
                    let t = self.consts[*c as usize].ty.clone();
                    self.t.res.insert(e.id, r.clone());
                    return Ok(t);
                }
                Res::NumConst(_) => {
                    let t = self.variant_value_ty(&r, e.pos)?;
                    self.t.res.insert(e.id, r.clone());
                    return Ok(t);
                }
                _ => {}
            }
        }
        // std::time::UNIX_EPOCH / SystemTime::UNIX_EPOCH
        if names.last() == Some(&"UNIX_EPOCH") {
            let c = self.canon_path(&names).unwrap_or_default();
            let owner = self.canon_path(&names[..names.len() - 1]).unwrap_or_default();
            if c == "time::UNIX_EPOCH" || owner == "SystemTime" {
                self.t.res.insert(e.id, Res::NumConst(ConstVal::Int(0, IntTy::U64)));
                return Ok(Ty::App(Con::SystemTime, vec![]));
            }
        }
        // Type::assoc_fn as a value
        if names.len() >= 2 {
            if let Some((t, fty)) = self.assoc_fn_value(e, p)? {
                let _ = t;
                return Ok(fty);
            }
        }
        if names.len() == 1 {
            if let Some(Import::Std(s)) = self.imports.get(names[0]) {
                return Err(Diag::new("H010", format!("`{}` cannot be used as a value here", s), e.pos));
            }
            return Err(Diag::new("H002", format!("cannot find value `{}` in this scope", names[0]), e.pos));
        }
        Err(Diag::new("H002", format!("cannot find `{}` in this scope", names.join("::")), e.pos))
    }

    /// `Type::method` used as a function value (e.g. `.map(String::from)`, `.map(Point::norm)`).
    fn assoc_fn_value(&mut self, e: &Expr, p: &Path) -> CResult<Option<(Ty, Ty)>> {
        let names = p.names();
        let owner = &names[..names.len() - 1];
        let name = names[names.len() - 1];
        if let Some(a) = self.user_adt_of(owner) {
            let ot = if owner[0] == "Self" { self.self_ty.clone().unwrap() } else { self.adt_fresh(a).0 };
            if let Some((MethodTarget::User(f), _, ps, ret)) = self.resolve_user_method(&ot, name, e.id, e.pos, &[])? {
                self.t.res.insert(e.id, Res::Fn(f));
                return Ok(Some((ot, Ty::Fn(ps.iter().map(strip_top).collect(), Box::new(ret)))));
            }
        }
        // builtin method/assoc as a function value
        let canon = self.canon_path(owner).unwrap_or_else(|| owner.join("::"));
        let simple = canon.rsplit("::").next().unwrap_or(&canon).to_string();
        if let Some(si) = self.assoc_sigs.iter().position(|s| s.kind == simple && s.name == name) {
            let (params, ret) = self.instantiate_sig(si, true, &HashMap::new(), None)?;
            self.t.res.insert(e.id, Res::Native(format!("{}::{}", simple, name), Aux::None));
            return Ok(Some((ret.clone(), Ty::Fn(params, Box::new(ret)))));
        }
        if canon == "String" && name == "from" {
            self.t.res.insert(e.id, Res::Native("String::from".into(), Aux::None));
            return Ok(Some((Ty::string(), Ty::Fn(vec![Ty::Str], Box::new(Ty::string())))));
        }
        if let Some(recv) = self.builtin_type_for_ufcs(&canon) {
            if let Some((key, sk, params, ret, _)) = self.lookup_builtin_method(&recv, name, e.pos)? {
                let mut ps = vec![recv.clone()];
                ps.extend(params);
                let aux = self.aux_for(&recv);
                self.t.res.insert(e.id, Res::Method { target: MethodTarget::Native(key, aux), self_kind: sk, recv_iter: false });
                return Ok(Some((recv, Ty::Fn(ps, Box::new(ret)))));
            }
        }
        Ok(None)
    }

    fn user_adt_of(&self, owner: &[&str]) -> Option<AdtId> {
        if owner.len() != 1 {
            return None;
        }
        if owner[0] == "Self" {
            if let Some(Ty::Adt(a) | Ty::Inst(a, _)) = &self.self_ty {
                return Some(*a);
            }
        }
        self.adt_by_name.get(owner[0]).cloned().or_else(|| match self.imports.get(owner[0]) {
            Some(Import::Adt(a)) => Some(*a),
            _ => None,
        })
    }

    fn builtin_type_for_ufcs(&mut self, canon: &str) -> Option<Ty> {
        if let Some(i) = IntTy::from_name(canon) {
            return Some(Ty::Int(i));
        }
        Some(match canon {
            "f64" => Ty::Float(FloatTy::F64),
            "f32" => Ty::Float(FloatTy::F32),
            "char" => Ty::Char,
            "bool" => Ty::Bool,
            "str" => Ty::Str,
            "String" => Ty::string(),
            "Vec" => {
                let t = self.fresh();
                Ty::vec(t)
            }
            "Option" => {
                let t = self.fresh();
                Ty::option(t)
            }
            _ => return None,
        })
    }

    fn aux_for(&self, recv: &Ty) -> Aux {
        match self.resolve(recv) {
            Ty::Int(i) => Aux::Int(i),
            Ty::Float(f) => Aux::Float(f),
            Ty::Var(_) => match self.var_kind(recv) {
                Some(VarKind::Float) => Aux::Ty(recv.clone()),
                Some(VarKind::Int) => Aux::Ty(recv.clone()),
                _ => Aux::Ty(recv.clone()),
            },
            _ => Aux::Ty(recv.clone()),
        }
    }

    /// `&T` where `T` is expected or the other way round (E0308); only when both
    /// sides are known. `&U` for `&T` is left to deref coercions.
    fn check_level(&self, expected: &Ty, got: &Ty, pos: Pos) -> CResult<()> {
        let e = self.resolve_keep_ref(expected);
        let g = self.resolve_keep_ref(got);
        let known = |t: &Ty| match self.resolve(t) {
            Ty::Var(_) => self.var_kind(t) != Some(VarKind::General),
            Ty::Never | Ty::Param(_) => false,
            _ => true,
        };
        let bad = match (&e, &g) {
            (Ty::Ref(..), Ty::Ref(..)) => false,
            (Ty::Ref(_, inner), g) => known(g) && known(inner) && !matches!(g, Ty::Never | Ty::Param(_) | Ty::Fn(..)),
            (e, Ty::Ref(_, inner)) => known(e) && known(inner) && !matches!(e, Ty::Never | Ty::Param(_) | Ty::Fn(..) | Ty::Dyn(_)),
            _ => false,
        };
        if bad {
            return Err(Diag::new("H003", format!("mismatched types: expected `{}`, found `{}`", self.show(&e), self.show(&g)), pos));
        }
        Ok(())
    }

    fn check_args(&mut self, args: &[Expr], params: &[Ty], pos: Pos, what: &str) -> CResult<()> {
        if args.len() != params.len() {
            return Err(Diag::new(
                "H004",
                format!(
                    "{} takes {} argument{} but {} {} supplied",
                    what,
                    params.len(),
                    if params.len() == 1 { "" } else { "s" },
                    args.len(),
                    if args.len() == 1 { "was" } else { "were" }
                ),
                pos,
            ));
        }
        let strict = std::mem::replace(&mut self.strict_args, false);
        for (a, p) in args.iter().zip(params.iter()) {
            if let Ty::Var(id) = p {
                if let Some(i) = self.path_params.iter().position(|x| x.0 == *id) {
                    let (_, tr) = self.path_params.swap_remove(i);
                    self.pending.push(Pending::Trait(p.clone(), tr, a.pos));
                }
            }
            let t = self.check_expr(a, Some(p))?;
            if strict {
                self.check_level(p, &t, a.pos)?;
            }
            // deref coercion `&Rc<T>` -> `&T`
            if !self.can_unify(p, &t) {
                if let Ty::App(Con::Rc, inner) = self.resolve(&t) {
                    if self.can_unify(p, &inner[0]) {
                        self.unify(p, &inner[0], a.pos)?;
                        continue;
                    }
                }
            }
            self.unify(p, &t, a.pos)?;
            if let Ty::Ref(true, _) = p {
                if let ExprKind::Ref(true, _) = a.kind {
                } else {
                    // passing an existing &mut binding is fine
                }
            }
        }
        Ok(())
    }

    fn check_call(&mut self, e: &Expr, callee: &Expr, args: &[Expr], expected: Option<&Ty>) -> CResult<Ty> {
        if let ExprKind::Path(p) = &callee.kind {
            let names = p.names();
            // local closure variable
            if names.len() == 1 && self.lookup_local(names[0]).is_some() {
                let ct = self.check_expr(callee, None)?;
                return match self.resolve(&ct) {
                    Ty::Fn(ps, r) => {
                        self.check_args(args, &ps, e.pos, "this function")?;
                        Ok(*r)
                    }
                    Ty::Var(_) => Err(Diag::new("H005", "type annotations needed: cannot call a value of unknown type", e.pos)),
                    _ => Err(Diag::new("H006", format!("expected function, found `{}`", self.show(&ct)), callee.pos)),
                };
            }
            if names.len() == 1 {
                if let Some(&f) = self.fn_by_name.get(names[0]) {
                    self.t.res.insert(callee.id, Res::Fn(f));
                    let (ps, ret, _) = self.inst_fn(f, callee.id, e.pos, &[], &p.segs[0].generics)?;
                    if let Some(ex) = expected {
                        if has_param(&self.fns[f as usize].ret) && self.can_unify(ex, &ret) {
                            let _ = self.unify_inner(ex, &ret);
                        }
                    }
                    let fname = self.fns[f as usize].name.clone();
                    self.strict_args = true;
                    self.check_args(args, &ps, e.pos, &format!("function `{}`", fname))?;
                    self.set_ty(callee.id, &Ty::unit(), callee.pos);
                    return Ok(ret);
                }
            }
            // variants and tuple-struct constructors
            if let Some(r) = self.resolve_pat_path(&names, p.pos).ok().flatten() {
                match &r {
                    Res::Variant(_) | Res::StructCtor(_) => {
                        let (owner, fields) = match self.variant_fields(&r, e.pos) {
                            Ok(x) => x,
                            Err(_) => return Err(Diag::new("H006", format!("`{}` is not a function", names.join("::")), callee.pos)),
                        };
                        if let Some(ex) = expected {
                            if self.can_unify(ex, &owner) {
                                self.unify(ex, &owner, e.pos)?;
                            }
                        }
                        self.t.res.insert(callee.id, r);
                        self.set_ty(callee.id, &Ty::unit(), callee.pos);
                        self.check_args(args, &fields, e.pos, "this constructor")?;
                        return Ok(owner);
                    }
                    _ => {}
                }
            }
            if names.len() >= 2 || self.imports.contains_key(names[0]) || PRELUDE.contains(&names[0]) {
                if let Some(t) = self.check_assoc_call(e, callee, p, args, expected)? {
                    self.set_ty(callee.id, &Ty::unit(), callee.pos);
                    return Ok(t);
                }
            }
            if names.len() == 1 {
                return Err(Diag::new("H002", format!("cannot find function `{}` in this scope", names[0]), callee.pos));
            }
            return Err(Diag::new("H002", format!("cannot find function `{}`", names.join("::")), callee.pos));
        }
        let ct = self.check_expr(callee, None)?;
        match self.resolve(&ct) {
            Ty::Fn(ps, r) => {
                self.check_args(args, &ps, e.pos, "this function")?;
                Ok(*r)
            }
            _ => Err(Diag::new("H006", format!("expected function, found `{}`", self.show(&ct)), callee.pos)),
        }
    }

    fn native_call(&mut self, callee: &Expr, key: &str, aux: Aux) {
        self.t.res.insert(callee.id, Res::Native(key.to_string(), aux));
    }

    /// `Type::function(args)` for user and builtin types. Returns None if not found.
    fn check_assoc_call(&mut self, e: &Expr, callee: &Expr, p: &Path, args: &[Expr], expected: Option<&Ty>) -> CResult<Option<Ty>> {
        let names = p.names();
        let owner = &names[..names.len() - 1];
        let name = names[names.len() - 1];
        let pos = e.pos;
        let turbofish = &p.segs.last().unwrap().generics;
        // `Trait::method(recv, ..)`
        if owner.len() == 1 && self.trait_by_name.contains_key(owner[0]) && !args.is_empty() {
            let rt = self.check_expr(&args[0], None)?;
            let r = self.resolve(&rt);
            if let Some((target, sk, ps, ret)) = self.resolve_user_method(&r, name, callee.id, pos, turbofish)? {
                let target = self.ref_impl_method(owner[0], name, &rt, sk, target);
                self.check_args(&args[1..], &ps[1.min(ps.len())..], pos, &format!("function `{}`", name))?;
                self.t.res.insert(callee.id, Res::Method { target, self_kind: sk.unwrap_or(SelfKind::Value), recv_iter: false });
                return Ok(Some(ret));
            }
            return Err(Diag::new("H002", format!("no method `{}` in trait `{}` for `{}`", name, owner[0], self.show(&rt)), callee.pos));
        }
        // `T::f()`, `Self::f()` with a generic or `Self` owner
        if owner.len() == 1 {
            let ot = if owner[0] == "Self" { self.self_ty.clone() } else { self.generic_env.get(owner[0]).cloned() };
            if let Some(ot) = ot {
                if !matches!(ot, Ty::Fn(..)) {
                    if let Some((target, sk, ps, ret)) = self.resolve_user_method(&ot, name, callee.id, pos, turbofish)? {
                        let res = match target {
                            MethodTarget::User(f) => Res::Fn(f),
                            t => Res::Method { target: t, self_kind: sk.unwrap_or(SelfKind::Value), recv_iter: false },
                        };
                        self.t.res.insert(callee.id, res);
                        if let Some(ex) = expected {
                            if self.can_unify(ex, &ret) {
                                self.unify(ex, &ret, pos)?;
                            }
                        }
                        self.check_args(args, &ps, pos, &format!("function `{}`", name))?;
                        return Ok(Some(ret));
                    }
                    if matches!(ot, Ty::Param(_)) {
                        if name == "default" && args.is_empty() {
                            self.pending.push(Pending::Trait(ot.clone(), "Default", pos));
                            self.t.res.insert(callee.id, Res::Default(ot.clone()));
                            return Ok(Some(ot));
                        }
                        return Err(Diag::new(
                            "H002",
                            format!("no function or associated item named `{}` found for `{}`", name, owner[0]),
                            callee.pos,
                        ));
                    }
                }
            }
        }
        // user types
        if let Some(a) = self.user_adt_of(owner) {
            let oseg = &p.segs[p.segs.len() - 2];
            let ot = if owner[0] == "Self" {
                self.self_ty.clone().unwrap()
            } else if !oseg.generics.is_empty() {
                let tp = Path { segs: vec![oseg.clone()], pos: oseg.pos };
                self.ty_of_path(&tp, None)?
            } else {
                self.adt_fresh(a).0
            };
            // several `impl From<X>`: pick by the argument type below, not the first impl
            let by_arg = name == "from" && args.len() == 1 && self.adts[a as usize].from.len() > 1;
            if let Some((target, sk, ps, ret)) = if by_arg { None } else { self.resolve_user_method(&ot, name, callee.id, pos, turbofish)? }
            {
                let res = match target {
                    MethodTarget::User(f) => Res::Fn(f),
                    t => Res::Method { target: t, self_kind: sk.unwrap_or(SelfKind::Value), recv_iter: false },
                };
                self.t.res.insert(callee.id, res);
                if let Some(ex) = expected {
                    if self.can_unify(ex, &ret) {
                        self.unify(ex, &ret, pos)?;
                    }
                }
                self.check_args(args, &ps, pos, &format!("function `{}`", name))?;
                return Ok(Some(ret));
            }
            if name == "default" && args.is_empty() {
                self.pending.push(Pending::Trait(ot.clone(), "Default", pos));
                self.t.res.insert(callee.id, Res::Default(ot.clone()));
                return Ok(Some(ot));
            }
            if name == "from" && args.len() == 1 {
                let at = self.check_expr(&args[0], None)?;
                let from = self.adts[a as usize].from.clone();
                for (ft, fid) in from {
                    if self.can_unify(&ft, &at) {
                        self.unify(&ft, &at, args[0].pos)?;
                        self.t.res.insert(callee.id, Res::Fn(fid));
                        return Ok(Some(Ty::Adt(a)));
                    }
                }
                return Err(Diag::new(
                    "H006",
                    format!("the trait `From<{}>` is not implemented for `{}`", self.show(&at), self.adts[a as usize].name),
                    pos,
                ));
            }
            return Err(Diag::new(
                "H002",
                format!("no function or associated item named `{}` found for `{}`", name, self.adts[a as usize].name),
                callee.pos,
            ));
        }
        let canon_owner = if owner.is_empty() { None } else { self.canon_path(owner).or_else(|| Some(owner.join("::"))) };
        let full = match &canon_owner {
            Some(o) => format!("{}::{}", o, name),
            None => self.canon_path(&names).unwrap_or_else(|| name.to_string()),
        };
        let full = full.trim_start_matches("std::").to_string();
        // free std functions
        match full.as_str() {
            "max" | "min" | "cmp::max" | "cmp::min" => {
                if args.len() != 2 {
                    return Err(Diag::new("H004", "function takes 2 arguments", pos));
                }
                let t = self.check_expr(&args[0], expected)?;
                let t2 = self.check_expr(&args[1], Some(&t))?;
                self.unify(&t, &t2, args[1].pos)?;
                self.native_call(callee, if full.ends_with("max") { "any.max" } else { "any.min" }, Aux::Ty(t.clone()));
                return Ok(Some(strip_top(&t)));
            }
            "swap" | "mem::swap" => {
                if args.len() != 2 {
                    return Err(Diag::new("H004", "function takes 2 arguments", pos));
                }
                let t = self.check_expr(&args[0], None)?;
                let t2 = self.check_expr(&args[1], Some(&t))?;
                self.unify(&t, &t2, args[1].pos)?;
                self.native_call(callee, "mem.swap", Aux::None);
                return Ok(Some(Ty::unit()));
            }
            "replace" | "mem::replace" => {
                if args.len() != 2 {
                    return Err(Diag::new("H004", "function takes 2 arguments", pos));
                }
                let t = self.check_expr(&args[0], None)?;
                let t2 = self.check_expr(&args[1], Some(&strip_top(&t)))?;
                self.unify(&t, &t2, args[1].pos)?;
                self.native_call(callee, "mem.replace", Aux::None);
                return Ok(Some(strip_top(&t)));
            }
            "take" | "mem::take" => {
                if args.len() != 1 {
                    return Err(Diag::new("H004", "function takes 1 argument", pos));
                }
                let t = self.check_expr(&args[0], None)?;
                let st = strip_top(&t);
                self.pending.push(Pending::Default(callee.id, st.clone(), pos));
                self.native_call(callee, "mem.take", Aux::Ty(st.clone()));
                return Ok(Some(st));
            }
            "drop" => {
                if args.len() != 1 {
                    return Err(Diag::new("H004", "function takes 1 argument", pos));
                }
                self.check_expr(&args[0], None)?;
                self.native_call(callee, "drop", Aux::None);
                return Ok(Some(Ty::unit()));
            }
            "repeat" | "iter::repeat" => {
                if args.len() != 1 {
                    return Err(Diag::new("H004", "function takes 1 argument", pos));
                }
                let t = self.check_expr(&args[0], None)?;
                self.native_call(callee, "iter.repeat", Aux::None);
                return Ok(Some(Ty::iter(strip_top(&t))));
            }
            "once" | "iter::once" => {
                if args.len() != 1 {
                    return Err(Diag::new("H004", "function takes 1 argument", pos));
                }
                let t = self.check_expr(&args[0], None)?;
                self.native_call(callee, "iter.once", Aux::None);
                return Ok(Some(Ty::iter(strip_top(&t))));
            }
            "successors" | "iter::successors" => {
                if args.len() != 2 {
                    return Err(Diag::new("H004", "function takes 2 arguments", pos));
                }
                let el = self.fresh();
                let t = self.check_expr(&args[0], Some(&Ty::option(el.clone())))?;
                self.unify(&Ty::option(el.clone()), &t, args[0].pos)?;
                let fty = Ty::Fn(vec![el.clone()], Box::new(Ty::option(el.clone())));
                let t2 = self.check_expr(&args[1], Some(&fty))?;
                self.unify(&fty, &t2, args[1].pos)?;
                self.native_call(callee, "iter.successors", Aux::None);
                return Ok(Some(Ty::iter(el)));
            }
            "from_fn" | "iter::from_fn" => {
                if args.len() != 1 {
                    return Err(Diag::new("H004", "function takes 1 argument", pos));
                }
                let el = self.fresh();
                let fty = Ty::Fn(vec![], Box::new(Ty::option(el.clone())));
                let t = self.check_expr(&args[0], Some(&fty))?;
                self.unify(&fty, &t, args[0].pos)?;
                self.native_call(callee, "iter.from_fn", Aux::None);
                return Ok(Some(Ty::iter(el)));
            }
            f if f.starts_with("fs::") => {
                for cap in fs_caps(f.trim_start_matches("fs::")) {
                    self.require(cap, &format!("std::{}", f), callee.pos)?;
                }
                let io = |t: Ty| Ty::result(t, Ty::App(Con::IoError, vec![]));
                // `P: AsRef<Path>`: &str, String, &Path, PathBuf, OsStr, ...
                let p1 = self.fresh();
                let p2 = self.fresh();
                let (params, ret) = match f {
                    "fs::read_to_string" => (vec![p1], io(Ty::string())),
                    "fs::read" => (vec![p1], io(Ty::vec(Ty::Int(IntTy::U8)))),
                    "fs::write" => {
                        let c = self.fresh();
                        (vec![p1, c], io(Ty::unit()))
                    }
                    "fs::rename" => (vec![p1, p2], io(Ty::unit())),
                    "fs::copy" => (vec![p1, p2], io(Ty::Int(IntTy::U64))),
                    "fs::exists" => (vec![p1], io(Ty::Bool)),
                    "fs::create_dir" | "fs::create_dir_all" | "fs::remove_file" | "fs::remove_dir" | "fs::remove_dir_all" => {
                        (vec![p1], io(Ty::unit()))
                    }
                    "fs::read_dir" => (vec![p1], io(read_dir_ty())),
                    "fs::metadata" | "fs::symlink_metadata" => (vec![p1], io(Ty::App(Con::Metadata, vec![]))),
                    _ => {
                        let name = f.trim_start_matches("fs::");
                        return Err(Diag::new("H002", format!("cannot find function `{}` in module `std::fs`", name), callee.pos));
                    }
                };
                self.check_args(args, &params, pos, &format!("`{}`", f))?;
                let n_paths = if matches!(f, "fs::rename" | "fs::copy") { 2 } else { 1 };
                for (a, p) in args.iter().zip(params.iter()).take(n_paths) {
                    self.pending.push(Pending::Trait(p.clone(), "AsRef<Path>", a.pos));
                }
                if f == "fs::write" {
                    self.pending.push(Pending::Trait(params[1].clone(), "AsRef<[u8]>", args[1].pos));
                }
                self.native_call(callee, f, Aux::None);
                return Ok(Some(ret));
            }
            "env::var" => {
                self.require("env", "std::env::var", callee.pos)?;
                self.check_args(args, &[Ty::Str], pos, "`env::var`")?;
                self.native_call(callee, "env::var", Aux::None);
                return Ok(Some(Ty::result(Ty::string(), Ty::App(Con::VarError, vec![]))));
            }
            "env::vars" => {
                self.require("env", "std::env::vars", callee.pos)?;
                self.check_args(args, &[], pos, "`env::vars`")?;
                self.native_call(callee, "env::vars", Aux::None);
                return Ok(Some(Ty::iter(Ty::Tuple(vec![Ty::string(), Ty::string()]))));
            }
            "env::args" => {
                self.check_args(args, &[], pos, "`env::args`")?;
                self.native_call(callee, "env::args", Aux::None);
                return Ok(Some(Ty::iter(Ty::string())));
            }
            "io::stdin" | "io::stdout" => {
                self.check_args(args, &[], pos, "this function")?;
                self.native_call(callee, "identity_unit", Aux::None);
                return Ok(Some(Ty::App(if full == "io::stdin" { Con::Stdin } else { Con::Stdout }, vec![])));
            }
            f if self.host_fns.iter().any(|h| h.0 == f) => {
                let i = self.host_fns.iter().position(|h| h.0 == f).unwrap_or(0);
                let (params, ret) = (self.host_fns[i].1.clone(), self.host_fns[i].2.clone());
                self.check_args(args, &params, pos, &format!("`{}`", f))?;
                self.native_call(callee, &format!("host.call:{}", i), Aux::None);
                return Ok(Some(ret));
            }
            f if f.starts_with("hrust_rt::") && self.battery_files.contains(&pos.file) => {
                let (params, ret) = match rt_sig(&f["hrust_rt::".len()..]) {
                    Some(x) => x,
                    None => return Err(Diag::new("H002", format!("cannot find function `{}`", f), callee.pos)),
                };
                self.check_args(args, &params, pos, &format!("`{}`", f))?;
                self.native_call(callee, &format!("rt.{}", &f["hrust_rt::".len()..]), Aux::None);
                return Ok(Some(ret));
            }
            "process::exit" => {
                self.check_args(args, &[Ty::Int(IntTy::I32)], pos, "`process::exit`")?;
                self.native_call(callee, "process::exit", Aux::None);
                return Ok(Some(Ty::Never));
            }
            "Instant::now" | "time::Instant::now" => {
                self.check_args(args, &[], pos, "`Instant::now`")?;
                self.native_call(callee, "Instant::now", Aux::None);
                return Ok(Some(Ty::App(Con::Instant, vec![])));
            }
            "SystemTime::now" | "time::SystemTime::now" => {
                self.check_args(args, &[], pos, "`SystemTime::now`")?;
                self.native_call(callee, "SystemTime::now", Aux::None);
                return Ok(Some(Ty::App(Con::SystemTime, vec![])));
            }
            "thread::spawn" => {
                if args.len() != 1 {
                    return Err(Diag::new("H004", "function takes 1 argument", pos));
                }
                let r = self.fresh();
                let fty = Ty::Fn(vec![], Box::new(r.clone()));
                let t = self.check_expr(&args[0], Some(&fty))?;
                self.unify(&fty, &t, args[0].pos)?;
                self.native_call(callee, "thread::spawn", Aux::None);
                return Ok(Some(Ty::App(Con::JoinHandle, vec![r])));
            }
            "thread::scope" => {
                if args.len() != 1 {
                    return Err(Diag::new("H004", "function takes 1 argument", pos));
                }
                let r = self.fresh();
                let fty = Ty::Fn(vec![Ty::App(Con::Scope, vec![])], Box::new(r.clone()));
                let t = self.check_expr(&args[0], Some(&fty))?;
                self.unify(&fty, &t, args[0].pos)?;
                self.native_call(callee, "thread::scope", Aux::None);
                return Ok(Some(r));
            }
            "thread::sleep" => {
                self.check_args(args, &[Ty::App(Con::Duration, vec![])], pos, "`thread::sleep`")?;
                self.native_call(callee, "thread::sleep", Aux::None);
                return Ok(Some(Ty::unit()));
            }
            "thread::yield_now" => {
                self.check_args(args, &[], pos, "`thread::yield_now`")?;
                self.native_call(callee, "thread::yield_now", Aux::None);
                return Ok(Some(Ty::unit()));
            }
            "mpsc::channel" | "sync::mpsc::channel" | "sync::mpsc::sync_channel" => {
                if args.len() > 1 {
                    return Err(Diag::new("H004", "function takes at most 1 argument", pos));
                }
                if let Some(a) = args.first() {
                    let t = self.check_expr(a, Some(&Ty::usize()))?;
                    self.unify(&Ty::usize(), &t, a.pos)?;
                }
                let el = match p.segs.last().unwrap().generics.first() {
                    Some(g) => self.ty_of(g)?,
                    None => self.fresh(),
                };
                self.native_call(callee, "mpsc::channel", Aux::None);
                return Ok(Some(Ty::Tuple(vec![Ty::App(Con::Sender, vec![el.clone()]), Ty::App(Con::Receiver, vec![el])])));
            }
            "Box::new" => {
                if args.len() != 1 {
                    return Err(Diag::new("H004", "function takes 1 argument", pos));
                }
                let t = self.check_expr(&args[0], expected)?;
                self.native_call(callee, "identity", Aux::None);
                return Ok(Some(strip_top(&t)));
            }
            "Default::default" => {
                let t = match expected {
                    Some(t) => t.clone(),
                    None => self.fresh(),
                };
                self.pending.push(Pending::Default(callee.id, t.clone(), pos));
                return Ok(Some(t));
            }
            "String::from" | "String::from_str" => {
                if args.len() != 1 {
                    return Err(Diag::new("H004", "function takes 1 argument", pos));
                }
                let t = self.check_expr(&args[0], None)?;
                match self.resolve(&t) {
                    Ty::Str | Ty::App(Con::String, _) => self.native_call(callee, "String::from", Aux::None),
                    Ty::Char => self.native_call(callee, "String::from_char", Aux::None),
                    _ => {
                        return Err(Diag::new(
                            "H006",
                            format!("the trait `From<{}>` is not implemented for `String`", self.show(&t)),
                            args[0].pos,
                        ))
                    }
                }
                return Ok(Some(Ty::string()));
            }
            "PathBuf::from" | "OsString::from" => {
                // `From<&T> where T: AsRef<OsStr>`, `From<String>`, `From<OsString>`, ...
                if args.len() != 1 {
                    return Err(Diag::new("H004", "function takes 1 argument", pos));
                }
                let t = self.check_expr(&args[0], None)?;
                self.pending.push(Pending::Trait(t, "AsRef<OsStr>", args[0].pos));
                self.native_call(callee, "identity", Aux::None);
                return Ok(Some(Ty::App(if full == "PathBuf::from" { Con::PathBuf } else { Con::OsString }, vec![])));
            }
            "String::from_utf8" => {
                let t = self.check_expr(&args[0], Some(&Ty::vec(Ty::Int(IntTy::U8))))?;
                self.unify(&Ty::vec(Ty::Int(IntTy::U8)), &t, args[0].pos)?;
                self.native_call(callee, "String::from_utf8", Aux::None);
                return Ok(Some(Ty::result(Ty::string(), Ty::App(Con::Utf8Error, vec![]))));
            }
            "String::from_utf8_lossy" => {
                let t = self.check_expr(&args[0], None)?;
                self.unify(&Ty::App(Con::Slice, vec![Ty::Int(IntTy::U8)]), &t, args[0].pos)?;
                self.native_call(callee, "String::from_utf8_lossy", Aux::None);
                return Ok(Some(Ty::string()));
            }
            "Vec::from"
            | "VecDeque::from"
            | "HashMap::from"
            | "HashSet::from"
            | "BTreeMap::from"
            | "BTreeSet::from"
            | "Vec::from_iter"
            | "HashMap::from_iter"
            | "HashSet::from_iter"
            | "BTreeMap::from_iter"
            | "BTreeSet::from_iter"
            | "VecDeque::from_iter"
            | "String::from_iter" => {
                if args.len() != 1 {
                    return Err(Diag::new("H004", "function takes 1 argument", pos));
                }
                let t = self.check_expr(&args[0], None)?;
                let tr = self.resolve(&t);
                let item = if full.starts_with("Vec::") && matches!(tr, Ty::Str | Ty::App(Con::String, _)) {
                    self.native_call(callee, "Vec::from_str", Aux::None);
                    return Ok(Some(Ty::vec(Ty::Int(IntTy::U8))));
                } else {
                    self.iter_item_ty(&t, false, args[0].pos)?
                };
                let res = match full.split("::").next().unwrap() {
                    "Vec" => Ty::vec(item),
                    "VecDeque" => Ty::App(Con::Deque, vec![item]),
                    "String" => Ty::string(),
                    "HashSet" => Ty::App(Con::HashSet, vec![item]),
                    "BTreeSet" => Ty::App(Con::BTreeSet, vec![item]),
                    c => {
                        let k = self.fresh();
                        let v = self.fresh();
                        self.unify(&Ty::Tuple(vec![k.clone(), v.clone()]), &item, args[0].pos)?;
                        Ty::App(if c == "HashMap" { Con::HashMap } else { Con::BTreeMap }, vec![k, v])
                    }
                };
                self.native_call(callee, "collect", Aux::Ty(res.clone()));
                return Ok(Some(res));
            }
            "char::from" => {
                let t = self.check_expr(&args[0], Some(&Ty::Int(IntTy::U8)))?;
                self.unify(&Ty::Int(IntTy::U8), &t, args[0].pos)?;
                self.native_call(callee, "cast.u8_char", Aux::None);
                return Ok(Some(Ty::Char));
            }
            _ => {}
        }
        // T::from(x) numeric widening, T::default(), from_str_radix
        if let Some(o) = &canon_owner {
            let prim = if let Some(i) = IntTy::from_name(o) {
                Some(Ty::Int(i))
            } else {
                match o.as_str() {
                    "f64" => Some(Ty::Float(FloatTy::F64)),
                    "f32" => Some(Ty::Float(FloatTy::F32)),
                    "bool" => Some(Ty::Bool),
                    "char" => Some(Ty::Char),
                    _ => None,
                }
            };
            if let Some(pt) = prim.clone() {
                if name == "from" && args.len() == 1 {
                    let at = self.check_expr(&args[0], None)?;
                    self.pending.push(Pending::From(callee.id, at.clone(), pt.clone(), pos));
                    return Ok(Some(pt));
                }
                if name == "default" && args.is_empty() {
                    self.t.res.insert(callee.id, Res::Default(pt.clone()));
                    return Ok(Some(pt));
                }
                if name == "from_str_radix" {
                    if let Ty::Int(i) = pt {
                        self.check_args(args, &[Ty::Str, Ty::Int(IntTy::U32)], pos, "from_str_radix")?;
                        self.native_call(callee, "int.from_str_radix", Aux::Int(i));
                        return Ok(Some(Ty::result(pt, Ty::App(Con::ParseIntError, vec![]))));
                    }
                }
            }
            if name == "default" && args.is_empty() {
                let t = match o.as_str() {
                    "String" => Some(Ty::string()),
                    "Vec" => {
                        let x = self.fresh();
                        Some(Ty::vec(x))
                    }
                    "HashMap" | "BTreeMap" => {
                        let k = self.fresh();
                        let v = self.fresh();
                        Some(Ty::App(if o == "HashMap" { Con::HashMap } else { Con::BTreeMap }, vec![k, v]))
                    }
                    "HashSet" | "BTreeSet" => {
                        let k = self.fresh();
                        Some(Ty::App(if o == "HashSet" { Con::HashSet } else { Con::BTreeSet }, vec![k]))
                    }
                    "Option" => {
                        let k = self.fresh();
                        Some(Ty::option(k))
                    }
                    _ => None,
                };
                if let Some(t) = t {
                    if let Some(ex) = expected {
                        self.unify(ex, &t, pos)?;
                    }
                    self.t.res.insert(callee.id, Res::Default(t.clone()));
                    return Ok(Some(t));
                }
            }
            // builtin assoc table
            let o_simple = o.rsplit("::").next().unwrap_or(o).to_string();
            if let Some(si) = self.assoc_sigs.iter().position(|s| s.kind == o_simple && s.name == name) {
                match (o_simple.as_str(), name) {
                    ("File", "open") => self.require("read", "std::fs::File::open", callee.pos)?,
                    ("File", "create") => self.require("write", "std::fs::File::create", callee.pos)?,
                    _ => {}
                }
                let (params, ret) = self.instantiate_sig(si, true, &HashMap::new(), None)?;
                if let Some(ex) = expected {
                    if self.can_unify(ex, &ret) {
                        self.unify(ex, &ret, pos)?;
                    }
                }
                self.check_args(args, &params, pos, &format!("`{}::{}`", o_simple, name))?;
                self.native_call(callee, &format!("{}::{}", o_simple, name), Aux::None);
                return Ok(Some(ret));
            }
            // trait methods implemented for a built-in type: `i64::zero()`
            if let Some(bt) = self.builtin_type_for_ufcs(o) {
                if let Some((target, sk, ps, ret)) = self.resolve_user_method(&bt, name, callee.id, pos, turbofish)? {
                    let res = match target {
                        MethodTarget::User(f) => Res::Fn(f),
                        t => Res::Method { target: t, self_kind: sk.unwrap_or(SelfKind::Value), recv_iter: false },
                    };
                    self.t.res.insert(callee.id, res);
                    self.check_args(args, &ps, pos, &format!("function `{}`", name))?;
                    return Ok(Some(ret));
                }
            }
            // UFCS: Type::method(recv, args..)
            if let Some(recv_t) = self.builtin_type_for_ufcs(o) {
                if !args.is_empty() {
                    if let Some((key, sk, params, ret, _)) = self.lookup_builtin_method(&recv_t, name, pos)? {
                        let at = self.check_expr(&args[0], Some(&recv_t))?;
                        self.unify(&recv_t, &at, args[0].pos)?;
                        self.check_args(&args[1..], &params, pos, &format!("`{}`", name))?;
                        let aux = self.aux_for(&recv_t);
                        self.t
                            .res
                            .insert(callee.id, Res::Method { target: MethodTarget::Native(key, aux), self_kind: sk, recv_iter: false });
                        return Ok(Some(ret));
                    }
                }
            }
            return Err(Diag::new("H002", format!("no function or associated item named `{}` found for `{}`", name, o), callee.pos));
        }
        Ok(None)
    }

    fn check_struct_lit(&mut self, e: &Expr, path: &Path, fields: &[(String, Expr, Pos)], base: Option<&Expr>) -> CResult<Ty> {
        let names = path.names();
        let r = match self.resolve_pat_path(&names, path.pos)? {
            Some(r @ Res::StructCtor(_)) | Some(r @ Res::Variant(VariantRef::Adt(..))) => r,
            _ => return Err(Diag::new("H002", format!("cannot find struct, variant or union type `{}`", names.join("::")), path.pos)),
        };
        let fnames = self.variant_field_names(&r);
        let (owner, ftys) = self.variant_fields(&r, e.pos)?;
        let mut seen = HashSet::new();
        for (n, fe, fpos) in fields {
            let i = match fnames.iter().position(|x| x == n) {
                Some(i) => i,
                None => return Err(Diag::new("H002", format!("struct `{}` has no field named `{}`", names.join("::"), n), *fpos)),
            };
            if !seen.insert(n.clone()) {
                return Err(Diag::new("H011", format!("field `{}` specified more than once", n), *fpos));
            }
            let t = self.check_expr(fe, Some(&ftys[i]))?;
            self.unify(&ftys[i], &t, fe.pos)?;
        }
        match base {
            Some(b) => {
                let bt = self.check_expr(b, Some(&owner))?;
                self.unify(&owner, &bt, b.pos)?;
            }
            None => {
                if let Some(missing) = fnames.iter().find(|n| !seen.contains(*n)) {
                    return Err(Diag::new("H004", format!("missing field `{}` in initializer of `{}`", missing, names.join("::")), e.pos));
                }
            }
        }
        self.t.res.insert(e.id, r);
        Ok(owner)
    }

    // ------------------------------------------------------------ methods

    fn kinds_for(&self, recv: &Ty) -> Vec<(&'static str, HashMap<String, Ty>)> {
        let mut m = HashMap::new();
        let one = |t: &Ty| {
            let mut h = HashMap::new();
            h.insert("T".to_string(), t.clone());
            h
        };
        let two = |a: &str, x: &Ty, b: &str, y: &Ty| {
            let mut h = HashMap::new();
            h.insert(a.to_string(), x.clone());
            h.insert(b.to_string(), y.clone());
            h
        };
        let r = self.resolve(recv);
        match &r {
            Ty::Int(IntTy::U8) => vec![("u8", m.clone()), ("int", m.clone()), ("any", m)],
            Ty::Int(_) => vec![("int", m.clone()), ("any", m)],
            Ty::Float(_) => vec![("float", m.clone()), ("any", m)],
            Ty::Var(_) => match self.var_kind(&r) {
                Some(VarKind::Int) => vec![("int", m.clone()), ("any", m)],
                Some(VarKind::Float) => vec![("float", m.clone()), ("any", m)],
                _ => vec![],
            },
            Ty::Char => vec![("char", m.clone()), ("any", m)],
            Ty::Bool => vec![("bool", m.clone()), ("any", m)],
            Ty::Str => vec![("str", m.clone()), ("any", m)],
            Ty::App(Con::String, _) => vec![("string", m.clone()), ("str", m.clone()), ("any", m)],
            Ty::App(Con::Vec, a) => vec![("vec", one(&a[0])), ("slice", one(&a[0])), ("any", m)],
            Ty::App(Con::Slice, a) => vec![("slice", one(&a[0])), ("any", m)],
            Ty::Array(el, _) => vec![("slice", one(el)), ("any", m)],
            Ty::App(Con::Deque, a) => vec![("deque", one(&a[0])), ("vec", one(&a[0])), ("slice", one(&a[0])), ("any", m)],
            Ty::App(Con::HashMap, a) => vec![("map", two("K", &a[0], "V", &a[1])), ("any", m)],
            Ty::App(Con::BTreeMap, a) => vec![("bmap", two("K", &a[0], "V", &a[1])), ("map", two("K", &a[0], "V", &a[1])), ("any", m)],
            Ty::App(Con::HashSet, a) => vec![("set", one(&a[0])), ("any", m)],
            Ty::App(Con::BTreeSet, a) => vec![("bset", one(&a[0])), ("set", one(&a[0])), ("any", m)],
            Ty::App(Con::Option, a) => vec![("opt", one(&a[0])), ("any", m)],
            Ty::App(Con::Result, a) => vec![("res", two("T", &a[0], "E", &a[1])), ("any", m)],
            Ty::App(Con::Iter, a) => vec![("iter", one(&a[0])), ("any", m)],
            Ty::App(Con::Range, a) | Ty::App(Con::RangeInclusive, a) => vec![("range", one(&a[0])), ("iter", one(&a[0])), ("any", m)],
            Ty::App(Con::Entry, a) => vec![("entry", two("K", &a[0], "V", &a[1]))],
            Ty::App(Con::Ordering, _) => vec![("ordering", m.clone()), ("any", m)],
            Ty::App(Con::Formatter, _) => vec![("fmt", m)],
            Ty::App(Con::Rc, a) => {
                let mut v = vec![("rc", one(&a[0]))];
                v.extend(self.kinds_for(&a[0]));
                v
            }
            Ty::App(Con::Weak, a) => vec![("weak", one(&a[0])), ("any", m)],
            Ty::App(Con::Mutex, a) => vec![("mutex", one(&a[0])), ("any", m)],
            Ty::App(Con::RwLock, a) => vec![("rwlock", one(&a[0])), ("any", m)],
            Ty::App(Con::Atomic, a) => vec![("atomic", one(&a[0])), ("any", m)],
            Ty::App(Con::Sender, a) => vec![("sender", one(&a[0])), ("any", m)],
            Ty::App(Con::Receiver, a) => vec![("receiver", one(&a[0])), ("any", m)],
            Ty::App(Con::JoinHandle, a) => vec![("joinhandle", one(&a[0])), ("any", m)],
            Ty::App(Con::Scope, _) => vec![("scope", m)],
            Ty::App(Con::Duration, _) => vec![("duration", m.clone()), ("any", m)],
            Ty::App(Con::Instant, _) => vec![("instant", m.clone()), ("any", m)],
            Ty::App(Con::SystemTime, _) => vec![("systemtime", m.clone()), ("any", m)],
            Ty::App(Con::Stdin, _) => vec![("stdin", m)],
            Ty::App(Con::Stdout, _) => vec![("stdout", m)],
            Ty::App(Con::Path, _) => vec![("path", m.clone()), ("any", m)],
            Ty::App(Con::PathBuf, _) => vec![("pathbuf", m.clone()), ("path", m.clone()), ("any", m)],
            Ty::App(Con::OsStr, _) => vec![("osstr", m.clone()), ("any", m)],
            Ty::App(Con::OsString, _) => vec![("osstring", m.clone()), ("osstr", m.clone()), ("any", m)],
            Ty::App(Con::CowStr, _) => vec![("cow", m.clone()), ("str", m.clone()), ("any", m)],
            Ty::App(Con::PathDisplay | Con::StripPrefixError, _) => vec![("any", m)],
            Ty::App(Con::File, _) => vec![("file", m)],
            Ty::App(Con::BufReader, _) => vec![("bufreader", m)],
            Ty::App(Con::DirEntry, _) => vec![("direntry", m)],
            Ty::App(Con::Metadata, _) => vec![("metadata", m.clone()), ("any", m)],
            Ty::App(Con::FileType, _) => vec![("filetype", m.clone()), ("any", m)],
            Ty::App(Con::RefCell, a) => vec![("refcell", one(&a[0])), ("any", m)],
            Ty::App(Con::Cell, a) => vec![("cell", one(&a[0])), ("any", m)],
            _ => {
                m.clear();
                vec![("any", m)]
            }
        }
    }

    fn instantiate_sig(&mut self, si: usize, assoc: bool, bindings: &HashMap<String, Ty>, self_ty: Option<&Ty>) -> CResult<(Vec<Ty>, Ty)> {
        let sig = if assoc { &self.assoc_sigs[si] } else { &self.sigs[si] };
        let params_te = sig.params.clone();
        let ret_te = sig.ret.clone();
        let generics = sig.generics.clone();
        let mut env: HashMap<String, Ty> = bindings.clone();
        for g in
            generics.iter().chain(["T", "U", "K", "V", "E", "B", "F", "S", "R"].iter().map(|s| s.to_string()).collect::<Vec<_>>().iter())
        {
            if !env.contains_key(g) {
                let v = self.fresh();
                env.insert(g.clone(), v);
            }
        }
        if let Some(st) = self_ty {
            env.insert("Self".into(), st.clone());
        }
        self.in_builtin_sig = true;
        let r = (|| {
            let mut params = Vec::new();
            for p in &params_te {
                params.push(self.ty_of_env(p, Some(&env))?);
            }
            let ret = match &ret_te {
                Some(r) => self.ty_of_env(r, Some(&env))?,
                None => Ty::unit(),
            };
            Ok((params, ret))
        })();
        self.in_builtin_sig = false;
        r
    }

    /// Methods that touch the file system need its permission (H013), and the
    /// methods of `io::Read` / `Write` / `BufRead` need the trait in scope (as
    /// rustc's E0599).
    fn builtin_method_gate(&self, key: &str, pos: Pos) -> CResult<()> {
        let (kind, name) = key.split_once('.').unwrap_or((key, ""));
        if matches!(kind, "path" | "pathbuf")
            && matches!(name, "exists" | "is_file" | "is_dir" | "is_symlink" | "metadata" | "read_dir" | "canonicalize")
        {
            self.require("read", &format!("Path::{}", name), pos)?;
        }
        let tr = match (kind, name) {
            ("file" | "bufreader", "read" | "read_to_string" | "read_to_end") => "Read",
            ("file", "write" | "write_all" | "flush") => "Write",
            ("bufreader", "read_line" | "lines") => "BufRead",
            _ => return Ok(()),
        };
        let canon = format!("trait:io::{}", tr);
        if !self.imports.values().any(|i| matches!(i, Import::Std(s) if *s == canon)) {
            return Err(Diag::new(
                "H012",
                format!(
                    "no method named `{}` found for struct `{}` in the current scope (add `use std::io::{};`)",
                    name,
                    if kind == "file" { "File" } else { "BufReader" },
                    tr
                ),
                pos,
            ));
        }
        Ok(())
    }

    /// Find a builtin method: (native key, self kind, param types, return type, kind).
    fn lookup_builtin_method(&mut self, recv: &Ty, name: &str, pos: Pos) -> CResult<Option<BuiltinMethod>> {
        let kinds = self.kinds_for(recv);
        for (kind, binds) in kinds {
            if let Some(si) = self.sigs.iter().position(|s| s.kind == kind && s.name == name) {
                let sk = self.sigs[si].self_kind;
                let st = strip_top(&self.resolve(recv));
                let key = format!("{}.{}", kind, name);
                self.builtin_method_gate(&key, pos)?;
                let (params, ret) = self.instantiate_sig(si, false, &binds, Some(&st))?;
                return Ok(Some((key, sk, params, ret, kind)));
            }
        }
        Ok(None)
    }

    #[allow(clippy::too_many_arguments)]
    fn check_method_call(
        &mut self,
        e: &Expr,
        recv: &Expr,
        name: &str,
        name_pos: Pos,
        generics: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
    ) -> CResult<Ty> {
        let rt = self.check_expr(recv, None)?;
        if has_var(&self.zonk(&rt)) {
            self.process_pending(false)?;
        }
        let r = self.resolve(&rt);
        let pos = name_pos;
        if let Ty::Var(_) = r {
            if self.var_kind(&r) == Some(VarKind::General) {
                return Err(Diag::new(
                    "H005",
                    format!("type annotations needed: cannot call method `{}` on a value of unknown type", name),
                    recv.pos,
                ));
            }
        }
        // user methods: inherent, trait impls, trait bounds of generics, `dyn Trait`
        let mut r = r;
        let mut rt = rt;
        let general_var = matches!(r, Ty::Var(_)) && self.var_kind(&r) == Some(VarKind::General);
        if !general_var && !self.builtin_specific(&r, name) {
            let r_user = if name == "clone" { r.clone() } else { self.strip_rc(&r) };
            self.method_expected = expected.cloned();
            let found = self.resolve_user_method(&r_user, name, e.id, pos, generics)?;
            self.method_expected = None;
            if let Some((target, sk, ps, ret)) = found {
                let sk = match sk {
                    Some(k) => k,
                    None => {
                        return Err(Diag::new(
                            "H002",
                            format!("`{}` is an associated function, not a method (call `{}::{}(..)`)", name, self.show(&r), name),
                            pos,
                        ))
                    }
                };
                if sk == SelfKind::RefMut {
                    self.check_place_mut(recv)?;
                }
                if let Some(ex) = expected {
                    if self.can_unify(ex, &ret) {
                        let _ = self.unify_inner(ex, &ret);
                    }
                }
                self.strict_args = matches!(target, MethodTarget::User(_) | MethodTarget::Trait(..) | MethodTarget::Dyn(..));
                self.check_args(args, &ps[1..], e.pos, &format!("method `{}`", name))?;
                self.t.res.insert(e.id, Res::Method { target, self_kind: sk, recv_iter: false });
                return Ok(ret);
            }
        }
        if let Some((a, _)) = self.adt_parts(&r) {
            if name == "clone" && !self.adts[a as usize].derives.contains("Clone") {
                return Err(Diag::new(
                    "H006",
                    format!("no method named `clone` found for `{}` (add #[derive(Clone)])", self.adts[a as usize].name),
                    pos,
                ));
            }
            // a user iterator used with iterator adapters
            if let Some(item) = self.user_iter_item(&r, pos)? {
                if self.sigs.iter().any(|s| s.kind == "iter" && s.name == name)
                    || matches!(name, "collect" | "sum" | "product" | "zip" | "chain" | "flat_map" | "flatten" | "unzip")
                {
                    self.t.coerce.insert(recv.id, Coerce::Iter { src: r.clone() });
                    r = Ty::iter(item);
                    rt = r.clone();
                }
            }
        }
        if let Ty::Param(pid) = r {
            if name == "into_iter" && self.param_iter_item(pid).is_none() {
                if let Some(item) = self.param_into_item(pid) {
                    self.t.coerce.insert(recv.id, Coerce::Iter { src: r.clone() });
                    r = Ty::iter(item);
                    rt = r.clone();
                }
            }
        }
        if let Ty::Param(pid) = r {
            if let Some(item) = self.param_iter_item(pid) {
                if self.sigs.iter().any(|s| s.kind == "iter" && s.name == name)
                    || matches!(name, "collect" | "sum" | "product" | "zip" | "chain" | "flat_map" | "flatten" | "unzip")
                {
                    self.t.coerce.insert(recv.id, Coerce::Iter { src: r.clone() });
                    r = Ty::iter(item);
                    rt = r.clone();
                }
            }
        }
        if let Ty::Param(_) | Ty::Dyn(_) = r {
            if !matches!(
                name,
                "clone"
                    | "to_string"
                    | "eq"
                    | "ne"
                    | "cmp"
                    | "partial_cmp"
                    | "lt"
                    | "le"
                    | "gt"
                    | "ge"
                    | "max"
                    | "min"
                    | "clamp"
                    | "into"
                    | "to_owned"
                    | "hash"
            ) {
                return Err(Diag::new(
                    "H002",
                    format!("no method named `{}` found for type parameter `{}` (missing trait bound?)", name, self.show(&r)),
                    pos,
                ));
            }
            if name == "clone" {
                self.pending.push(Pending::Trait(r.clone(), "Clone", pos));
            }
        }
        let iter_like = |t: &Ty| matches!(t, Ty::App(Con::Iter, _) | Ty::App(Con::Range, _) | Ty::App(Con::RangeInclusive, _));
        let recv_iter = matches!(r, Ty::App(Con::Range, _) | Ty::App(Con::RangeInclusive, _));
        // special methods
        if iter_like(&r) {
            let item = match &r {
                Ty::App(_, a) => a[0].clone(),
                _ => unreachable!(),
            };
            match name {
                "collect" => {
                    let target = if let Some(g) = generics.first() {
                        self.ty_of(g)?
                    } else if let Some(ex) = expected {
                        ex.clone()
                    } else {
                        self.fresh()
                    };
                    self.check_arity(args, 0, pos)?;
                    self.pending.push(Pending::Collect(e.id, item, target.clone(), pos));
                    self.t.res.insert(
                        e.id,
                        Res::Method {
                            target: MethodTarget::Native("collect".into(), Aux::Ty(target.clone())),
                            self_kind: SelfKind::Value,
                            recv_iter,
                        },
                    );
                    return Ok(target);
                }
                "sum" | "product" => {
                    let target = if let Some(g) = generics.first() {
                        self.ty_of(g)?
                    } else if let Some(ex) = expected {
                        ex.clone()
                    } else {
                        self.fresh()
                    };
                    self.check_arity(args, 0, pos)?;
                    self.pending.push(Pending::Sum(e.id, item, target.clone(), name == "sum", pos));
                    self.t.res.insert(
                        e.id,
                        Res::Method {
                            target: MethodTarget::Native(format!("iter.{}", name), Aux::Ty(target.clone())),
                            self_kind: SelfKind::Value,
                            recv_iter,
                        },
                    );
                    return Ok(target);
                }
                "zip" | "chain" => {
                    self.check_arity(args, 1, pos)?;
                    let at = self.check_expr(&args[0], None)?;
                    let other = self.iter_item_of(&args[0], &at, false)?;
                    self.t.res.insert(
                        e.id,
                        Res::Method {
                            target: MethodTarget::Native(format!("iter.{}", name), Aux::None),
                            self_kind: SelfKind::Value,
                            recv_iter,
                        },
                    );
                    if name == "zip" {
                        return Ok(Ty::iter(Ty::Tuple(vec![item, other])));
                    }
                    self.unify(&item, &other, args[0].pos)?;
                    return Ok(Ty::iter(item));
                }
                "flat_map" => {
                    self.check_arity(args, 1, pos)?;
                    let ret = self.fresh();
                    let fty = Ty::Fn(vec![item.clone()], Box::new(ret.clone()));
                    let at = self.check_expr(&args[0], Some(&fty))?;
                    self.unify(&fty, &at, args[0].pos)?;
                    let inner = self.iter_item_ty(&ret, false, args[0].pos)?;
                    self.t.res.insert(
                        e.id,
                        Res::Method {
                            target: MethodTarget::Native("iter.flat_map".into(), Aux::None),
                            self_kind: SelfKind::Value,
                            recv_iter,
                        },
                    );
                    return Ok(Ty::iter(inner));
                }
                "flatten" => {
                    self.check_arity(args, 0, pos)?;
                    let inner = self.iter_item_ty(&item, false, pos)?;
                    self.t.res.insert(
                        e.id,
                        Res::Method {
                            target: MethodTarget::Native("iter.flatten".into(), Aux::None),
                            self_kind: SelfKind::Value,
                            recv_iter,
                        },
                    );
                    return Ok(Ty::iter(inner));
                }
                "unzip" => {
                    self.check_arity(args, 0, pos)?;
                    let a = self.fresh();
                    let b = self.fresh();
                    self.unify(&Ty::Tuple(vec![a.clone(), b.clone()]), &item, pos)?;
                    let res = Ty::Tuple(vec![Ty::vec(a), Ty::vec(b)]);
                    if let Some(ex) = expected {
                        self.unify(ex, &res, pos)?;
                    }
                    self.t.res.insert(
                        e.id,
                        Res::Method { target: MethodTarget::Native("iter.unzip".into(), Aux::None), self_kind: SelfKind::Value, recv_iter },
                    );
                    return Ok(res);
                }
                "max" | "min" if !args.is_empty() => {}
                _ => {}
            }
        }
        match (&r, name) {
            (Ty::Str, "parse") | (Ty::App(Con::String, _), "parse") => {
                self.check_arity(args, 0, pos)?;
                let target = if let Some(g) = generics.first() {
                    self.ty_of(g)?
                } else {
                    match expected.map(|x| self.resolve(x)) {
                        Some(Ty::App(Con::Result, a)) => a[0].clone(),
                        _ => self.fresh(),
                    }
                };
                let err = self.fresh();
                self.pending.push(Pending::Parse(e.id, target.clone(), err.clone(), pos));
                self.t.res.insert(
                    e.id,
                    Res::Method {
                        target: MethodTarget::Native("str.parse".into(), Aux::Ty(target.clone())),
                        self_kind: SelfKind::Ref,
                        recv_iter: false,
                    },
                );
                return Ok(Ty::result(target, err));
            }
            (_, "into") => {
                self.check_arity(args, 0, pos)?;
                let target = match expected {
                    Some(t) => t.clone(),
                    None => self.fresh(),
                };
                self.pending.push(Pending::Into(e.id, rt.clone(), target.clone(), pos));
                return Ok(target);
            }
            (_, "extend")
                if matches!(
                    r,
                    Ty::App(Con::Vec, _)
                        | Ty::App(Con::Deque, _)
                        | Ty::App(Con::HashMap, _)
                        | Ty::App(Con::BTreeMap, _)
                        | Ty::App(Con::HashSet, _)
                        | Ty::App(Con::BTreeSet, _)
                        | Ty::App(Con::String, _)
                ) =>
            {
                self.check_arity(args, 1, pos)?;
                self.check_place_mut(recv)?;
                let el = match &r {
                    Ty::App(Con::HashMap, a) | Ty::App(Con::BTreeMap, a) => Ty::Tuple(vec![a[0].clone(), a[1].clone()]),
                    Ty::App(Con::String, _) => self.fresh(),
                    Ty::App(_, a) => a[0].clone(),
                    _ => unreachable!(),
                };
                let at = self.check_expr(&args[0], None)?;
                let it = self.iter_item_ty(&at, false, args[0].pos)?;
                if let Ty::App(Con::String, _) = r {
                    match self.resolve(&it) {
                        Ty::Char | Ty::Str | Ty::App(Con::String, _) => {}
                        _ => {
                            return Err(Diag::new(
                                "H006",
                                format!("cannot extend `String` with items of type `{}`", self.show(&it)),
                                args[0].pos,
                            ))
                        }
                    }
                } else {
                    self.unify(&el, &it, args[0].pos)?;
                }
                self.t.res.insert(
                    e.id,
                    Res::Method {
                        target: MethodTarget::Native("coll.extend".into(), Aux::Ty(r.clone())),
                        self_kind: SelfKind::RefMut,
                        recv_iter: false,
                    },
                );
                return Ok(Ty::unit());
            }
            (Ty::App(Con::Vec, _), "join") | (Ty::App(Con::Slice, _), "join") | (Ty::Array(_, _), "join") => {
                let el = match &r {
                    Ty::Array(x, _) => (**x).clone(),
                    _ => a_first(&r).unwrap(),
                };
                self.check_arity(args, 1, pos)?;
                let st = self.check_expr(&args[0], None)?;
                match self.resolve(&el) {
                    Ty::Str | Ty::App(Con::String, _) => {
                        self.unify(&Ty::Str, &st, args[0].pos)?;
                        self.t.res.insert(
                            e.id,
                            Res::Method {
                                target: MethodTarget::Native("slice.join".into(), Aux::None),
                                self_kind: SelfKind::Ref,
                                recv_iter: false,
                            },
                        );
                        return Ok(Ty::string());
                    }
                    Ty::App(Con::Vec, inner) | Ty::App(Con::Slice, inner) => {
                        self.t.res.insert(
                            e.id,
                            Res::Method {
                                target: MethodTarget::Native("slice.join_vec".into(), Aux::None),
                                self_kind: SelfKind::Ref,
                                recv_iter: false,
                            },
                        );
                        return Ok(Ty::vec(inner[0].clone()));
                    }
                    _ => return Err(Diag::new("H006", format!("`join` is not available for slices of `{}`", self.show(&el)), pos)),
                }
            }
            (Ty::App(Con::Vec, _), "concat") | (Ty::App(Con::Slice, _), "concat") | (Ty::Array(_, _), "concat") => {
                let el = match &r {
                    Ty::Array(x, _) => (**x).clone(),
                    _ => a_first(&r).unwrap(),
                };
                self.check_arity(args, 0, pos)?;
                match self.resolve(&el) {
                    Ty::Str | Ty::App(Con::String, _) => {
                        self.t.res.insert(
                            e.id,
                            Res::Method {
                                target: MethodTarget::Native("slice.concat".into(), Aux::None),
                                self_kind: SelfKind::Ref,
                                recv_iter: false,
                            },
                        );
                        return Ok(Ty::string());
                    }
                    Ty::App(Con::Vec, inner) | Ty::App(Con::Slice, inner) => {
                        self.t.res.insert(
                            e.id,
                            Res::Method {
                                target: MethodTarget::Native("slice.concat_vec".into(), Aux::None),
                                self_kind: SelfKind::Ref,
                                recv_iter: false,
                            },
                        );
                        return Ok(Ty::vec(inner[0].clone()));
                    }
                    Ty::Array(inner, _) => {
                        self.t.res.insert(
                            e.id,
                            Res::Method {
                                target: MethodTarget::Native("slice.concat_vec".into(), Aux::None),
                                self_kind: SelfKind::Ref,
                                recv_iter: false,
                            },
                        );
                        return Ok(Ty::vec(*inner));
                    }
                    _ => return Err(Diag::new("H006", "`concat` is not available here", pos)),
                }
            }
            (Ty::App(Con::Vec, a), "drain") | (Ty::App(Con::Deque, a), "drain") => {
                self.check_arity(args, 1, pos)?;
                self.check_place_mut(recv)?;
                self.t.borrowing_calls.insert(e.id);
                let at = self.check_expr(&args[0], Some(&Ty::App(Con::Range, vec![Ty::usize()])))?;
                self.unify(&Ty::App(Con::Range, vec![Ty::usize()]), &at, args[0].pos)?;
                self.t.res.insert(
                    e.id,
                    Res::Method {
                        target: MethodTarget::Native("vec.drain".into(), Aux::None),
                        self_kind: SelfKind::RefMut,
                        recv_iter: false,
                    },
                );
                return Ok(Ty::iter(a[0].clone()));
            }
            (Ty::App(Con::String, _), "drain") => {
                self.check_arity(args, 1, pos)?;
                self.check_place_mut(recv)?;
                self.t.borrowing_calls.insert(e.id);
                let at = self.check_expr(&args[0], Some(&Ty::App(Con::Range, vec![Ty::usize()])))?;
                self.unify(&Ty::App(Con::Range, vec![Ty::usize()]), &at, args[0].pos)?;
                self.t.res.insert(
                    e.id,
                    Res::Method {
                        target: MethodTarget::Native("string.drain".into(), Aux::None),
                        self_kind: SelfKind::RefMut,
                        recv_iter: false,
                    },
                );
                return Ok(Ty::iter(Ty::Char));
            }
            (Ty::App(Con::Option, a), "unwrap_or_default") | (Ty::App(Con::Result, a), "unwrap_or_default") => {
                self.check_arity(args, 0, pos)?;
                let t = a[0].clone();
                let key = if matches!(r, Ty::App(Con::Option, _)) { "opt.unwrap_or_default" } else { "res.unwrap_or_default" };
                self.pending.push(Pending::Default(e.id, t.clone(), pos));
                self.t.res.insert(
                    e.id,
                    Res::Method {
                        target: MethodTarget::Native(key.into(), Aux::Ty(t.clone())),
                        self_kind: SelfKind::Value,
                        recv_iter: false,
                    },
                );
                return Ok(t);
            }
            (Ty::App(Con::Option, a), "flatten") => {
                let inner = self.fresh();
                self.unify(&Ty::option(inner.clone()), &a[0], pos)?;
                self.t.res.insert(
                    e.id,
                    Res::Method {
                        target: MethodTarget::Native("opt.flatten".into(), Aux::None),
                        self_kind: SelfKind::Value,
                        recv_iter: false,
                    },
                );
                return Ok(Ty::option(inner));
            }
            (Ty::App(Con::Entry, a), "or_default") => {
                self.pending.push(Pending::Default(e.id, a[1].clone(), pos));
                self.t.res.insert(
                    e.id,
                    Res::Method {
                        target: MethodTarget::Native("entry.or_default".into(), Aux::Ty(a[1].clone())),
                        self_kind: SelfKind::Value,
                        recv_iter: false,
                    },
                );
                return Ok(Ty::Ref(true, Box::new(a[1].clone())));
            }
            (_, "to_string") => {
                self.pending.push(Pending::Trait(rt.clone(), "Display", recv.pos));
                self.check_arity(args, 0, pos)?;
                self.t.res.insert(
                    e.id,
                    Res::Method {
                        target: MethodTarget::Native("any.to_string".into(), Aux::Ty(strip_top(&r))),
                        self_kind: SelfKind::Ref,
                        recv_iter: false,
                    },
                );
                return Ok(Ty::string());
            }
            _ => {}
        }
        if name == "to_owned" && matches!(r, Ty::Str) {
            self.t.res.insert(
                e.id,
                Res::Method { target: MethodTarget::Native("any.clone".into(), Aux::None), self_kind: SelfKind::Ref, recv_iter: false },
            );
            return Ok(Ty::string());
        }
        if (name == "clone" || name == "to_owned" || name == "to_vec") && matches!(r, Ty::App(Con::Slice, _)) && name != "to_vec" {
            let el = a_first(&r).unwrap();
            self.t.res.insert(
                e.id,
                Res::Method { target: MethodTarget::Native("any.clone".into(), Aux::None), self_kind: SelfKind::Ref, recv_iter: false },
            );
            return Ok(Ty::vec(el));
        }
        match self.lookup_builtin_method(&r, name, pos)? {
            Some((key, sk, params, ret, kind)) => {
                // `cloned` / `copied` drop the reference of the item (`Option<&T>` -> `Option<T>`)
                let ret = match (name, &ret) {
                    ("cloned" | "copied", Ty::App(c, a)) if matches!(c, Con::Option | Con::Iter | Con::Result) => {
                        let mut a = a.clone();
                        a[0] = strip_top(&self.resolve_keep_ref(&a[0]));
                        Ty::App(*c, a)
                    }
                    _ => ret,
                };
                if let Some(sig) = self.sigs.iter().find(|s| s.kind == kind && s.name == name) {
                    if sig.ret.as_ref().map(te_borrows).unwrap_or(false) {
                        self.t.borrowing_calls.insert(e.id);
                    }
                }
                if sk == SelfKind::RefMut {
                    self.check_place_mut(recv)?;
                }
                if kind == "any" {
                    match name {
                        "eq" | "ne" => self.pending.push(Pending::Trait(rt.clone(), "PartialEq", pos)),
                        "cmp" | "max" | "min" | "clamp" | "lt" | "le" | "gt" | "ge" | "partial_cmp" => {
                            self.pending.push(Pending::Trait(rt.clone(), "PartialOrd", pos))
                        }
                        _ => {}
                    }
                }
                if let Some(ex) = expected {
                    if self.can_unify(ex, &ret) {
                        let _ = self.unify_inner(ex, &ret);
                    }
                }
                self.check_args(args, &params, e.pos, &format!("method `{}`", name))?;
                if (kind == "bmap" || kind == "bset") && name == "range" && args.len() == 1 {
                    // `RangeBounds<K>`: the bounds have the key type (`s.range(1 << 63..)` on u64 keys)
                    if let (Ty::App(Con::BTreeMap | Con::BTreeSet, ka), Some(at)) =
                        (strip_top(&self.resolve(&r)), self.t.ty.get(&args[0].id).cloned())
                    {
                        if let Ty::App(Con::Range | Con::RangeInclusive, ra) = strip_top(&self.resolve(&at)) {
                            self.unify(&ra[0], &ka[0], args[0].pos)?;
                        }
                    }
                }
                let aux = self.aux_for(&r);
                let recv_iter = kind == "iter" && recv_iter;
                self.t.res.insert(e.id, Res::Method { target: MethodTarget::Native(key, aux), self_kind: sk, recv_iter });
                Ok(ret)
            }
            None => {
                if let Ty::Var(_) = r {
                    return Err(Diag::new("H005", format!("type annotations needed: cannot call method `{}` here", name), recv.pos));
                }
                Err(Diag::new("H002", format!("no method named `{}` found for `{}`", name, self.show(&rt)), pos))
            }
        }
    }

    /// A built-in method of a non-`any` kind exists for this receiver (it wins over trait methods).
    fn builtin_specific(&self, r: &Ty, name: &str) -> bool {
        match r {
            Ty::Adt(_) | Ty::Inst(..) | Ty::Param(_) | Ty::Dyn(_) => false,
            _ => self.kinds_for(r).iter().any(|(k, _)| *k != "any" && self.sigs.iter().any(|s| s.kind == *k && s.name == name)),
        }
    }

    /// User traits reachable from these bounds (with supertraits).
    fn trait_closure(&self, start: &[TraitRef]) -> Vec<TraitId> {
        let mut out: Vec<TraitId> = Vec::new();
        let mut stack: Vec<TraitRef> = start.to_vec();
        while let Some(t) = stack.pop() {
            if let TraitRef::User(id) = t {
                if !out.contains(&id) {
                    out.push(id);
                    stack.extend(self.traits[id as usize].supers.iter().cloned());
                }
            }
        }
        out
    }

    /// Does a bound list imply the std trait `name` (through supertraits too)?
    fn bounds_imply(&self, bounds: &[TraitRef], name: &str) -> bool {
        let mut stack: Vec<TraitRef> = bounds.to_vec();
        let mut seen = Vec::new();
        while let Some(t) = stack.pop() {
            if seen.contains(&t) {
                continue;
            }
            seen.push(t.clone());
            match &t {
                TraitRef::Std(n) => {
                    let ok = n == name
                        || (n == "Ord" && matches!(name, "PartialOrd" | "Eq" | "PartialEq"))
                        || (n == "PartialOrd" && name == "PartialEq")
                        || (n == "Eq" && name == "PartialEq")
                        || (n == "Copy" && name == "Clone")
                        || (n == "Iterator" && name == "IntoIterator");
                    if ok {
                        return true;
                    }
                }
                TraitRef::User(id) => stack.extend(self.traits[*id as usize].supers.iter().cloned()),
            }
        }
        false
    }

    /// Instantiate a function's generic parameters (`fixed` ones given, the rest
    /// fresh, explicit `turbofish` arguments for its own parameters); records the
    /// instance on `node` and the bound obligations. Returns (params, ret, subst).
    fn inst_fn(
        &mut self,
        f: FnId,
        node: NodeId,
        pos: Pos,
        fixed: &[(ParamId, Ty)],
        turbofish: &[TypeExpr],
    ) -> CResult<(Vec<Ty>, Ty, HashMap<ParamId, Ty>)> {
        let fd = self.fns[f as usize].clone();
        let mut m: HashMap<ParamId, Ty> = HashMap::new();
        for g in &fd.generics {
            let t = match fixed.iter().find(|x| x.0 == *g) {
                Some((_, t)) => t.clone(),
                None => self.fresh(),
            };
            m.insert(*g, t);
        }
        if !turbofish.is_empty() {
            let own_n = fd.decl.generics.iter().filter(|g| !g.bounds.iter().any(|b| matches!(b, TypeExpr::Fn(..)))).count();
            let own: Vec<ParamId> = fd.generics[fd.generics.len() - own_n..].to_vec();
            if own.iter().any(|g| self.params[*g as usize].name.starts_with("impl#")) {
                return Err(Diag::new(
                    "H004",
                    "cannot provide explicit generic arguments when `impl Trait` is used in argument position",
                    pos,
                ));
            }
            if own.len() != turbofish.len() {
                return Err(Diag::new(
                    "H004",
                    format!("function takes {} generic arguments but {} were supplied", own.len(), turbofish.len()),
                    pos,
                ));
            }
            for (g, te) in own.iter().zip(turbofish.iter()) {
                let t = self.ty_of(te)?;
                let v = m[g].clone();
                self.unify(&v, &t, te.pos())?;
            }
        }
        for g in &fd.generics {
            for b in self.params[*g as usize].bounds.clone() {
                self.pending.push(Pending::Bound(m[g].clone(), b, pos));
            }
            for b in self.params[*g as usize].bounds.clone() {
                if let TraitRef::User(tid) = b {
                    let n = self.traits[tid as usize].generics.len();
                    let args: Vec<Ty> = (0..n)
                        .filter_map(|k| {
                            self.params[*g as usize].assoc.iter().find(|x| x.0 == format!("#{}#{}", tid, k)).map(|x| subst(&x.1, &m))
                        })
                        .collect();
                    if n > 0 && args.len() == n {
                        self.pending.push(Pending::TraitArgs(m[g].clone(), tid, args, pos));
                    }
                }
            }
            if let Some((_, it)) = self.params[*g as usize].assoc.clone().into_iter().find(|x| x.0 == "Item") {
                let it = subst(&it, &m);
                if self.params[*g as usize].bounds.contains(&TraitRef::Std("IntoIterator".into())) {
                    self.pending.push(Pending::IntoItem(m[g].clone(), it, pos));
                } else {
                    self.pending.push(Pending::IterItem(m[g].clone(), it, pos));
                }
            }
        }
        if !fd.generics.is_empty() {
            let args: Vec<Ty> = fd.generics.iter().map(|g| m[g].clone()).collect();
            let levels = fd
                .generics
                .iter()
                .map(|g| {
                    if fixed.iter().any(|x| x.0 == *g) {
                        return None;
                    }
                    fd.params
                        .iter()
                        .filter_map(|p| {
                            let (mut t, mut k) = (p, 0);
                            while let Ty::Ref(_, x) = t {
                                t = x;
                                k += 1;
                            }
                            (*t == Ty::Param(*g)).then_some(k)
                        })
                        .min()
                })
                .collect();
            self.inst_ref_levels.insert(node, levels);
            self.t.inst.insert(node, args);
            self.node_pos.insert(node, pos);
        }
        let ps = fd.params.iter().map(|t| subst(t, &m)).collect();
        let ret = subst(&fd.ret, &m);
        Ok((ps, ret, m))
    }

    /// Methods defined by the program (inherent, trait impls and defaults, bounds of
    /// a generic receiver, `dyn Trait`) for receiver type `rt`; records the instance
    /// on `node`. Returns (target, self kind, params incl. self, return type).
    #[allow(clippy::type_complexity)]
    fn resolve_user_method(
        &mut self,
        rt: &Ty,
        name: &str,
        node: NodeId,
        pos: Pos,
        turbofish: &[TypeExpr],
    ) -> CResult<Option<(MethodTarget, Option<SelfKind>, Vec<Ty>, Ty)>> {
        let r = self.resolve(rt);
        match &r {
            Ty::Var(_) if self.var_kind(&r) == Some(VarKind::General) => return Ok(None),
            Ty::Param(p) => {
                let bounds = self.params[*p as usize].bounds.clone();
                for tid in self.trait_closure(&bounds) {
                    let tr = self.traits[tid as usize].clone();
                    if let Some(m) = tr.methods.iter().find(|m| m.name == name) {
                        let mut fixed = vec![(tr.self_param, r.clone())];
                        for (k, g) in tr.generics.iter().enumerate() {
                            let key = format!("#{}#{}", tid, k);
                            if let Some((_, t)) = self.params[*p as usize].assoc.iter().find(|x| x.0 == key) {
                                fixed.push((*g, t.clone()));
                            }
                        }
                        let (ps, ret, _) = self.inst_fn(m.fn_id, node, pos, &fixed, turbofish)?;
                        let sk = self.fns[m.fn_id as usize].self_kind;
                        return Ok(Some((MethodTarget::Trait(tid, name.to_string()), sk, ps, ret)));
                    }
                }
                return Ok(None);
            }
            Ty::Dyn(d) => {
                for tid in self.trait_closure(&[TraitRef::User(*d)]) {
                    let tr = self.traits[tid as usize].clone();
                    if let Some(m) = tr.methods.iter().find(|m| m.name == name) {
                        let fd = &self.fns[m.fn_id as usize];
                        if fd.generics.len() > 1 || fd.self_kind.is_none() || fd.self_kind == Some(SelfKind::Value) {
                            return Err(Diag::new(
                                "H010",
                                format!("method `{}` cannot be called on `dyn {}` (generic, static or by-value `self`)", name, tr.name),
                                pos,
                            ));
                        }
                        let (ps, ret, _) = self.inst_fn(m.fn_id, node, pos, &[(tr.self_param, r.clone())], &[])?;
                        let sk = self.fns[m.fn_id as usize].self_kind;
                        return Ok(Some((MethodTarget::Dyn(tid, name.to_string()), sk, ps, ret)));
                    }
                }
                return Ok(None);
            }
            _ => {}
        }
        // inherent methods
        if let Some((a, _)) = self.adt_parts(&r) {
            if let Some(&f) = self.adts[a as usize].methods.get(name) {
                let (ps, ret, m) = self.inst_fn(f, node, pos, &[], turbofish)?;
                if let Some(st) = self.fns[f as usize].self_ty.clone() {
                    let st = subst(&st, &m);
                    self.unify(&st, &r, pos)?;
                }
                return Ok(Some((MethodTarget::User(f), self.fns[f as usize].self_kind, ps, ret)));
            }
        }
        // trait impls (and default methods); with several impls of a generic trait
        // for the type, the first pass picks one whose result fits the expected type
        let expected = self.method_expected.take();
        let order = self.probe_order(rt, name);
        for pass in 0..2 {
            for &ii in &order {
                let (tr, fid, is_default) = {
                    let im = &self.impls[ii];
                    let tr = match &im.trait_ {
                        Some(t) => t.clone(),
                        None => continue,
                    };
                    match im.methods.get(name) {
                        Some(&f) => (tr, f, false),
                        None => match &tr {
                            TraitRef::User(tid) => {
                                match self.traits[*tid as usize].methods.iter().find(|m| m.name == name && m.has_default) {
                                    Some(m) => (tr.clone(), m.fn_id, true),
                                    None => continue,
                                }
                            }
                            _ => continue,
                        },
                    }
                };
                let im = self.impls[ii].clone();
                let mi: HashMap<ParamId, Ty> = im.generics.iter().map(|g| (*g, self.fresh())).collect();
                let st = subst(&im.self_ty, &mi);
                if !self.can_unify(&st, &r) || (matches!(self.resolve(&st), Ty::Var(_)) && !self.impl_bounds_hold(&im, &mi, &r)) {
                    continue;
                }
                if let (0, Some(ex)) = (pass, &expected) {
                    let mut m = mi.clone();
                    if let TraitRef::User(tid) = &tr {
                        let td = &self.traits[*tid as usize];
                        m.insert(td.self_param, strip_top(&r));
                        for (g, a) in td.generics.iter().zip(im.trait_args.iter()) {
                            m.insert(*g, subst(a, &mi));
                        }
                    }
                    let ret_c = subst(&self.fns[fid as usize].ret, &m);
                    if !self.can_unify(&ret_c, ex) {
                        continue;
                    }
                }
                self.unify(&st, &r, pos)?;
                let (ps, ret, _) = if is_default {
                    let (sp, tgens) = match &tr {
                        TraitRef::User(tid) => (self.traits[*tid as usize].self_param, self.traits[*tid as usize].generics.clone()),
                        _ => unreachable!(),
                    };
                    let mut fixed = vec![(sp, strip_top(&r))];
                    for (g, a) in tgens.iter().zip(im.trait_args.iter()) {
                        fixed.push((*g, subst(a, &mi)));
                    }
                    self.inst_fn(fid, node, pos, &fixed, turbofish)?
                } else {
                    let fixed: Vec<(ParamId, Ty)> = mi.iter().map(|(k, v)| (*k, v.clone())).collect();
                    for g in &im.generics {
                        for b in self.params[*g as usize].bounds.clone() {
                            self.pending.push(Pending::Bound(mi[g].clone(), b, pos));
                        }
                    }
                    self.inst_fn(fid, node, pos, &fixed, turbofish)?
                };
                return Ok(Some((MethodTarget::User(fid), self.fns[fid as usize].self_kind, ps, ret)));
            }
            if expected.is_none() {
                break;
            }
        }
        Ok(None)
    }

    /// Impls in the order rustc's method probe meets them for receiver type
    /// `rt`: by dereference steps of the receiver, at each step a method whose
    /// `self` takes the type as it is, then one taking a reference to it. Only
    /// `impl Tr for &X` next to `impl Tr for X` makes the order matter (the
    /// impls see types without references); otherwise declaration order.
    fn probe_order(&self, rt: &Ty, name: &str) -> Vec<usize> {
        let all: Vec<usize> = (0..self.impls.len()).collect();
        if !self.impls.iter().any(|im| im.self_ref.is_some()) {
            return all;
        }
        let mut depth = 0i32;
        let mut t = self.zonk(rt);
        while let Ty::Ref(_, x) = t {
            depth += 1;
            t = *x;
        }
        let rank = |ii: &usize| {
            let im = &self.impls[*ii];
            let f = match (im.methods.get(name), &im.trait_) {
                (Some(&f), _) => f,
                (None, Some(TraitRef::User(tid))) => match self.traits[*tid as usize].methods.iter().find(|m| m.name == name) {
                    Some(m) => m.fn_id,
                    None => return (i32::MAX, 0),
                },
                _ => return (i32::MAX, 0),
            };
            let by_ref = matches!(self.fns[f as usize].self_kind, Some(SelfKind::Ref | SelfKind::RefMut));
            let p = im.self_ref.is_some() as i32 + by_ref as i32;
            if p <= depth {
                (depth - p, 0)
            } else if p == depth + 1 {
                (0, 1)
            } else {
                (i32::MAX, 0)
            }
        };
        let mut order = all;
        order.sort_by_key(rank);
        order
    }

    /// `Tr::f(recv)` where `Self` is `&X` and the program has `impl Tr for &X`:
    /// that impl's method (rustc), not the one of `impl Tr for X` that the
    /// method lookup (which sees through references) finds.
    fn ref_impl_method(&self, tr: &str, name: &str, recv: &Ty, sk: Option<SelfKind>, target: MethodTarget) -> MethodTarget {
        let tid = match self.trait_by_name.get(tr) {
            Some(t) => *t,
            None => return target,
        };
        let recv = self.zonk(recv);
        let self_ty = match (sk, &recv) {
            (Some(SelfKind::Ref | SelfKind::RefMut), Ty::Ref(_, inner)) => (**inner).clone(),
            (Some(SelfKind::Ref | SelfKind::RefMut), _) => return target,
            _ => recv.clone(),
        };
        let (m, x) = match &self_ty {
            Ty::Ref(m, x) => (*m, strip_all(x)),
            _ => return target,
        };
        for im in &self.impls {
            if im.trait_ == Some(TraitRef::User(tid)) && im.self_ref == Some(m) && im.generics.is_empty() && strip_all(&im.self_ty) == x {
                if let Some(f) = im.methods.get(name) {
                    return MethodTarget::User(*f);
                }
            }
        }
        target
    }

    /// Overlapping impls of one trait (E0119, every pair like rustc): the
    /// headers unify and the bounds of both impls may hold for the unified
    /// types. A bound can be ruled out only as rustc does it: a local trait
    /// with no matching impl, or a std trait on a local type that lacks it;
    /// a std trait on a std type may gain an impl upstream, so it may hold.
    fn coherence_errors(&self) -> Vec<(usize, Diag)> {
        let mut errs = Vec::new();
        for j in 0..self.impls.len() {
            for i in 0..j {
                let (a, b) = (&self.impls[i], &self.impls[j]);
                let tr = match (&a.trait_, &b.trait_) {
                    (Some(x), Some(y)) if x == y => x,
                    _ => continue,
                };
                // `Box<T>` (seen as `T`) meets an unboxed self type only in a blanket impl
                if a.boxed != b.boxed && !matches!(if a.boxed { &b.self_ty } else { &a.self_ty }, Ty::Param(_)) {
                    continue;
                }
                let mut m = HashMap::new();
                if a.header_args.len() != b.header_args.len()
                    || !unify_params(&a.self_ty, &b.self_ty, &mut m)
                    || !a.header_args.iter().zip(b.header_args.iter()).all(|(x, y)| unify_params(x, y, &mut m))
                {
                    continue;
                }
                let holds = |g: &ParamId| match m.get(g) {
                    // a type parameter is `Sized`
                    Some(Ty::Str | Ty::App(Con::Slice, _)) => false,
                    Some(t) => {
                        let t = subst_deep(t, &m);
                        self.params[*g as usize].bounds.iter().all(|bd| self.bound_may_hold(&t, bd))
                    }
                    None => true,
                };
                if !(a.generics.iter().all(holds) && b.generics.iter().all(holds)) {
                    continue;
                }
                let mut name = match tr {
                    TraitRef::User(t) => self.traits[*t as usize].name.clone(),
                    // rustc trims a std path unless the name is ambiguous (`std::path::Display`)
                    TraitRef::Std(n) if n == "Display" => "std::fmt::Display".to_string(),
                    TraitRef::Std(n) => n.clone(),
                };
                // rustc elides a defaulted `Rhs = Self`
                let default_rhs = matches!(tr, TraitRef::Std(n) if op_method(n).is_some()) && b.header_args == [b.self_ty.clone()];
                if !b.header_args.is_empty() && !default_rhs {
                    let args: Vec<String> = b.header_args.iter().map(|x| self.show_holes(&subst_deep(x, &m))).collect();
                    name = format!("{}<{}>", name, args.join(", "));
                }
                let t = subst_deep(&b.self_ty, &m);
                let msg = match t {
                    Ty::Param(_) => format!("conflicting implementations of trait `{}`", name),
                    _ => format!("conflicting implementations of trait `{}` for type `{}`", name, self.show_holes(&t)),
                };
                errs.push((j, Diag::new("H011", msg, b.pos)));
                break;
            }
        }
        errs
    }

    /// Coherence errors in rustc's order: trait by trait (in the order of their
    /// first impl), the orphan errors of impls that overlap a std impl (rustc
    /// meets them while checking that overlap), the conflicts between the
    /// program's impls, the other orphan errors; then inherent impls on std types.
    fn coherence_and_orphan_errors(&self) -> Vec<Diag> {
        let overlaps = self.coherence_errors();
        let mut traits: Vec<&TraitRef> = Vec::new();
        for im in &self.impls {
            if let Some(t) = &im.trait_ {
                if !traits.contains(&t) {
                    traits.push(t);
                }
            }
        }
        let of = |i: usize, t: &TraitRef| self.impls[i].trait_.as_ref() == Some(t);
        let mut errs = Vec::new();
        for t in traits {
            errs.extend(self.orphan_errs.iter().filter(|(i, early, _)| *early && of(*i, t)).map(|x| x.2.clone()));
            for (j, d) in &overlaps {
                // rustc does not report the overlap of an orphan impl with a std impl
                if of(*j, t) && !self.orphan_errs.iter().any(|(i, early, _)| i == j && *early) {
                    errs.push(d.clone());
                }
            }
            errs.extend(self.orphan_errs.iter().filter(|(i, early, _)| !*early && of(*i, t)).map(|x| x.2.clone()));
        }
        errs.extend(self.inherent_errs.iter().cloned());
        errs
    }

    /// The orphan rule (RFC 2451) for an impl of a std trait: among the self
    /// type and the trait's arguments, in order, the first type that is not
    /// foreign must be a program type; `&T`, `&mut T` and `Box<T>` are
    /// fundamental (looked through). E0117 when there is none, E0210 when a
    /// type parameter comes first.
    fn orphan_error(&self, im: &ImplDecl, gs: &[ParamId], self_ty: &Ty, header_args: &[Ty]) -> Option<Diag> {
        fn peel(t: &Ty) -> &Ty {
            match t {
                Ty::Ref(_, x) => peel(x),
                _ => t,
            }
        }
        let is_local = |t: &Ty| matches!(t, Ty::Adt(_) | Ty::Inst(..) | Ty::Dyn(_));
        let mut inputs = vec![self_ty];
        inputs.extend(header_args.iter());
        for (k, t) in inputs.iter().enumerate() {
            let t = peel(t);
            if is_local(t) {
                return None;
            }
            if let Ty::Param(p) = t {
                if !gs.contains(p) {
                    continue;
                }
                let name = self.params[*p as usize].name.clone();
                let pos = im.generics.iter().find(|g| g.name == name).map(|g| g.pos).unwrap_or(im.pos);
                let later = inputs[k + 1..].iter().map(|x| peel(x)).find(|x| is_local(x));
                let msg = match later {
                    Some(l) => format!(
                        "type parameter `{}` must be covered by another type when it appears before the first local type (`{}`)",
                        name,
                        self.show_holes(l)
                    ),
                    None => {
                        format!("type parameter `{}` must be used as an argument to some local type (e.g., `MyStruct<{}>`)", name, name)
                    }
                };
                return Some(Diag::new("H016", msg, pos));
            }
        }
        let what = match &im.ty {
            TypeExpr::Path(_) if matches!(self_ty, Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Char) && !is_box(&im.ty) => "primitive types",
            TypeExpr::Path(_) if is_box(&im.ty) || !matches!(self_ty, Ty::Str) => "types defined outside of the crate",
            _ => "arbitrary types",
        };
        Some(Diag::new("H016", format!("only traits defined in the current crate can be implemented for {}", what), im.pos))
    }

    /// An inherent impl on a type the program does not define (E0116; E0390 for
    /// primitive types, tuples, arrays and references).
    fn inherent_error(&self, im: &ImplDecl, self_ty: &Ty) -> Option<Diag> {
        let primitive = "cannot define inherent `impl` for primitive types";
        let msg = match &im.ty {
            TypeExpr::Path(_) if is_box(&im.ty) => {
                "cannot define inherent `impl` for a type outside of the crate where the type is defined"
            }
            TypeExpr::Path(_) => match self_ty {
                Ty::Adt(_) | Ty::Inst(..) | Ty::Dyn(_) | Ty::Param(_) | Ty::Fn(..) => return None,
                Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Char | Ty::Str => primitive,
                _ => "cannot define inherent `impl` for a type outside of the crate where the type is defined",
            },
            TypeExpr::Ref(..) | TypeExpr::Tuple(..) | TypeExpr::Array(..) | TypeExpr::Slice(..) => primitive,
            _ => return None,
        };
        Some(Diag::new("H016", msg, im.pos))
    }

    /// Does an impl of std trait `tr` overlap a generic impl of std (modelled
    /// for the traits hrust lets a program implement)? rustc meets the orphan
    /// error of such an impl first; an overlap with a non-generic std impl
    /// (`Display for str`, `Add for i64`) does not change its order.
    fn overlaps_std_impl(&self, tr: &str, self_ty: &Ty, boxed: bool, header_args: &[Ty]) -> bool {
        let unifies = |a: &Ty, b: &Ty| unify_params(a, b, &mut HashMap::new());
        if boxed {
            // `From<T> for Box<T>`, `Display`, `Default` and `Iterator` for `Box<T>`
            return match tr {
                "From" => unifies(&header_args[0], self_ty),
                "Display" | "Default" | "Iterator" => true,
                _ => false,
            };
        }
        if let Ty::Param(_) = self_ty {
            return true;
        }
        match tr {
            // `impl<T> From<T> for T` and `From<T>` for the std wrappers of `T`
            "From" => {
                let a = &header_args[0];
                unifies(a, self_ty)
                    || matches!(self_ty, Ty::App(Con::Option | Con::Rc | Con::Cell | Con::RefCell | Con::Mutex | Con::RwLock, x) if unifies(a, &x[0]))
            }
            "Display" => matches!(self_ty, Ty::Ref(..) | Ty::App(Con::Rc, _)),
            "Default" => !matches!(self_ty, Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Char | Ty::Str | Ty::App(Con::String, _)),
            "Iterator" => matches!(self_ty, Ty::Ref(true, _) | Ty::App(Con::Range | Con::RangeInclusive | Con::Iter, _)),
            _ => false,
        }
    }

    /// Can `t: bd` hold for some choice of the generic parameters left in `t`?
    fn bound_may_hold(&self, t: &Ty, bd: &TraitRef) -> bool {
        if let Ty::Param(_) = t {
            return true;
        }
        if !has_param(t) {
            return match bd {
                TraitRef::User(_) => self.satisfies(t, bd),
                TraitRef::Std(_) => self.satisfies(t, bd) || !is_local_ty(t),
            };
        }
        match bd {
            TraitRef::User(_) => self.impls.iter().any(|im| {
                let mut m = HashMap::new();
                im.trait_.as_ref() == Some(bd) && unify_params(&im.self_ty, t, &mut m)
            }),
            // std traits on types with parameters: derives and upstream impls are not modelled
            TraitRef::Std(_) => true,
        }
    }

    /// A type for a diagnostic, generic parameters shown as `_` (rustc's overlap notes).
    fn show_holes(&self, t: &Ty) -> String {
        let names = |id: u32| self.adt_name(id);
        let other = |k: char, id: u32| match k {
            'p' => "_".to_string(),
            _ => self.traits.get(id as usize).map(|t| t.name.clone()).unwrap_or_default(),
        };
        TyDisplay { ty: t, adt_names: &names, other_names: &other }.to_string()
    }

    /// For a blanket impl (`impl<T: Bound> Tr for T`): do the bounds hold for `t`?
    fn impl_bounds_hold(&self, im: &ImplDef, _mi: &HashMap<ParamId, Ty>, t: &Ty) -> bool {
        let z = match self.var_kind(t) {
            Some(VarKind::Int) => Ty::Int(IntTy::I32),
            Some(VarKind::Float) => Ty::Float(FloatTy::F64),
            _ => strip_all(&self.zonk(t)),
        };
        if has_var(&z) {
            return false;
        }
        match self.resolve(&im.self_ty) {
            Ty::Param(p) => self.params[p as usize].bounds.iter().all(|b| self.satisfies(&z, b)),
            _ => true,
        }
    }

    /// Item type of a user type implementing `Iterator`.
    fn user_iter_item(&mut self, t: &Ty, pos: Pos) -> CResult<Option<Ty>> {
        let r = self.resolve(t);
        if self.adt_parts(&r).is_none() {
            return Ok(None);
        }
        for ii in 0..self.impls.len() {
            if self.impls[ii].trait_ != Some(TraitRef::Std("Iterator".into())) {
                continue;
            }
            let im = self.impls[ii].clone();
            let mi: HashMap<ParamId, Ty> = im.generics.iter().map(|g| (*g, self.fresh())).collect();
            let st = subst(&im.self_ty, &mi);
            if !self.can_unify(&st, &r) {
                continue;
            }
            self.unify(&st, &r, pos)?;
            let item = im.assoc.iter().find(|x| x.0 == "Item").map(|x| subst(&x.1, &mi)).unwrap_or_else(Ty::unit);
            return Ok(Some(item));
        }
        Ok(None)
    }

    /// Item type when iterating over expression `e` of type `t` (user iterators are converted).
    /// Item type of a generic parameter bounded by `Iterator`.
    fn param_iter_item(&mut self, p: ParamId) -> Option<Ty> {
        if !self.bounds_imply(&self.params[p as usize].bounds, "Iterator") {
            return None;
        }
        match self.params[p as usize].assoc.iter().find(|x| x.0 == "Item") {
            Some((_, t)) => Some(t.clone()),
            None => Some(self.fresh()),
        }
    }

    /// Item type of a generic parameter bounded by `IntoIterator` (or `Iterator`).
    fn param_into_item(&mut self, p: ParamId) -> Option<Ty> {
        if !self.bounds_imply(&self.params[p as usize].bounds, "IntoIterator") {
            return None;
        }
        match self.params[p as usize].assoc.iter().find(|x| x.0 == "Item") {
            Some((_, t)) => Some(t.clone()),
            None => Some(self.fresh()),
        }
    }

    fn iter_item_of(&mut self, e: &Expr, t: &Ty, by_mut_ref: bool) -> CResult<Ty> {
        if let Ty::Param(p) = self.resolve(t) {
            if let Some(item) = self.param_into_item(p) {
                self.t.coerce.insert(e.id, Coerce::Iter { src: Ty::Param(p) });
                return Ok(item);
            }
        }
        if let Some(item) = self.user_iter_item(t, e.pos)? {
            let src = self.resolve(t);
            self.t.coerce.insert(e.id, Coerce::Iter { src });
            return Ok(item);
        }
        self.iter_item_ty(t, by_mut_ref, e.pos)
    }

    /// Does concrete (or generic) type `t` implement trait `tr`?
    fn satisfies(&self, t: &Ty, tr: &TraitRef) -> bool {
        match tr {
            TraitRef::Std(n) => match n.as_str() {
                "Copy" => self.is_copy_ty(t),
                "DisplayImpl" | "DefaultImpl" => {
                    let real = TraitRef::Std(n.trim_end_matches("Impl").to_string());
                    match find_impl(&self.impls, &real, t) {
                        Some((ii, args)) => {
                            let im = &self.impls[ii as usize];
                            im.generics
                                .iter()
                                .zip(args.iter())
                                .all(|(g, a)| self.params[*g as usize].bounds.iter().all(|b| self.satisfies(a, b)))
                        }
                        None => false,
                    }
                }
                "Clone" | "Eq" | "Ord" | "Hash" => match t {
                    Ty::Param(p) => self.bounds_imply(&self.params[*p as usize].bounds, n),
                    Ty::Dyn(_) => false,
                    _ => self.derives_all(t, n),
                },
                "Iterator" => match t {
                    Ty::Param(p) => self.bounds_imply(&self.params[*p as usize].bounds, n),
                    Ty::App(Con::Iter, _) | Ty::App(Con::Range, _) | Ty::App(Con::RangeInclusive, _) => true,
                    _ => find_impl(&self.impls, tr, t).is_some(),
                },
                "IntoIterator" => match t {
                    Ty::Param(p) => self.bounds_imply(&self.params[*p as usize].bounds, n),
                    Ty::Ref(_, i) => !matches!(**i, Ty::App(Con::Iter, _)) && self.satisfies(i, tr),
                    Ty::Array(..) => true,
                    Ty::App(
                        Con::Iter
                        | Con::Range
                        | Con::RangeInclusive
                        | Con::Vec
                        | Con::Slice
                        | Con::Deque
                        | Con::HashMap
                        | Con::HashSet
                        | Con::BTreeMap
                        | Con::BTreeSet
                        | Con::Option
                        | Con::Result
                        | Con::Receiver,
                        _,
                    ) => true,
                    _ => find_impl(&self.impls, &TraitRef::Std("Iterator".into()), t).is_some(),
                },
                _ => self.has_trait(t, n).is_ok(),
            },
            TraitRef::User(id) => match t {
                Ty::Param(p) => self.trait_closure(&self.params[*p as usize].bounds).contains(id),
                Ty::Dyn(d) => self.trait_closure(&[TraitRef::User(*d)]).contains(id),
                _ => match find_impl(&self.impls, tr, t) {
                    Some((ii, args)) => {
                        let im = &self.impls[ii as usize];
                        im.generics
                            .iter()
                            .zip(args.iter())
                            .all(|(g, a)| self.params[*g as usize].bounds.iter().all(|b| self.satisfies(a, b)))
                    }
                    None => false,
                },
            },
        }
    }

    fn is_copy_ty(&self, t: &Ty) -> bool {
        match t {
            Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Char | Ty::Never | Ty::Ref(false, _) | Ty::Str | Ty::Fn(..) => true,
            Ty::Tuple(ts) => ts.iter().all(|x| self.is_copy_ty(x)),
            Ty::Array(e, _) => self.is_copy_ty(e),
            Ty::Adt(_) | Ty::Inst(..) => self.derives_all(t, "Copy"),
            Ty::App(Con::Option, a) => self.is_copy_ty(&a[0]),
            Ty::App(Con::Ordering, _) => true,
            Ty::App(Con::Duration | Con::Instant | Con::SystemTime, _) => true,
            // unsized (only behind `&`, like `str`) or `Copy` in std
            Ty::App(Con::Path | Con::OsStr | Con::FileType, _) => true,
            Ty::Param(p) => self.bounds_imply(&self.params[*p as usize].bounds, "Copy"),
            _ => false,
        }
    }

    /// Operator overloading: find `impl Tr<Rhs> for Lhs` (method `op_method(tr)`)
    /// for the operand types, record it on node `e` and return the method's result.
    fn op_impl(&mut self, e: &Expr, tr: &str, lt: &Ty, rt: Option<&Ty>) -> CResult<Option<Ty>> {
        let method = match op_method(tr) {
            Some(m) => m,
            None => return Ok(None),
        };
        let l = self.resolve(lt);
        if matches!(l, Ty::Var(_)) && self.var_kind(&l) == Some(VarKind::General) {
            return Ok(None);
        }
        for ii in 0..self.impls.len() {
            if self.impls[ii].trait_ != Some(TraitRef::Std(tr.to_string())) {
                continue;
            }
            let f = match self.impls[ii].methods.get(method) {
                Some(&f) => f,
                None => continue,
            };
            let im = self.impls[ii].clone();
            let mi: HashMap<ParamId, Ty> = im.generics.iter().map(|g| (*g, self.fresh())).collect();
            let st = subst(&im.self_ty, &mi);
            if !self.can_unify(&st, &l) {
                continue;
            }
            let ps: Vec<Ty> = self.fns[f as usize].params.iter().map(|t| subst(t, &mi)).collect();
            if let (Some(rt), Some(p1)) = (rt, ps.get(1)) {
                if !self.can_unify(p1, rt) {
                    continue;
                }
            }
            self.unify(&st, &l, e.pos)?;
            let fixed: Vec<(ParamId, Ty)> = mi.into_iter().collect();
            let (ps, ret, _) = self.inst_fn(f, e.id, e.pos, &fixed, &[])?;
            if let (Some(rt), Some(p1)) = (rt, ps.get(1)) {
                self.unify(p1, rt, e.pos)?;
            }
            let sk = self.fns[f as usize].self_kind.unwrap_or(SelfKind::Value);
            self.t.res.insert(e.id, Res::Method { target: MethodTarget::User(f), self_kind: sk, recv_iter: false });
            return Ok(Some(ret));
        }
        Ok(None)
    }

    fn check_arity(&self, args: &[Expr], n: usize, pos: Pos) -> CResult<()> {
        if args.len() != n {
            return Err(Diag::new(
                "H004",
                format!("method takes {} argument{} but {} were supplied", n, if n == 1 { "" } else { "s" }, args.len()),
                pos,
            ));
        }
        Ok(())
    }

    // ------------------------------------------------------------ macros

    fn check_fmt_args(&mut self, f: &FormatArgs) -> CResult<()> {
        let mut tys = Vec::new();
        for a in &f.args {
            tys.push(self.check_expr(a, None)?);
        }
        for p in &f.pieces {
            if let Piece::Arg(i, spec) = p {
                let t = tys[*i].clone();
                let tr = match spec.kind {
                    FmtKind::Display => "Display",
                    FmtKind::Debug => "Debug",
                    FmtKind::LowerHex | FmtKind::UpperHex | FmtKind::Octal | FmtKind::Binary => "Hex",
                    FmtKind::LowerExp | FmtKind::UpperExp => "Exp",
                };
                self.pending.push(Pending::Trait(t, tr, f.args[*i].pos));
                for c in [spec.width, spec.prec].iter().flatten() {
                    if let Count::Arg(k) = c {
                        let ct = tys[*k].clone();
                        self.unify(&Ty::usize(), &ct, f.args[*k].pos)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn check_macro(&mut self, e: &Expr, m: &MacroCall, expected: Option<&Ty>) -> CResult<Ty> {
        match m {
            MacroCall::Fmt { name, fmt } => {
                if let Some(f) = fmt {
                    self.check_fmt_args(f)?;
                }
                Ok(match name.as_str() {
                    "format" => Ty::string(),
                    "panic" | "unreachable" | "todo" | "unimplemented" => Ty::Never,
                    _ => Ty::unit(),
                })
            }
            MacroCall::Write { target, fmt, .. } => {
                let t = self.check_expr(target, None)?;
                match self.resolve(&t) {
                    Ty::App(Con::Formatter, _) => {}
                    Ty::App(Con::String, _) => {
                        if !self.imports.values().any(|i| matches!(i, Import::Std(s) if s == "fmt::Write")) {
                            return Err(Diag::new("H012", "cannot write into `String`: add `use std::fmt::Write;`", target.pos));
                        }
                        self.check_place_mut(target)?;
                    }
                    Ty::App(Con::File, _) => {
                        if !self.imports.values().any(|i| matches!(i, Import::Std(s) if s == "trait:io::Write")) {
                            return Err(Diag::new("H012", "cannot write into `File`: add `use std::io::Write;`", target.pos));
                        }
                        if !matches!(self.resolve_keep_ref(&t), Ty::Ref(true, _)) {
                            self.check_place_mut(target)?;
                        }
                        if let Some(f) = fmt {
                            self.check_fmt_args(f)?;
                        }
                        return Ok(Ty::result(Ty::unit(), Ty::App(Con::IoError, vec![])));
                    }
                    _ => {
                        return Err(Diag::new(
                            "H006",
                            format!("cannot write into `{}` (only `fmt::Formatter`, `String` and `File`)", self.show(&t)),
                            target.pos,
                        ))
                    }
                }
                if let Some(f) = fmt {
                    self.check_fmt_args(f)?;
                }
                Ok(Ty::result(Ty::unit(), Ty::App(Con::FmtError, vec![])))
            }
            MacroCall::Vec(es) => {
                let el = match expected.map(|t| self.resolve(t)) {
                    Some(Ty::App(Con::Vec, a)) => a[0].clone(),
                    _ => self.fresh(),
                };
                for x in es {
                    let t = self.check_expr(x, Some(&el))?;
                    self.unify(&el, &t, x.pos)?;
                }
                Ok(Ty::vec(el))
            }
            MacroCall::VecRepeat(x, n) => {
                let el = match expected.map(|t| self.resolve(t)) {
                    Some(Ty::App(Con::Vec, a)) => a[0].clone(),
                    _ => self.fresh(),
                };
                let t = self.check_expr(x, Some(&el))?;
                self.unify(&el, &t, x.pos)?;
                let nt = self.check_expr(n, Some(&Ty::usize()))?;
                self.unify(&Ty::usize(), &nt, n.pos)?;
                Ok(Ty::vec(el))
            }
            MacroCall::Assert { cond, fmt, .. } => {
                let t = self.check_expr(cond, Some(&Ty::Bool))?;
                self.unify(&Ty::Bool, &t, cond.pos)?;
                if let Some(f) = fmt {
                    self.check_fmt_args(f)?;
                }
                Ok(Ty::unit())
            }
            MacroCall::AssertCmp { left, right, fmt, .. } => {
                let lt = self.check_expr(left, None)?;
                let rt = self.check_expr(right, Some(&strip_top(&lt)))?;
                self.unify(&lt, &rt, right.pos)?;
                self.pending.push(Pending::Trait(lt.clone(), "PartialEq", e.pos));
                self.pending.push(Pending::Trait(lt, "Debug", e.pos));
                if let Some(f) = fmt {
                    self.check_fmt_args(f)?;
                }
                Ok(Ty::unit())
            }
            MacroCall::Matches(x, p, g) => {
                let t = self.check_expr(x, None)?;
                self.scopes.push(vec![]);
                self.check_pat(p, &t, false)?;
                if let Some(g) = g {
                    let gt = self.check_expr(g, Some(&Ty::Bool))?;
                    self.unify(&Ty::Bool, &gt, g.pos)?;
                }
                self.scopes.pop();
                Ok(Ty::Bool)
            }
        }
    }

    // ------------------------------------------------------------ deferred obligations

    fn process_pending(&mut self, last: bool) -> CResult<()> {
        let mut progress = true;
        while progress {
            progress = false;
            let items = std::mem::take(&mut self.pending);
            let mut keep = Vec::new();
            for p in items {
                if self.try_pending(&p, last)? {
                    progress = true;
                } else {
                    keep.push(p);
                }
            }
            self.pending = keep;
        }
        if last {
            if let Some(p) = self.pending.first() {
                let pos = match p {
                    Pending::IntLit(_, _, _, p)
                    | Pending::Trait(_, _, p)
                    | Pending::Collect(_, _, _, p)
                    | Pending::Sum(_, _, _, _, p)
                    | Pending::Parse(_, _, _, p)
                    | Pending::Into(_, _, _, p)
                    | Pending::Default(_, _, p)
                    | Pending::From(_, _, _, p)
                    | Pending::Bound(_, _, p)
                    | Pending::IterItem(_, _, p)
                    | Pending::IntoItem(_, _, p)
                    | Pending::TraitArgs(_, _, _, p) => *p,
                };
                return Err(Diag::new("H005", "type annotations needed", pos));
            }
        }
        Ok(())
    }

    /// Try to discharge an obligation; Ok(true) = done.
    fn try_pending(&mut self, p: &Pending, last: bool) -> CResult<bool> {
        match p {
            Pending::TraitArgs(t, tid, args, pos) => {
                let r = self.resolve(t);
                if let Ty::Var(_) = r {
                    return Ok(last);
                }
                if let Ty::Param(_) | Ty::Dyn(_) = r {
                    return Ok(true);
                }
                for ii in 0..self.impls.len() {
                    if self.impls[ii].trait_ != Some(TraitRef::User(*tid)) {
                        continue;
                    }
                    let im = self.impls[ii].clone();
                    let mi: HashMap<ParamId, Ty> = im.generics.iter().map(|g| (*g, self.fresh())).collect();
                    let st = subst(&im.self_ty, &mi);
                    let targs: Vec<Ty> = im.trait_args.iter().map(|a| subst(a, &mi)).collect();
                    if !self.can_unify(&st, &r) || !targs.iter().zip(args.iter()).all(|(a, b)| self.can_unify(a, b)) {
                        continue;
                    }
                    self.unify(&st, &r, *pos)?;
                    for (a, b) in targs.iter().zip(args.iter()) {
                        self.unify(a, b, *pos)?;
                    }
                    return Ok(true);
                }
                Ok(true)
            }
            Pending::IntoItem(t, item, pos) => {
                let r = self.resolve(t);
                let got = match &r {
                    Ty::Var(_) => return Ok(last),
                    Ty::Param(pid) => match self.params[*pid as usize].assoc.iter().find(|x| x.0 == "Item") {
                        Some((_, t)) => t.clone(),
                        None => return Ok(true),
                    },
                    _ => match self.user_iter_item(&r, *pos)? {
                        Some(t) => t,
                        None => match self.iter_item_ty(t, false, *pos) {
                            Ok(t) => t,
                            Err(_) => return Ok(true),
                        },
                    },
                };
                self.unify(item, &got, *pos)?;
                Ok(true)
            }
            Pending::IterItem(t, item, pos) => {
                let r = self.resolve(t);
                let got = match &r {
                    Ty::Var(_) => return Ok(last),
                    Ty::App(Con::Iter, a) | Ty::App(Con::Range, a) | Ty::App(Con::RangeInclusive, a) => a[0].clone(),
                    Ty::Param(pid) => match self.params[*pid as usize].assoc.iter().find(|x| x.0 == "Item") {
                        Some((_, t)) => t.clone(),
                        None => return Ok(true),
                    },
                    _ => match self.user_iter_item(&r, *pos)? {
                        Some(t) => t,
                        None => return Ok(true),
                    },
                };
                self.unify(item, &got, *pos)?;
                Ok(true)
            }
            Pending::Bound(t, tr, pos) => {
                let mut z = strip_all(&self.zonk(t));
                if let (Ty::Var(_), Some(VarKind::Int)) = (&z, self.var_kind(&z)) {
                    // an integer literal bounded by a trait implemented for one integer
                    // type takes that type (`v.get(0)` with `impl Index for usize`), as rustc
                    const ALL: [IntTy; 10] = [
                        IntTy::I8,
                        IntTy::I16,
                        IntTy::I32,
                        IntTy::I64,
                        IntTy::Isize,
                        IntTy::U8,
                        IntTy::U16,
                        IntTy::U32,
                        IntTy::U64,
                        IntTy::Usize,
                    ];
                    let fits: Vec<IntTy> = ALL.iter().cloned().filter(|i| self.satisfies(&Ty::Int(*i), tr)).collect();
                    if fits.len() == 1 {
                        self.unify(&z, &Ty::Int(fits[0]), *pos)?;
                        z = Ty::Int(fits[0]);
                    }
                }
                if has_var(&z) {
                    if !last {
                        return Ok(false);
                    }
                    return Err(Diag::new("H005", "type annotations needed: cannot infer a generic argument", *pos));
                }
                if !self.satisfies(&z, tr) {
                    let name = match tr {
                        TraitRef::User(id) => self.traits[*id as usize].name.clone(),
                        TraitRef::Std(n) => n.clone(),
                    };
                    return Err(Diag::new("H006", format!("the trait bound `{}: {}` is not satisfied", self.show(&z), name), *pos));
                }
                Ok(true)
            }
            Pending::IntLit(t, v, neg, pos) => match self.resolve(t) {
                Ty::Int(i) => {
                    if !int_lit_fits(*v, *neg, i) {
                        return Err(Diag::new("H003", format!("literal out of range for `{}`", i.name()), *pos));
                    }
                    Ok(true)
                }
                Ty::Float(_) => Ok(true),
                _ => Ok(last),
            },
            Pending::Trait(t, tr, pos) => {
                let z = self.zonk(t);
                if has_var(&strip_all(&z)) && !last {
                    return Ok(false);
                }
                if let Err(msg) = self.has_trait(&strip_all(&z), tr) {
                    return Err(Diag::new("H006", msg, *pos));
                }
                Ok(true)
            }
            Pending::Collect(id, item, target, pos) => {
                let tr = self.resolve(target);
                let item_r = item.clone();
                match tr {
                    Ty::App(Con::Vec, a) | Ty::App(Con::Deque, a) | Ty::App(Con::HashSet, a) | Ty::App(Con::BTreeSet, a) => {
                        self.unify(&a[0], &item_r, *pos)?;
                    }
                    Ty::App(Con::String, _) => match self.resolve(&item_r) {
                        Ty::Char | Ty::Str | Ty::App(Con::String, _) => {}
                        Ty::Var(_) if !last => return Ok(false),
                        _ => {
                            return Err(Diag::new(
                                "H006",
                                format!("a `String` cannot be built from an iterator over `{}`", self.show(&item_r)),
                                *pos,
                            ))
                        }
                    },
                    Ty::App(Con::HashMap, a) | Ty::App(Con::BTreeMap, a) => {
                        self.unify(&Ty::Tuple(vec![a[0].clone(), a[1].clone()]), &item_r, *pos)?;
                    }
                    Ty::App(Con::Result, a) => {
                        let inner = self.fresh();
                        self.unify(&Ty::result(inner.clone(), a[1].clone()), &item_r, *pos)?;
                        self.pending.push(Pending::Collect(*id, inner, a[0].clone(), *pos));
                    }
                    Ty::App(Con::Option, a) => {
                        let inner = self.fresh();
                        self.unify(&Ty::option(inner.clone()), &item_r, *pos)?;
                        self.pending.push(Pending::Collect(*id, inner, a[0].clone(), *pos));
                    }
                    Ty::Var(_) => {
                        if last {
                            return Err(Diag::new(
                                "H005",
                                "type annotations needed: consider giving the collection a type (`collect::<Vec<_>>()`)",
                                *pos,
                            ));
                        }
                        return Ok(false);
                    }
                    _ => {
                        return Err(Diag::new(
                            "H006",
                            format!("a value of type `{}` cannot be built from an iterator", self.show(target)),
                            *pos,
                        ))
                    }
                }
                Ok(true)
            }
            Pending::Sum(id, item, target, _is_sum, pos) => {
                let tr = self.resolve(target);
                if let Ty::Var(_) = tr {
                    if !last {
                        return Ok(false);
                    }
                    let it = strip_top(&self.resolve(item));
                    self.unify(target, &it, *pos)?;
                } else {
                    let it = self.resolve(item);
                    if self.can_unify(&it, &tr) {
                        self.unify(&it, &tr, *pos)?;
                    }
                }
                let _ = id;
                Ok(true)
            }
            Pending::Parse(id, target, err, pos) => {
                let tr = self.resolve(target);
                let et = match tr {
                    Ty::Int(_) => Ty::App(Con::ParseIntError, vec![]),
                    Ty::Float(_) => Ty::App(Con::ParseFloatError, vec![]),
                    Ty::Bool | Ty::Char | Ty::App(Con::String, _) => Ty::App(Con::ParseIntError, vec![]),
                    Ty::Var(_) => {
                        if !last {
                            return Ok(false);
                        }
                        return Err(Diag::new("H005", "type annotations needed: consider `parse::<T>()`", *pos));
                    }
                    _ => {
                        return Err(Diag::new("H006", format!("the trait `FromStr` is not implemented for `{}`", self.show(target)), *pos))
                    }
                };
                if matches!(tr, Ty::Bool | Ty::Char | Ty::App(Con::String, _)) {
                    return Err(Diag::new("H010", "`parse` is supported for integers and floats", *pos));
                }
                self.unify(err, &et, *pos)?;
                let _ = id;
                Ok(true)
            }
            Pending::Into(id, src, dst, pos) | Pending::From(id, src, dst, pos) => {
                let s = self.resolve(src);
                let d = self.resolve(dst);
                if let Ty::Var(_) = d {
                    if !last {
                        return Ok(false);
                    }
                    return Err(Diag::new("H005", "type annotations needed for `into()`", *pos));
                }
                if let Ty::Var(_) = s {
                    if !last {
                        return Ok(false);
                    }
                }
                let is_from = matches!(p, Pending::From(..));
                let key: String = match (&s, &d) {
                    (Ty::Str, Ty::App(Con::String, _)) | (Ty::App(Con::String, _), Ty::App(Con::String, _)) => "identity".into(),
                    (Ty::Char, Ty::App(Con::String, _)) => "String::from_char".into(),
                    (Ty::Int(a), Ty::Int(b)) if lossless_int(*a, *b) => format!("cast.int:{}:{}", a.code(), b.code()),
                    (Ty::Int(a), Ty::Float(f)) if (a.bits() <= 16 || (a.bits() == 32 && *f == FloatTy::F64)) => {
                        format!("cast.int_float:{}:{}", a.code(), if *f == FloatTy::F32 { 0 } else { 1 })
                    }
                    (Ty::Float(FloatTy::F32), Ty::Float(FloatTy::F64)) => "identity".into(),
                    (Ty::Char, Ty::Int(IntTy::U32)) | (Ty::Char, Ty::Int(IntTy::U64)) => "cast.char_int".into(),
                    (Ty::Int(IntTy::U8), Ty::Char) => "cast.u8_char".into(),
                    (Ty::Bool, Ty::Int(_)) => "cast.bool_int".into(),
                    (a, Ty::App(Con::PathBuf, _)) if path_like(a) => "identity".into(),
                    (Ty::Str | Ty::App(Con::String | Con::OsStr | Con::OsString | Con::PathBuf, _), Ty::App(Con::OsString, _)) => {
                        "identity".into()
                    }
                    (Ty::Var(_), Ty::Int(_)) | (Ty::Var(_), Ty::Float(_)) => {
                        self.unify(&s, &d, *pos)?;
                        "identity".into()
                    }
                    (a, b) if !is_from && a == b => "identity".into(),
                    (_, Ty::Adt(adt)) => {
                        let from = self.adts[*adt as usize].from.clone();
                        match from.iter().find(|(ft, _)| self.can_unify(ft, &s)) {
                            Some((ft, fid)) => {
                                let ft = ft.clone();
                                self.unify(&ft, &s, *pos)?;
                                self.t.res.insert(*id, Res::Fn(*fid));
                                return Ok(true);
                            }
                            None => {
                                return Err(Diag::new(
                                    "H006",
                                    format!("the trait `From<{}>` is not implemented for `{}`", self.show(&s), self.show(&d)),
                                    *pos,
                                ))
                            }
                        }
                    }
                    (Ty::App(Con::Vec, _), Ty::App(Con::Deque, _))
                    | (Ty::App(Con::Deque, _), Ty::App(Con::Vec, _))
                    | (Ty::Array(..), Ty::App(Con::Vec, _)) => {
                        let ia = a_first(&s).or_else(|| if let Ty::Array(x, _) = &s { Some((**x).clone()) } else { None }).unwrap();
                        let ib = a_first(&d).unwrap();
                        self.unify(&ia, &ib, *pos)?;
                        "identity".into()
                    }
                    _ => {
                        return Err(Diag::new(
                            "H006",
                            format!("the trait `From<{}>` is not implemented for `{}`", self.show(&s), self.show(&d)),
                            *pos,
                        ))
                    }
                };
                self.t.res.insert(*id, Res::Native(key, Aux::None));
                Ok(true)
            }
            Pending::Default(id, t, pos) => {
                let z = self.zonk(t);
                if has_var(&strip_all(&z)) && !last {
                    return Ok(false);
                }
                let s = strip_all(&z);
                if let Err(m) = self.has_trait(&s, "Default") {
                    return Err(Diag::new("H006", m, *pos));
                }
                if !self.t.res.contains_key(id) {
                    self.t.res.insert(*id, Res::Default(s));
                } else if let Some(Res::Native(k, _)) = self.t.res.get(id).cloned() {
                    self.t.res.insert(*id, Res::Native(k, Aux::Ty(s)));
                } else if let Some(Res::Method { target: MethodTarget::Native(k, _), self_kind, recv_iter }) = self.t.res.get(id).cloned() {
                    self.t.res.insert(*id, Res::Method { target: MethodTarget::Native(k, Aux::Ty(s)), self_kind, recv_iter });
                }
                Ok(true)
            }
        }
    }

    fn has_trait(&self, t: &Ty, tr: &str) -> Result<(), String> {
        let generic = match t {
            Ty::Param(p) => Some(self.bounds_imply(&self.params[*p as usize].bounds, tr)),
            Ty::Dyn(d) => {
                if matches!(tr, "Display" | "Debug") && self.bounds_imply(&[TraitRef::User(*d)], tr) {
                    return Err(format!("formatting `dyn {}` is not supported", self.traits[*d as usize].name));
                }
                Some(self.bounds_imply(&[TraitRef::User(*d)], tr))
            }
            _ => None,
        };
        let ok = if let Some(g) = generic {
            g
        } else {
            match tr {
                "Display" => match t {
                    Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Char | Ty::Str => true,
                    Ty::App(Con::String, _)
                    | Ty::App(Con::ParseIntError, _)
                    | Ty::App(Con::ParseFloatError, _)
                    | Ty::App(Con::FmtError, _) => true,
                    Ty::App(Con::Iter, a) => matches!(a[0], Ty::Char),
                    Ty::Adt(a) => self.adts[*a as usize].display.is_some(),
                    Ty::App(Con::Rc, a) => return self.has_trait(&a[0], tr),
                    Ty::App(Con::RecvError | Con::TryRecvError | Con::SendError | Con::PoisonError, _) => true,
                    Ty::App(Con::IoError | Con::Utf8Error | Con::VarError | Con::SystemTimeError, _) => true,
                    Ty::App(Con::CowStr | Con::PathDisplay | Con::StripPrefixError, _) => true,
                    Ty::Inst(..) => self.satisfies(t, &TraitRef::Std("DisplayImpl".into())),
                    Ty::Var(_) => true,
                    _ => false,
                },
                "Debug" => self.derives_all(t, "Debug"),
                "AsRef<Path>" | "AsRef<OsStr>" => path_like(t) || matches!(t, Ty::Var(_)),
                "AsRef<[u8]>" => match t {
                    Ty::Str | Ty::Var(_) | Ty::App(Con::String, _) => true,
                    Ty::App(Con::Vec | Con::Slice, a) => matches!(self.resolve(&a[0]), Ty::Int(IntTy::U8) | Ty::Var(_)),
                    Ty::Array(e, _) => matches!(self.resolve(e), Ty::Int(IntTy::U8) | Ty::Var(_)),
                    _ => false,
                },
                "Clone" => !matches!(t, Ty::App(Con::File | Con::BufReader | Con::DirEntry, _)),
                "Hex" => matches!(t, Ty::Int(_) | Ty::Var(_)),
                "Exp" => matches!(t, Ty::Int(_) | Ty::Float(_) | Ty::Var(_)),
                "PartialEq" => self.derives_all(t, "PartialEq"),
                "PartialOrd" => self.derives_all(t, "PartialOrd"),
                "Default" => match t {
                    Ty::Adt(a) => self.adts[*a as usize].derives.contains("Default") || self.adts[*a as usize].default_fn.is_some(),
                    Ty::Inst(a, args) => {
                        (self.adts[*a as usize].derives.contains("Default") && args.iter().all(|x| self.has_trait(x, "Default").is_ok()))
                            || self.satisfies(t, &TraitRef::Std("DefaultImpl".into()))
                    }
                    Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Char | Ty::Str | Ty::Var(_) => true,
                    Ty::Tuple(ts) => ts.iter().all(|x| self.has_trait(x, "Default").is_ok()),
                    Ty::Array(x, _) => self.has_trait(x, "Default").is_ok(),
                    Ty::App(c, _) => matches!(
                        c,
                        Con::String | Con::Vec | Con::HashMap | Con::HashSet | Con::BTreeMap | Con::BTreeSet | Con::Deque | Con::Option
                    ),
                    _ => false,
                },
                _ => true,
            }
        };
        if ok {
            Ok(())
        } else {
            let what = match tr {
                "Display" => "`{}` doesn't implement `std::fmt::Display`".to_string(),
                "Debug" => "`{}` doesn't implement `Debug` (add #[derive(Debug)])".to_string(),
                "Hex" => "the trait `LowerHex` is not implemented for `{}`".to_string(),
                "Exp" => "the trait `LowerExp` is not implemented for `{}`".to_string(),
                "PartialEq" => "binary operation `==` cannot be applied to type `{}` (add #[derive(PartialEq)])".to_string(),
                "PartialOrd" => "binary operation `<` cannot be applied to type `{}` (add #[derive(PartialOrd)])".to_string(),
                _ => format!("the trait `{}` is not implemented for `{{}}`", tr),
            };
            Err(what.replace("{}", &self.show(t)))
        }
    }

    fn derives_all(&self, t: &Ty, d: &str) -> bool {
        match t {
            Ty::Adt(a) => {
                self.adts[*a as usize].derives.contains(d) || (d == "PartialOrd" && self.adts[*a as usize].derives.contains("Ord"))
            }
            Ty::Inst(a, args) => {
                (self.adts[*a as usize].derives.contains(d) || (d == "PartialOrd" && self.adts[*a as usize].derives.contains("Ord")))
                    && args.iter().all(|x| self.derives_all(x, d))
            }
            Ty::Param(p) => self.bounds_imply(&self.params[*p as usize].bounds, d),
            Ty::Dyn(_) => false,
            Ty::Tuple(ts) => ts.iter().all(|x| self.derives_all(x, d)),
            Ty::Array(x, _) => self.derives_all(x, d),
            Ty::App(Con::Iter, _) | Ty::App(Con::Entry, _) | Ty::App(Con::Formatter, _) => false,
            // std's impls (`Debug` of `File` / `Metadata` / `FileType` is platform-specific: not supported)
            Ty::App(Con::File | Con::BufReader, _) => false,
            Ty::App(Con::Metadata, _) => d == "Clone",
            Ty::App(Con::FileType, _) => matches!(d, "Clone" | "Copy" | "PartialEq" | "Eq" | "Hash"),
            Ty::App(Con::DirEntry | Con::PathDisplay, _) => d == "Debug",
            Ty::App(Con::StripPrefixError, _) => matches!(d, "Debug" | "Clone" | "PartialEq" | "Eq"),
            Ty::App(_, args) => args.iter().all(|x| self.derives_all(x, d)),
            Ty::Fn(..) => false,
            Ty::Ref(_, x) => self.derives_all(x, d),
            _ => true,
        }
    }
}

/// Capabilities naming `std::fs::<name>` needs: reads need `--allow-read`,
/// writes `--allow-write` (`copy` both), anything else (`use std::fs`, the
/// types) one of them.
fn fs_caps(name: &str) -> &'static [&'static str] {
    match name {
        "read_to_string" | "read" | "exists" | "metadata" | "symlink_metadata" | "read_dir" => &["read"],
        "write" | "create_dir" | "create_dir_all" | "remove_file" | "remove_dir" | "remove_dir_all" | "rename" => &["write"],
        "copy" => &["read", "write"],
        _ => &["fs"],
    }
}

/// An owned type and the unsized type it derefs to (unified like `String` / `str`).
fn owned_borrowed(a: Con, b: Con) -> bool {
    matches!((a, b), (Con::PathBuf, Con::Path) | (Con::Path, Con::PathBuf) | (Con::OsString, Con::OsStr) | (Con::OsStr, Con::OsString))
}

/// `std::fs::ReadDir`: an iterator of `io::Result<DirEntry>`.
fn read_dir_ty() -> Ty {
    Ty::iter(Ty::result(Ty::App(Con::DirEntry, vec![]), Ty::App(Con::IoError, vec![])))
}

/// Path-like types (`AsRef<Path>`, `AsRef<OsStr>`): `str`, `String`, `Path`,
/// `PathBuf`, `OsStr`, `OsString`.
fn path_like(t: &Ty) -> bool {
    matches!(t, Ty::Str | Ty::App(Con::String | Con::Path | Con::PathBuf | Con::OsStr | Con::OsString, _))
}

fn a_first(t: &Ty) -> Option<Ty> {
    match t {
        Ty::App(_, a) if !a.is_empty() => Some(a[0].clone()),
        _ => None,
    }
}

fn lossless_int(a: IntTy, b: IntTy) -> bool {
    if a == b {
        return true;
    }
    match (a.signed(), b.signed()) {
        (false, false) | (true, true) => {
            a.bits() < b.bits() && !(matches!(b, IntTy::Usize | IntTy::Isize) && a.bits() > 16)
                || (a.bits() < b.bits() && !matches!(b, IntTy::Usize | IntTy::Isize))
        }
        (false, true) => a.bits() < b.bits() && !matches!(b, IntTy::Isize) || (a == IntTy::U8 && b == IntTy::Isize),
        (true, false) => false,
    }
}

pub fn strip_top(t: &Ty) -> Ty {
    t.strip().clone()
}

pub fn strip_all(t: &Ty) -> Ty {
    match t {
        Ty::Ref(_, i) => strip_all(i),
        Ty::Tuple(ts) => Ty::Tuple(ts.iter().map(strip_all).collect()),
        Ty::Inst(a, ts) => Ty::Inst(*a, ts.iter().map(strip_all).collect()),
        Ty::Array(e, n) => Ty::Array(Box::new(strip_all(e)), *n),
        Ty::App(c, ts) => Ty::App(*c, ts.iter().map(strip_all).collect()),
        Ty::Fn(ps, r) => Ty::Fn(ps.iter().map(strip_all).collect(), Box::new(strip_all(r))),
        _ => t.clone(),
    }
}

pub fn contains_ref(t: &Ty) -> bool {
    match t {
        Ty::Ref(..) => true,
        Ty::Tuple(ts) | Ty::App(_, ts) => ts.iter().any(contains_ref),
        Ty::Array(e, _) => contains_ref(e),
        _ => false,
    }
}

/// Lifetimes mentioned by a type: named ones, and `"_<pos>"` for elided references.
fn type_lifetimes(t: &TypeExpr, self_lts: &[String], out: &mut Vec<(String, Pos)>) {
    match t {
        TypeExpr::Ref(_, inner, pos, lt) => {
            out.push((lt.clone().unwrap_or_else(|| format!("_{}:{}", pos.line, pos.col)), *pos));
            type_lifetimes(inner, self_lts, out);
        }
        TypeExpr::Path(p) => {
            for seg in &p.segs {
                if seg.name == "Self" {
                    out.extend(self_lts.iter().map(|l| (l.clone(), p.pos)));
                }
                out.extend(seg.lifetimes.iter().map(|l| (l.clone(), p.pos)));
                for g in &seg.generics {
                    type_lifetimes(g, self_lts, out);
                }
                for (_, g) in &seg.assoc {
                    type_lifetimes(g, self_lts, out);
                }
            }
        }
        TypeExpr::Tuple(ts, _) | TypeExpr::Dyn(ts, _) | TypeExpr::Impl(ts, _) => ts.iter().for_each(|x| type_lifetimes(x, self_lts, out)),
        TypeExpr::Slice(x, _) | TypeExpr::Array(x, _, _) => type_lifetimes(x, self_lts, out),
        TypeExpr::Fn(..) | TypeExpr::Never(_) | TypeExpr::Infer(_) => {}
    }
}

/// How the result of `f` borrows from each parameter (see `FnDef::ret_flow`),
/// with Rust's lifetime elision; H025 (E0106) when elision cannot decide.
fn sig_flows(f: &FnDecl, self_lts: &[String]) -> CResult<Option<Vec<u8>>> {
    let ret = match &f.ret {
        Some(r) => r,
        None => return Ok(None),
    };
    let mut rl = Vec::new();
    type_lifetimes(ret, self_lts, &mut rl);
    if rl.is_empty() {
        return Ok(None);
    }
    // inputs: (the parameter's own reference lifetime, lifetimes behind it)
    let mut inputs: Vec<(Option<String>, Vec<String>)> = Vec::new();
    if let Some((k, _)) = f.self_param {
        let top = if k == SelfKind::Value { None } else { Some("'self".to_string()) };
        inputs.push((top, self_lts.to_vec()));
    }
    for p in &f.params {
        let mut v = Vec::new();
        match &p.ty {
            TypeExpr::Ref(_, inner, pos, lt) => {
                type_lifetimes(inner, self_lts, &mut v);
                inputs
                    .push((Some(lt.clone().unwrap_or_else(|| format!("_{}:{}", pos.line, pos.col))), v.into_iter().map(|x| x.0).collect()));
            }
            other => {
                type_lifetimes(other, self_lts, &mut v);
                inputs.push((None, v.into_iter().map(|x| x.0).collect()));
            }
        }
    }
    // elided lifetimes in the result: from `&self`, or from the only input lifetime
    let mut all_inputs: Vec<String> = Vec::new();
    for (top, inner) in &inputs {
        for l in top.iter().chain(inner.iter()) {
            if !all_inputs.contains(l) {
                all_inputs.push(l.clone());
            }
        }
    }
    let self_ref = matches!(f.self_param, Some((SelfKind::Ref, _)) | Some((SelfKind::RefMut, _)));
    let mut wanted: Vec<String> = Vec::new();
    for (l, pos) in &rl {
        if l == "'static" || l == "static" {
            continue;
        }
        if l.starts_with('_') {
            if self_ref {
                wanted.push("'self".into());
            } else if all_inputs.len() == 1 {
                wanted.push(all_inputs[0].clone());
            } else {
                return Err(Diag::new(
                    "H025",
                    "missing lifetime specifier: the return type contains a borrowed value, but the signature does not say which parameter it is borrowed from",
                    *pos,
                ));
            }
        } else {
            wanted.push(l.clone());
        }
    }
    Ok(Some(
        inputs
            .iter()
            .map(|(top, inner)| {
                if top.as_ref().map(|t| wanted.contains(t)).unwrap_or(false) {
                    2
                } else if inner.iter().any(|l| wanted.contains(l)) {
                    1
                } else {
                    0
                }
            })
            .collect(),
    ))
}

/// Method of an operator trait (`Add` -> `add`).
pub fn op_method(t: &str) -> Option<&'static str> {
    Some(match t {
        "Add" => "add",
        "Sub" => "sub",
        "Mul" => "mul",
        "Div" => "div",
        "Rem" => "rem",
        "BitAnd" => "bitand",
        "BitOr" => "bitor",
        "BitXor" => "bitxor",
        "Shl" => "shl",
        "Shr" => "shr",
        "Neg" => "neg",
        "Not" => "not",
        "AddAssign" => "add_assign",
        "SubAssign" => "sub_assign",
        "MulAssign" => "mul_assign",
        "DivAssign" => "div_assign",
        "RemAssign" => "rem_assign",
        "Index" => "index",
        "IndexMut" => "index_mut",
        _ => return None,
    })
}

/// Operator trait of a binary operator (`+` -> `Add`).
pub fn bin_trait_name(op: BinOp) -> Option<&'static str> {
    bin_trait(op, false)
}

fn bin_trait(op: BinOp, assign: bool) -> Option<&'static str> {
    Some(match (op, assign) {
        (BinOp::Add, false) => "Add",
        (BinOp::Sub, false) => "Sub",
        (BinOp::Mul, false) => "Mul",
        (BinOp::Div, false) => "Div",
        (BinOp::Rem, false) => "Rem",
        (BinOp::BitAnd, false) => "BitAnd",
        (BinOp::BitOr, false) => "BitOr",
        (BinOp::BitXor, false) => "BitXor",
        (BinOp::Shl, false) => "Shl",
        (BinOp::Shr, false) => "Shr",
        (BinOp::Add, true) => "AddAssign",
        (BinOp::Sub, true) => "SubAssign",
        (BinOp::Mul, true) => "MulAssign",
        (BinOp::Div, true) => "DivAssign",
        (BinOp::Rem, true) => "RemAssign",
        _ => return None,
    })
}

/// A signature type that borrows: contains `&`, an iterator or a map entry.
fn te_borrows(t: &TypeExpr) -> bool {
    match t {
        TypeExpr::Ref(..) => true,
        TypeExpr::Path(p) => p.segs.iter().any(|s| matches!(s.name.as_str(), "Iter" | "Entry") || s.generics.iter().any(te_borrows)),
        TypeExpr::Tuple(ts, _) => ts.iter().any(te_borrows),
        TypeExpr::Slice(x, _) | TypeExpr::Array(x, _, _) => te_borrows(x),
        _ => false,
    }
}

pub fn has_var(t: &Ty) -> bool {
    match t {
        Ty::Var(_) => true,
        Ty::Ref(_, i) => has_var(i),
        Ty::Tuple(ts) | Ty::App(_, ts) | Ty::Inst(_, ts) => ts.iter().any(has_var),
        Ty::Array(e, _) => has_var(e),
        Ty::Fn(ps, r) => ps.iter().any(has_var) || has_var(r),
        _ => false,
    }
}

/// Substitute generic parameters.
pub fn subst(t: &Ty, m: &HashMap<ParamId, Ty>) -> Ty {
    if m.is_empty() {
        return t.clone();
    }
    match t {
        Ty::Param(p) => m.get(p).cloned().unwrap_or_else(|| t.clone()),
        Ty::Ref(b, i) => Ty::Ref(*b, Box::new(subst(i, m))),
        Ty::Tuple(ts) => Ty::Tuple(ts.iter().map(|x| subst(x, m)).collect()),
        Ty::Array(e, n) => Ty::Array(Box::new(subst(e, m)), *n),
        Ty::App(c, ts) => Ty::App(*c, ts.iter().map(|x| subst(x, m)).collect()),
        Ty::Inst(a, ts) => Ty::Inst(*a, ts.iter().map(|x| subst(x, m)).collect()),
        Ty::Fn(ps, r) => Ty::Fn(ps.iter().map(|x| subst(x, m)).collect(), Box::new(subst(r, m))),
        _ => t.clone(),
    }
}

pub fn has_param(t: &Ty) -> bool {
    match t {
        Ty::Param(_) => true,
        Ty::Ref(_, i) => has_param(i),
        Ty::Tuple(ts) | Ty::App(_, ts) | Ty::Inst(_, ts) => ts.iter().any(has_param),
        Ty::Array(e, _) => has_param(e),
        Ty::Fn(ps, r) => ps.iter().any(has_param) || has_param(r),
        _ => false,
    }
}

/// Match a type pattern containing generic parameters against a concrete type
/// (references are ignored), extending `binds`.
pub fn match_ty(pat: &Ty, t: &Ty, binds: &mut HashMap<ParamId, Ty>) -> bool {
    let pat = pat.strip();
    let t = t.strip();
    match (pat, t) {
        (Ty::Param(p), _) => match binds.get(p) {
            Some(b) => strip_all(b) == strip_all(t),
            None => {
                binds.insert(*p, strip_all(t));
                true
            }
        },
        (Ty::Tuple(xs), Ty::Tuple(ys)) | (Ty::App(_, xs), Ty::App(_, ys)) | (Ty::Inst(_, xs), Ty::Inst(_, ys)) => {
            let same_head = match (pat, t) {
                (Ty::App(a, _), Ty::App(b, _)) => a == b,
                (Ty::Inst(a, _), Ty::Inst(b, _)) => a == b,
                _ => true,
            };
            same_head && xs.len() == ys.len() && xs.iter().zip(ys.iter()).all(|(x, y)| match_ty(x, y, binds))
        }
        (Ty::Array(x, n), Ty::Array(y, m)) => n == m && match_ty(x, y, binds),
        (Ty::Fn(p1, r1), Ty::Fn(p2, r2)) => {
            p1.len() == p2.len() && p1.iter().zip(p2.iter()).all(|(x, y)| match_ty(x, y, binds)) && match_ty(r1, r2, binds)
        }
        (Ty::Str, Ty::App(Con::String, _)) | (Ty::App(Con::String, _), Ty::Str) => false,
        _ => strip_all(pat) == strip_all(t),
    }
}

/// Unify two impl headers; generic parameters of both are variables.
/// `Box<T>` as written (the checker sees `T`).
fn is_box(t: &TypeExpr) -> bool {
    matches!(t, TypeExpr::Path(p) if matches!(p.names().as_slice(), ["Box"] | ["std", "boxed", "Box"] | ["boxed", "Box"]))
}

fn unify_params(a: &Ty, b: &Ty, m: &mut HashMap<ParamId, Ty>) -> bool {
    let a = resolve_param(a, m);
    let b = resolve_param(b, m);
    match (&a, &b) {
        (Ty::Param(x), Ty::Param(y)) if x == y => true,
        (Ty::Param(x), _) => {
            if occurs(*x, &b, m) {
                return false;
            }
            m.insert(*x, b.clone());
            true
        }
        (_, Ty::Param(y)) => {
            if occurs(*y, &a, m) {
                return false;
            }
            m.insert(*y, a.clone());
            true
        }
        (Ty::Ref(p, x), Ty::Ref(q, y)) => p == q && unify_params(x, y, m),
        (Ty::Tuple(xs), Ty::Tuple(ys)) => xs.len() == ys.len() && xs.iter().zip(ys.iter()).all(|(x, y)| unify_params(x, y, m)),
        (Ty::Inst(p, xs), Ty::Inst(q, ys)) => {
            p == q && xs.len() == ys.len() && xs.iter().zip(ys.iter()).all(|(x, y)| unify_params(x, y, m))
        }
        (Ty::App(p, xs), Ty::App(q, ys)) => p == q && xs.len() == ys.len() && xs.iter().zip(ys.iter()).all(|(x, y)| unify_params(x, y, m)),
        (Ty::Array(x, n), Ty::Array(y, k)) => n == k && unify_params(x, y, m),
        (Ty::Fn(xs, r), Ty::Fn(ys, s)) => {
            xs.len() == ys.len() && xs.iter().zip(ys.iter()).all(|(x, y)| unify_params(x, y, m)) && unify_params(r, s, m)
        }
        _ => a == b,
    }
}

fn resolve_param(t: &Ty, m: &HashMap<ParamId, Ty>) -> Ty {
    let mut t = t.clone();
    while let Ty::Param(p) = &t {
        match m.get(p) {
            Some(n) => t = n.clone(),
            None => break,
        }
    }
    t
}

fn occurs(p: ParamId, t: &Ty, m: &HashMap<ParamId, Ty>) -> bool {
    mentions_param(&subst_deep(t, m), p)
}

fn mentions_param(t: &Ty, p: ParamId) -> bool {
    match t {
        Ty::Param(q) => *q == p,
        Ty::Ref(_, i) | Ty::Array(i, _) => mentions_param(i, p),
        Ty::Tuple(ts) | Ty::App(_, ts) | Ty::Inst(_, ts) => ts.iter().any(|x| mentions_param(x, p)),
        Ty::Fn(ps, r) => ps.iter().any(|x| mentions_param(x, p)) || mentions_param(r, p),
        _ => false,
    }
}

/// Local for the orphan/overlap rules: a program type, or a reference to one.
fn is_local_ty(t: &Ty) -> bool {
    match t {
        Ty::Adt(_) | Ty::Inst(..) | Ty::Dyn(_) => true,
        Ty::Ref(_, x) => is_local_ty(x),
        _ => false,
    }
}

/// Substitute until no bound parameter is left (bindings may refer to other parameters).
fn subst_deep(t: &Ty, m: &HashMap<ParamId, Ty>) -> Ty {
    let mut t = t.clone();
    for _ in 0..64 {
        let n = subst(&t, m);
        if n == t {
            break;
        }
        t = n;
    }
    t
}

/// Field types of variant `i` of a (possibly generic) user type.
pub fn variant_field_tys(adts: &[AdtDef], a: AdtId, i: u32, args: &[Ty]) -> Vec<Ty> {
    let adt = &adts[a as usize];
    let m: HashMap<ParamId, Ty> = adt.generics.iter().cloned().zip(args.iter().cloned()).collect();
    adt.variants[i as usize].fields.iter().map(|f| subst(&f.1, &m)).collect()
}

/// Find an impl of `tr` whose self type matches the concrete type `t`; returns the
/// impl and its generic arguments.
/// Signatures of the leaf primitives batteries call (`hrust_rt::NAME`, VM
/// natives `rt.NAME`; `batteries/hrust_rt.rs` on std in the hrust-std crate).
fn rt_sig(name: &str) -> Option<(Vec<Ty>, Ty)> {
    let s = Ty::string;
    let bytes = || Ty::vec(Ty::Int(IntTy::U8));
    let io = |t: Ty| Ty::result(t, Ty::App(Con::IoError, vec![]));
    let u64t = || Ty::Int(IntTy::U64);
    Some(match name {
        // process_spawn also receives a same-destination stderr merge flag.
        // -> (raw wait status, exit code or i32::MIN, stdout, stderr)
        "process_run" => (
            vec![
                s(),
                Ty::vec(s()),
                Ty::vec(Ty::Tuple(vec![s(), s()])),
                Ty::vec(s()),
                Ty::Bool,
                s(),
                bytes(),
                Ty::Tuple(vec![Ty::Int(IntTy::U8), Ty::Int(IntTy::U8), Ty::Int(IntTy::U8)]),
            ],
            io(Ty::Tuple(vec![Ty::Int(IntTy::I32), Ty::Int(IntTy::I32), bytes(), bytes()])),
        ),
        "process_spawn" => (
            vec![
                s(),
                Ty::vec(s()),
                Ty::vec(Ty::Tuple(vec![s(), s()])),
                Ty::vec(s()),
                Ty::Bool,
                s(),
                Ty::Tuple(vec![Ty::Int(IntTy::U8), Ty::Int(IntTy::U8), Ty::Int(IntTy::U8)]),
                Ty::Bool,
                u64t(),
                Ty::Tuple(vec![s(), s(), s()]),
                Ty::Bool,
            ],
            io(u64t()),
        ),
        "process_peek_exit" => (vec![u64t()], io(Ty::Bool)),
        "process_pending_signal" => (vec![], Ty::Int(IntTy::I32)),
        "process_id" => (vec![u64t()], io(Ty::Int(IntTy::U32))),
        "process_read" => (vec![u64t(), Ty::Bool, Ty::Int(IntTy::Usize)], io(bytes())),
        "process_write" => (vec![u64t(), bytes()], io(Ty::Int(IntTy::Usize))),
        "process_close_input" | "process_close" => (vec![u64t()], io(Ty::unit())),
        "process_wait" => {
            (vec![u64t(), Ty::Int(IntTy::U8), u64t()], io(Ty::option(Ty::Tuple(vec![Ty::Int(IntTy::I32), Ty::Int(IntTy::I32)]))))
        }
        "process_capture" => (vec![u64t()], io(Ty::Tuple(vec![Ty::Int(IntTy::I32), Ty::Int(IntTy::I32), bytes(), bytes()]))),
        "process_signal" => (vec![u64t(), Ty::Int(IntTy::U8), Ty::Bool], io(Ty::unit())),
        "lock_open" => (vec![s()], io(u64t())),
        "lock_try" => (vec![u64t(), Ty::Bool], io(Ty::Bool)),
        "lock_unlock" | "lock_close" => (vec![u64t()], io(Ty::unit())),
        "write_atomic" => (vec![s(), bytes()], io(Ty::unit())),
        // (host, port, timeout ms or 0) -> socket handle
        "tcp_connect" => (vec![s(), Ty::Int(IntTy::U16), u64t()], io(u64t())),
        // (host, port, timeout ms or 0) -> a TLS connection's handle for the other `tcp_*` calls
        "tls_connect" => (vec![s(), Ty::Int(IntTy::U16), u64t()], io(u64t())),
        // (handle, bytes) -> bytes written (all of them)
        "tcp_write" => (vec![u64t(), bytes()], io(Ty::Int(IntTy::Usize))),
        // (handle, at most) -> bytes read (empty at the end of the stream)
        "tcp_read" => (vec![u64t(), Ty::Int(IntTy::Usize)], io(bytes())),
        // (handle, 0 read / 1 write / 2 both)
        "tcp_shutdown" => (vec![u64t(), Ty::Int(IntTy::U8)], io(Ty::unit())),
        // (handle, read timeout ms or 0 for none)
        "tcp_timeout" => (vec![u64t(), u64t()], io(Ty::unit())),
        "tcp_close" => (vec![u64t()], Ty::unit()),
        // (ErrorKind name, message) -> an `io::Error`
        "io_error" => (vec![s(), s()], Ty::App(Con::IoError, vec![])),
        // (handle) -> "ip:port" of the peer
        "tcp_peer" => (vec![u64t()], io(s())),
        _ => return None,
    })
}

pub fn find_impl(impls: &[ImplDef], tr: &TraitRef, t: &Ty) -> Option<(ImplId, Vec<Ty>)> {
    for (i, im) in impls.iter().enumerate() {
        if im.trait_.as_ref() != Some(tr) {
            continue;
        }
        let mut b = HashMap::new();
        if match_ty(&im.self_ty, t, &mut b) {
            let args = im.generics.iter().map(|g| b.get(g).cloned().unwrap_or_else(Ty::unit)).collect();
            return Some((i as ImplId, args));
        }
    }
    None
}

fn parse_sigs(src: &str) -> Vec<MethodSig> {
    // one `impl` block for the whole table: a single lex + parse at start-up
    let mut kinds = Vec::new();
    let mut text = String::from("impl X {\n");
    for line in src.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (kind, rest) = line.split_once(' ').unwrap();
        kinds.push(kind);
        text.push_str(rest);
        text.push_str(" {}\n");
    }
    text.push('}');
    let toks = lexer::lex(&text).unwrap_or_else(|e| panic!("builtin sigs: {} at {}:{}", e.msg, e.pos.line, e.pos.col));
    let (prog, _) = parser::parse_program(toks).unwrap_or_else(|e| panic!("builtin sigs: {} at {}:{}", e.msg, e.pos.line, e.pos.col));
    let fns = match &prog.items[0] {
        Item::Impl(im) => &im.fns,
        _ => unreachable!(),
    };
    assert_eq!(fns.len(), kinds.len(), "builtin sigs");
    fns.iter()
        .zip(kinds)
        .map(|(f, kind)| MethodSig {
            kind: kind.to_string(),
            name: f.name.clone(),
            self_kind: f.self_param.map(|x| x.0).unwrap_or(SelfKind::Value),
            generics: f.generics.iter().map(|g| g.name.clone()).collect(),
            params: f.params.iter().map(|p| p.ty.clone()).collect(),
            ret: f.ret.clone(),
        })
        .collect()
}

#[cfg(test)]
mod ref_level_tests {
    use crate::types::Ty;

    /// Final type (with reference levels) of the local named `name`.
    fn local(src: &str, name: &str) -> String {
        let ck = crate::check_source(src).unwrap_or_else(|d| panic!("{}", d.render("t.hrs")));
        let i = ck.t.locals.iter().position(|l| l.name == name).unwrap_or_else(|| panic!("no local {}", name));
        let t = &ck.t.raw_locals[i];
        let names = |id: u32| ck.adts[id as usize].name.clone();
        let other = |_: char, _: u32| String::from("?");
        crate::types::TyDisplay { ty: t, adt_names: &names, other_names: &other }.to_string()
    }

    #[test]
    fn reference_levels_are_kept() {
        let src = r#"
fn main() {
    let v = vec![1, 2, 3];
    let r = &v;
    let m = Some(String::from("x"));
    let c = v.len() > 1;
    let pick = if c { &v[0] } else { &v[1] };
    for x in &v {
        let y = x;
        println!("{} {}", x, y);
    }
    if let Some(s) = &m {
        println!("{}", s);
    }
    let evens: Vec<&i32> = v.iter().filter(|e| **e % 2 == 0).collect();
    let (a, b) = &(1, 2);
    println!("{:?} {} {:?} {} {}", r, pick, evens, a, b);
}
"#;
        assert_eq!(local(src, "r"), "&Vec<i32>");
        assert_eq!(local(src, "pick"), "&i32");
        assert_eq!(local(src, "x"), "&i32");
        assert_eq!(local(src, "y"), "&i32");
        assert_eq!(local(src, "s"), "&String");
        assert_eq!(local(src, "e"), "&&i32");
        assert_eq!(local(src, "a"), "&i32");
        assert_eq!(local(src, "v"), "Vec<i32>");
        let _ = Ty::unit();
    }
}
