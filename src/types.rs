//! Static types of the hrust subset.
//!
//! References are kept in the types only as annotations (`Ty::Ref`); the unifier
//! looks through them when comparing; inferred types keep their reference levels
//! (`Tables::raw_ty`) and mismatches are reported where the expected type is
//! declared by the program (spec §1).

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum IntTy {
    I8,
    I16,
    I32,
    I64,
    Isize,
    U8,
    U16,
    U32,
    U64,
    Usize,
}

impl IntTy {
    pub fn from_name(s: &str) -> Option<IntTy> {
        Some(match s {
            "i8" => IntTy::I8,
            "i16" => IntTy::I16,
            "i32" => IntTy::I32,
            "i64" => IntTy::I64,
            "isize" => IntTy::Isize,
            "u8" => IntTy::U8,
            "u16" => IntTy::U16,
            "u32" => IntTy::U32,
            "u64" => IntTy::U64,
            "usize" => IntTy::Usize,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            IntTy::I8 => "i8",
            IntTy::I16 => "i16",
            IntTy::I32 => "i32",
            IntTy::I64 => "i64",
            IntTy::Isize => "isize",
            IntTy::U8 => "u8",
            IntTy::U16 => "u16",
            IntTy::U32 => "u32",
            IntTy::U64 => "u64",
            IntTy::Usize => "usize",
        }
    }
    pub fn signed(self) -> bool {
        matches!(self, IntTy::I8 | IntTy::I16 | IntTy::I32 | IntTy::I64 | IntTy::Isize)
    }
    pub fn bits(self) -> u32 {
        match self {
            IntTy::I8 | IntTy::U8 => 8,
            IntTy::I16 | IntTy::U16 => 16,
            IntTy::I32 | IntTy::U32 => 32,
            _ => 64,
        }
    }
    pub fn min(self) -> i128 {
        if self.signed() {
            -(1i128 << (self.bits() - 1))
        } else {
            0
        }
    }
    pub fn max(self) -> i128 {
        if self.signed() {
            (1i128 << (self.bits() - 1)) - 1
        } else {
            (1i128 << self.bits()) - 1
        }
    }
    pub fn code(self) -> u32 {
        self as u32
    }
    pub fn from_code(c: u32) -> IntTy {
        const ALL: [IntTy; 10] =
            [IntTy::I8, IntTy::I16, IntTy::I32, IntTy::I64, IntTy::Isize, IntTy::U8, IntTy::U16, IntTy::U32, IntTy::U64, IntTy::Usize];
        ALL[c as usize % 10]
    }
    /// Unsigned counterpart (for abs_diff / unsigned_abs).
    pub fn unsigned(self) -> IntTy {
        match self {
            IntTy::I8 => IntTy::U8,
            IntTy::I16 => IntTy::U16,
            IntTy::I32 => IntTy::U32,
            IntTy::I64 => IntTy::U64,
            IntTy::Isize => IntTy::Usize,
            x => x,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FloatTy {
    F32,
    F64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Con {
    String,
    Vec,
    Slice,
    Deque,
    HashMap,
    HashSet,
    BTreeMap,
    BTreeSet,
    Option,
    Result,
    Iter,
    Range,
    RangeInclusive,
    Entry,
    Ordering,
    ParseIntError,
    ParseFloatError,
    Formatter,
    FmtError,
    Rc,
    Weak,
    RefCell,
    Cell,
    Mutex,
    RwLock,
    Atomic,
    AtomicOrdering,
    Sender,
    Receiver,
    JoinHandle,
    Scope,
    Duration,
    PoisonError,
    RecvError,
    TryRecvError,
    SendError,
    JoinError,
    IoError,
    Utf8Error,
    Instant,
    SystemTime,
    SystemTimeError,
    VarError,
    Stdin,
    Stdout,
    /// `std::path::Path` (unsized, behind references), `PathBuf`, `OsStr`, `OsString`,
    /// `Cow<str>`, `path::Display`: a string in the VM
    Path,
    PathBuf,
    OsStr,
    OsString,
    CowStr,
    PathDisplay,
    StripPrefixError,
    /// `std::fs::File` (a handle in the VM), `BufReader<File>` (the same handle)
    File,
    BufReader,
    /// `std::fs::DirEntry`: (path, path for the OS)
    DirEntry,
    /// `std::fs::Metadata` / `FileType`: (is_dir, is_file, is_symlink, len)
    Metadata,
    FileType,
}

impl Con {
    pub fn name(self) -> &'static str {
        match self {
            Con::String => "String",
            Con::Vec => "Vec",
            Con::Slice => "[]",
            Con::Deque => "VecDeque",
            Con::HashMap => "HashMap",
            Con::HashSet => "HashSet",
            Con::BTreeMap => "BTreeMap",
            Con::BTreeSet => "BTreeSet",
            Con::Option => "Option",
            Con::Result => "Result",
            Con::Iter => "impl Iterator",
            Con::Range => "Range",
            Con::RangeInclusive => "RangeInclusive",
            Con::Entry => "Entry",
            Con::Ordering => "Ordering",
            Con::ParseIntError => "ParseIntError",
            Con::ParseFloatError => "ParseFloatError",
            Con::Formatter => "Formatter",
            Con::FmtError => "fmt::Error",
            Con::Rc => "Rc",
            Con::Weak => "Weak",
            Con::RefCell => "RefCell",
            Con::Cell => "Cell",
            Con::Mutex => "Mutex",
            Con::RwLock => "RwLock",
            Con::Atomic => "Atomic",
            Con::AtomicOrdering => "atomic::Ordering",
            Con::Sender => "Sender",
            Con::Receiver => "Receiver",
            Con::JoinHandle => "JoinHandle",
            Con::Scope => "Scope",
            Con::Duration => "Duration",
            Con::PoisonError => "PoisonError",
            Con::RecvError => "RecvError",
            Con::TryRecvError => "TryRecvError",
            Con::SendError => "SendError",
            Con::JoinError => "Box<dyn Any + Send>",
            Con::IoError => "io::Error",
            Con::Utf8Error => "FromUtf8Error",
            Con::Instant => "Instant",
            Con::SystemTime => "SystemTime",
            Con::SystemTimeError => "SystemTimeError",
            Con::VarError => "VarError",
            Con::Stdin => "Stdin",
            Con::Stdout => "Stdout",
            Con::Path => "Path",
            Con::PathBuf => "PathBuf",
            Con::OsStr => "OsStr",
            Con::OsString => "OsString",
            Con::CowStr => "Cow<'_, str>",
            Con::PathDisplay => "std::path::Display<'_>",
            Con::StripPrefixError => "StripPrefixError",
            Con::File => "File",
            Con::BufReader => "BufReader",
            Con::DirEntry => "DirEntry",
            Con::Metadata => "Metadata",
            Con::FileType => "FileType",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Ty {
    Var(u32),
    Int(IntTy),
    Float(FloatTy),
    Bool,
    Char,
    Str,
    Never,
    Ref(bool, Box<Ty>),
    Tuple(Vec<Ty>),
    Array(Box<Ty>, usize),
    App(Con, Vec<Ty>),
    Adt(u32),
    Fn(Vec<Ty>, Box<Ty>),
    /// Generic type parameter (checker only: the compiler substitutes it).
    Param(u32),
    /// Instance of a generic user type (checker only: the compiler monomorphizes it to `Adt`).
    Inst(u32, Vec<Ty>),
    /// Trait object `dyn Trait` (checker only).
    Dyn(u32),
}

impl Ty {
    pub fn unit() -> Ty {
        Ty::Tuple(vec![])
    }
    pub fn string() -> Ty {
        Ty::App(Con::String, vec![])
    }
    pub fn app1(c: Con, t: Ty) -> Ty {
        Ty::App(c, vec![t])
    }
    pub fn option(t: Ty) -> Ty {
        Ty::App(Con::Option, vec![t])
    }
    pub fn result(t: Ty, e: Ty) -> Ty {
        Ty::App(Con::Result, vec![t, e])
    }
    pub fn vec(t: Ty) -> Ty {
        Ty::App(Con::Vec, vec![t])
    }
    pub fn iter(t: Ty) -> Ty {
        Ty::App(Con::Iter, vec![t])
    }
    pub fn ordering() -> Ty {
        Ty::App(Con::Ordering, vec![])
    }
    pub fn usize() -> Ty {
        Ty::Int(IntTy::Usize)
    }
    pub fn is_unit(&self) -> bool {
        matches!(self, Ty::Tuple(v) if v.is_empty())
    }
    pub fn strip(&self) -> &Ty {
        let mut t = self;
        while let Ty::Ref(_, inner) = t {
            t = inner;
        }
        t
    }
}

/// Pretty-printing with adt names supplied by the caller.
pub struct TyDisplay<'a> {
    pub ty: &'a Ty,
    pub adt_names: &'a dyn Fn(u32) -> String,
    /// names of generic parameters (`'p'`) and traits (`'t'`)
    pub other_names: &'a dyn Fn(char, u32) -> String,
}

impl fmt::Display for TyDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let sub = |t: &Ty| TyDisplay { ty: t, adt_names: self.adt_names, other_names: self.other_names }.to_string();
        match self.ty {
            Ty::Var(_) => write!(f, "_"),
            Ty::Int(i) => write!(f, "{}", i.name()),
            Ty::Float(FloatTy::F32) => write!(f, "f32"),
            Ty::Float(FloatTy::F64) => write!(f, "f64"),
            Ty::Bool => write!(f, "bool"),
            Ty::Char => write!(f, "char"),
            Ty::Str => write!(f, "str"),
            Ty::Never => write!(f, "!"),
            Ty::Ref(m, t) => write!(f, "&{}{}", if *m { "mut " } else { "" }, sub(t)),
            Ty::Tuple(ts) => {
                write!(f, "(")?;
                for (i, t) in ts.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{}", sub(t))?;
                }
                if ts.len() == 1 {
                    write!(f, ",")?;
                }
                write!(f, ")")
            }
            Ty::Array(t, n) => write!(f, "[{}; {}]", sub(t), n),
            Ty::App(Con::Slice, a) => write!(f, "[{}]", sub(&a[0])),
            Ty::App(c, args) => {
                write!(f, "{}", c.name())?;
                if !args.is_empty() {
                    if *c == Con::Iter {
                        return write!(f, "<Item = {}>", sub(&args[0]));
                    }
                    write!(f, "<")?;
                    for (i, t) in args.iter().enumerate() {
                        if i > 0 {
                            write!(f, ", ")?;
                        }
                        write!(f, "{}", sub(t))?;
                    }
                    write!(f, ">")?;
                }
                Ok(())
            }
            Ty::Adt(id) => write!(f, "{}", (self.adt_names)(*id)),
            Ty::Param(id) => write!(f, "{}", (self.other_names)('p', *id)),
            Ty::Dyn(id) => write!(f, "dyn {}", (self.other_names)('t', *id)),
            Ty::Inst(id, args) => {
                write!(f, "{}<", (self.adt_names)(*id))?;
                for (i, t) in args.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{}", sub(t))?;
                }
                write!(f, ">")
            }
            Ty::Fn(ps, r) => {
                write!(f, "fn(")?;
                for (i, t) in ps.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{}", sub(t))?;
                }
                write!(f, ")")?;
                if !r.is_unit() {
                    write!(f, " -> {}", sub(r))?;
                }
                Ok(())
            }
        }
    }
}
