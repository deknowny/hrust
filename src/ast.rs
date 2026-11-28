//! Abstract syntax tree of the hrust subset.

use crate::diag::Pos;

pub type NodeId = u32;

#[derive(Clone, Debug)]
pub struct Program {
    pub items: Vec<Item>,
    /// source files of the program (`files[0]` is the main file); filled by the module loader
    pub files: Vec<String>,
    /// source text of each file in `files` (kept for snapshots)
    pub sources: Vec<String>,
    /// file ids of the batteries loaded (`crate::batteries`)
    pub battery_files: Vec<u32>,
    /// capabilities required by mention of a std overlay: (capability, what, where)
    pub caps: Vec<(String, String, Pos)>,
}

#[derive(Clone, Debug)]
pub enum Item {
    Fn(FnDecl),
    Struct(StructDecl),
    Enum(EnumDecl),
    Impl(ImplDecl),
    Const(ConstDecl),
    Use(UseDecl),
    Trait(TraitDecl),
    Mod(ModDecl),
    /// `type Name<T> = Path<..>;` (expanded away by `modules::flatten`)
    TypeAlias(TypeAliasDecl),
}

#[derive(Clone, Debug)]
pub struct TypeAliasDecl {
    pub name: String,
    pub pos: Pos,
    pub generics: Vec<String>,
    pub ty: TypeExpr,
}

/// `mod name { .. }` or `mod name;` (items loaded from `name.hrs` by the loader).
#[derive(Clone, Debug)]
pub struct ModDecl {
    pub name: String,
    pub pos: Pos,
    pub items: Option<Vec<Item>>,
    /// `pub` / `pub(..)` of each item
    pub vis: Vec<bool>,
    /// file id of the module's source (for `mod name;` resolution)
    pub file: u32,
    /// a battery crate (`crate::batteries`): reachable by its name from every module
    pub ext: bool,
}

/// Generic parameter `T: Bound + Bound` (lifetimes are parsed and dropped).
#[derive(Clone, Debug)]
pub struct GenericParam {
    pub name: String,
    pub bounds: Vec<TypeExpr>,
    pub pos: Pos,
}

#[derive(Clone, Debug)]
pub struct TraitDecl {
    pub name: String,
    pub pos: Pos,
    pub generics: Vec<GenericParam>,
    pub supertraits: Vec<TypeExpr>,
    /// methods; `has_body` = default method
    pub methods: Vec<(FnDecl, bool)>,
    pub assoc_types: Vec<(String, Pos)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelfKind {
    Value,
    Ref,
    RefMut,
}

#[derive(Clone, Debug)]
pub struct FnDecl {
    pub name: String,
    pub pos: Pos,
    pub self_param: Option<(SelfKind, bool)>,
    pub params: Vec<Param>,
    pub ret: Option<TypeExpr>,
    pub body: Block,
    pub generics: Vec<GenericParam>,
}

#[derive(Clone, Debug)]
pub struct Param {
    pub pat: Pat,
    pub ty: TypeExpr,
}

#[derive(Clone, Debug)]
pub enum Fields {
    Named(Vec<(String, TypeExpr, Pos)>),
    Tuple(Vec<TypeExpr>),
    Unit,
}

#[derive(Clone, Debug)]
pub struct StructDecl {
    pub name: String,
    pub pos: Pos,
    pub fields: Fields,
    pub derives: Vec<String>,
    pub generics: Vec<GenericParam>,
}

#[derive(Clone, Debug)]
pub struct Variant {
    pub name: String,
    pub pos: Pos,
    pub fields: Fields,
    pub disc: Option<Expr>,
}

#[derive(Clone, Debug)]
pub struct EnumDecl {
    pub name: String,
    pub pos: Pos,
    pub variants: Vec<Variant>,
    pub derives: Vec<String>,
    pub generics: Vec<GenericParam>,
}

#[derive(Clone, Debug)]
pub struct ImplDecl {
    pub pos: Pos,
    pub ty: TypeExpr,
    pub trait_: Option<Path>,
    pub fns: Vec<FnDecl>,
    pub consts: Vec<ConstDecl>,
    pub generics: Vec<GenericParam>,
    /// `type Item = T;`
    pub assoc_types: Vec<(String, TypeExpr, Pos)>,
}

#[derive(Clone, Debug)]
pub struct ConstDecl {
    pub name: String,
    pub pos: Pos,
    pub ty: TypeExpr,
    pub value: Expr,
}

#[derive(Clone, Debug)]
pub struct UseDecl {
    pub pos: Pos,
    pub is_pub: bool,
    /// Each entry: full path, and `Some(alias)` or `None` for glob imports.
    pub entries: Vec<(Vec<String>, Option<String>, Pos)>,
}

#[derive(Clone, Debug)]
pub struct PathSeg {
    pub name: String,
    pub generics: Vec<TypeExpr>,
    /// associated type bindings in generics: `Iterator<Item = u32>`
    pub assoc: Vec<(String, TypeExpr)>,
    /// lifetime arguments: `Parser<'a>`
    pub lifetimes: Vec<String>,
    pub pos: Pos,
}

#[derive(Clone, Debug)]
pub struct Path {
    pub segs: Vec<PathSeg>,
    pub pos: Pos,
}

impl Path {
    pub fn last(&self) -> &str {
        &self.segs.last().unwrap().name
    }
    pub fn names(&self) -> Vec<&str> {
        self.segs.iter().map(|s| s.name.as_str()).collect()
    }
}

#[derive(Clone, Debug)]
pub enum TypeExpr {
    Path(Path),
    /// `&'a mut T`: mutability, pointee, position, lifetime name (`None` = elided)
    Ref(bool, Box<TypeExpr>, Pos, Option<String>),
    Tuple(Vec<TypeExpr>, Pos),
    Array(Box<TypeExpr>, Box<Expr>, Pos),
    Slice(Box<TypeExpr>, Pos),
    /// impl Fn / dyn Fn / fn(..) -> R
    Fn(Vec<TypeExpr>, Option<Box<TypeExpr>>, Pos),
    Never(Pos),
    Infer(Pos),
    /// `dyn Trait + ..` (other than `dyn Fn`)
    Dyn(Vec<TypeExpr>, Pos),
    /// `impl Trait + ..` (other than `impl Fn`)
    Impl(Vec<TypeExpr>, Pos),
}

impl TypeExpr {
    pub fn pos(&self) -> Pos {
        match self {
            TypeExpr::Path(p) => p.pos,
            TypeExpr::Ref(_, _, p, _)
            | TypeExpr::Tuple(_, p)
            | TypeExpr::Array(_, _, p)
            | TypeExpr::Slice(_, p)
            | TypeExpr::Fn(_, _, p)
            | TypeExpr::Never(p)
            | TypeExpr::Infer(p)
            | TypeExpr::Dyn(_, p)
            | TypeExpr::Impl(_, p) => *p,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub tail: Option<Box<Expr>>,
    pub pos: Pos,
}

#[derive(Clone, Debug)]
#[allow(clippy::large_enum_variant)] // statements are not stored in bulk
pub enum Stmt {
    Let { pat: Pat, ty: Option<TypeExpr>, init: Option<Expr>, els: Option<Block>, pos: Pos },
    Expr(Expr, bool),
    Empty,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    And,
    Or,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Not,
    Deref,
}

#[derive(Clone, Debug)]
pub enum Lit {
    Int(u128, Option<String>),
    Float(f64, Option<String>),
    Str(String),
    Char(char),
    Byte(u8),
    Bool(bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Left,
    Right,
    Center,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FmtKind {
    Display,
    Debug,
    LowerHex,
    UpperHex,
    Octal,
    Binary,
    LowerExp,
    UpperExp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Count {
    Lit(usize),
    Arg(usize),
}

#[derive(Clone, Debug)]
pub struct FmtSpec {
    pub fill: char,
    pub align: Option<Align>,
    pub plus: bool,
    pub alt: bool,
    pub zero: bool,
    pub width: Option<Count>,
    pub prec: Option<Count>,
    pub kind: FmtKind,
}

#[derive(Clone, Debug)]
pub enum Piece {
    Lit(String),
    Arg(usize, FmtSpec),
}

#[derive(Clone, Debug)]
pub struct FormatArgs {
    pub pieces: Vec<Piece>,
    pub args: Vec<Expr>,
    pub pos: Pos,
}

#[derive(Clone, Debug)]
pub enum MacroCall {
    /// println!, print!, eprintln!, eprint!, format!, panic! and friends
    Fmt {
        name: String,
        fmt: Option<FormatArgs>,
    },
    Write {
        target: Box<Expr>,
        newline: bool,
        fmt: Option<FormatArgs>,
    },
    Vec(Vec<Expr>),
    VecRepeat(Box<Expr>, Box<Expr>),
    Assert {
        cond: Box<Expr>,
        text: String,
        fmt: Option<FormatArgs>,
    },
    AssertCmp {
        eq: bool,
        left: Box<Expr>,
        right: Box<Expr>,
        fmt: Option<FormatArgs>,
    },
    Matches(Box<Expr>, Pat, Option<Box<Expr>>),
}

#[derive(Clone, Debug)]
pub struct Arm {
    pub pat: Pat,
    pub guard: Option<Expr>,
    pub body: Expr,
    pub pos: Pos,
}

#[derive(Clone, Debug)]
pub struct ClosureParam {
    pub pat: Pat,
    pub ty: Option<TypeExpr>,
}

#[derive(Clone, Debug)]
pub enum ExprKind {
    Lit(Lit),
    Path(Path),
    Unary(UnOp, Box<Expr>),
    Ref(bool, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    Assign(Box<Expr>, Box<Expr>),
    AssignOp(BinOp, Box<Expr>, Box<Expr>),
    Call(Box<Expr>, Vec<Expr>),
    MethodCall {
        recv: Box<Expr>,
        name: String,
        name_pos: Pos,
        generics: Vec<TypeExpr>,
        args: Vec<Expr>,
    },
    Field(Box<Expr>, String),
    TupleField(Box<Expr>, usize),
    Index(Box<Expr>, Box<Expr>, Pos),
    Struct {
        path: Path,
        fields: Vec<(String, Expr, Pos)>,
        base: Option<Box<Expr>>,
    },
    Tuple(Vec<Expr>),
    Array(Vec<Expr>),
    ArrayRepeat(Box<Expr>, Box<Expr>),
    Block(Block),
    If(Box<Expr>, Block, Option<Box<Expr>>),
    /// `let PAT = EXPR` inside `if`/`while` conditions
    Let(Pat, Box<Expr>),
    Match(Box<Expr>, Vec<Arm>),
    While(Box<Expr>, Block, Option<String>),
    Loop(Block, Option<String>),
    For(Pat, Box<Expr>, Block, Option<String>),
    Break(Option<String>, Option<Box<Expr>>),
    Continue(Option<String>),
    Return(Option<Box<Expr>>),
    Try(Box<Expr>),
    Closure {
        params: Vec<ClosureParam>,
        ret: Option<TypeExpr>,
        body: Box<Expr>,
        is_move: bool,
    },
    Cast(Box<Expr>, TypeExpr),
    Range(Option<Box<Expr>>, Option<Box<Expr>>, bool),
    Macro(MacroCall),
}

#[derive(Clone, Debug)]
pub struct Expr {
    pub id: NodeId,
    pub pos: Pos,
    pub kind: ExprKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ByRef {
    No,
    Ref,
    RefMut,
}

#[derive(Clone, Debug)]
pub enum PatKind {
    Wild,
    Rest,
    /// identifier: a binding, or a unit variant / const resolved by the checker
    Ident {
        name: String,
        mutable: bool,
        by_ref: ByRef,
        sub: Option<Box<Pat>>,
    },
    Lit(Box<Expr>),
    Range(Option<Box<Expr>>, Option<Box<Expr>>, bool),
    Tuple(Vec<Pat>),
    Path(Path),
    TupleStruct(Path, Vec<Pat>),
    Struct(Path, Vec<(String, Pat)>, bool),
    Or(Vec<Pat>),
    Ref(Box<Pat>, bool),
    Slice(Vec<Pat>),
}

#[derive(Clone, Debug)]
pub struct Pat {
    pub id: NodeId,
    pub pos: Pos,
    pub kind: PatKind,
}
