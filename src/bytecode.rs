//! Register bytecode: typed opcodes, functions, program.

use crate::ast::{Count, FmtSpec};
use crate::check::AdtDef;
use crate::diag::Pos;
use crate::types::{FloatTy, IntTy, Ty};
use crate::vm::NativeFn;

pub type Reg = u32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    And,
    Or,
    Xor,
    Shl,
    Shr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

/// Primitive kinds for `as` casts: 0..=9 IntTy codes, 10 f32, 11 f64, 12 char, 13 bool.
pub type Prim = u8;
pub const P_F32: Prim = 10;
pub const P_F64: Prim = 11;
pub const P_CHAR: Prim = 12;
pub const P_BOOL: Prim = 13;

#[derive(Clone, Copy, Debug)]
pub enum Op {
    Fuel(u32),
    Const(Reg, u32),
    Int(Reg, i64),
    Unit(Reg),
    Move(Reg, Reg),
    Take(Reg, Reg),
    Load(Reg, Reg),
    IBin(IntOp, IntTy, Reg, Reg, Reg),
    /// integer op with an immediate right operand
    IBinK(IntOp, IntTy, Reg, Reg, i32),
    /// wrapping add/sub/mul (`wrapping_*` methods)
    IBinW(IntOp, IntTy, Reg, Reg, Reg),
    /// jump to target unless `a <op> b` (fused compare + branch)
    JmpICmpNot(CmpOp, IntTy, Reg, Reg, u32),
    JmpICmpKNot(CmpOp, IntTy, Reg, i32, u32),
    /// float compare-and-branch: jump to the target when `a op b` equals the flag
    /// (NaN compares false except `!=`), `K`: `b` is a float constant
    JmpFCmp(CmpOp, bool, Reg, Reg, u32),
    JmpFCmpK(CmpOp, bool, Reg, u32, u32),
    /// jump when `a op b` on chars equals `when`
    JmpCCmp(CmpOp, bool, Reg, Reg, u32),
    /// jump when `a op 'k'` (k: a code point) equals `when`
    JmpCCmpK(CmpOp, bool, Reg, u32, u32),
    /// jump unless `a op v.len()` (unsigned): the condition of an index loop
    JmpLenNot(CmpOp, Reg, Reg, u32),
    FBin(IntOp, FloatTy, Reg, Reg, Reg),
    ICmp(CmpOp, IntTy, Reg, Reg, Reg),
    FCmp(CmpOp, Reg, Reg, Reg),
    VCmp(CmpOp, Reg, Reg, Reg),
    INeg(IntTy, Reg, Reg),
    FNeg(Reg, Reg),
    Not(Reg, Reg),
    INot(IntTy, Reg, Reg),
    Cast(Prim, Prim, Reg, Reg),
    StrAdd(Reg, Reg, Reg),
    Jmp(u32),
    JmpIf(Reg, u32),
    JmpIfNot(Reg, u32),
    Call(u32, Reg, u32, Reg),
    /// borrow-by-swap call of a `&mut self` method returning no borrow:
    /// `(func, args, n, dst, recv)`. The receiver value is taken out of the
    /// place `recv` refers to (or out of `recv` itself when it holds the
    /// value) into argument 0, and put back when the callee returns.
    CallSwap(u32, Reg, u32, Reg, Reg),
    CallValue(Reg, Reg, u32, Reg),
    Native(u32, Reg, u32, Reg, u32),
    Ret(Reg),
    MakeTuple(Reg, Reg, u32),
    MakeVec(Reg, Reg, u32),
    MakeEnum(Reg, u32, Reg, u32),
    Variant(Reg, u32),
    /// flags: 1 = write captures back after each call, 2 = owns its captures
    MakeClosure(Reg, u32, Reg, u32, u8),
    FuncRef(Reg, u32),
    Field(Reg, Reg, u32),
    Proj(Reg, Reg, u32),
    ProjDeref(Reg, Reg),
    /// follow `&mut` references only (`&e`): an `Rc` stays an `Rc`
    Unref(Reg, Reg),
    /// release ownership held by a register (scope end): Rc counts, drops
    Drop(Reg),
    Tag(Reg, Reg),
    IsTag(Reg, Reg, u32),
    Index(Reg, Reg, Reg),
    ProjIndex(Reg, Reg, u32, bool),
    ProjSlice(Reg, Reg, u32, u32),
    Len(Reg, Reg),
    RefLocal(Reg, Reg),
    RefField(Reg, Reg, u32),
    RefIndex(Reg, Reg, Reg),
    StoreRef(Reg, Reg),
    /// P3: `TakeElem(d, v, i)` moves element `i` of the Vec in `v` into `d`,
    /// leaving `()`; `PutElem(v, i, s)` moves it back (lowered `iter_mut` loops)
    TakeElem(Reg, Reg, Reg),
    PutElem(Reg, Reg, Reg),
    /// store into field of a local (or of what the local refers to)
    SetField(Reg, u32, Reg),
    Format(Reg, u32, Reg),
    Print(Reg, bool),
    Panic(Reg),
    IntoIter(Reg, Reg, u32),
    IterNext(Reg, Reg, u32),
    Unreachable,
    // ---- specialized forms, produced only by `specialize` (P1). `S` is
    // i64/isize, `U` u64/usize; checked arithmetic panics exactly like `IBin`.
    /// f64 arithmetic
    FAdd(Reg, Reg, Reg),
    FSub(Reg, Reg, Reg),
    FMul(Reg, Reg, Reg),
    FDiv(Reg, Reg, Reg),
    AddS(Reg, Reg, Reg),
    SubS(Reg, Reg, Reg),
    MulS(Reg, Reg, Reg),
    AddU(Reg, Reg, Reg),
    SubU(Reg, Reg, Reg),
    MulU(Reg, Reg, Reg),
    AddSK(Reg, Reg, i32),
    SubSK(Reg, Reg, i32),
    AddUK(Reg, Reg, i32),
    SubUK(Reg, Reg, i32),
    MulSK(Reg, Reg, i32),
    MulUK(Reg, Reg, i32),
    /// i32 (the default integer type) add/sub
    Add32(Reg, Reg, Reg),
    Sub32(Reg, Reg, Reg),
    Add32K(Reg, Reg, i32),
    Sub32K(Reg, Reg, i32),
    /// `a % k` for u64/usize with `k > 0`
    RemUK(Reg, Reg, i32),
    /// wrapping add/sub/mul of 64-bit integers (same bits for i64 and u64)
    WAdd64(Reg, Reg, Reg),
    WSub64(Reg, Reg, Reg),
    WMul64(Reg, Reg, Reg),
    /// `JmpXx(a, b, target)`: jump if `a xx b`. `S` compares as signed — right
    /// for every integer type except u64/usize (canonical forms are sign- or
    /// zero-extended), `U` as unsigned; `Eq`/`Ne` work for every integer type.
    JmpEq(Reg, Reg, u32),
    JmpNe(Reg, Reg, u32),
    JmpLtS(Reg, Reg, u32),
    JmpLeS(Reg, Reg, u32),
    JmpGtS(Reg, Reg, u32),
    JmpGeS(Reg, Reg, u32),
    JmpLtU(Reg, Reg, u32),
    JmpLeU(Reg, Reg, u32),
    JmpGtU(Reg, Reg, u32),
    JmpGeU(Reg, Reg, u32),
    JmpEqK(Reg, i32, u32),
    JmpNeK(Reg, i32, u32),
    JmpLtSK(Reg, i32, u32),
    JmpLeSK(Reg, i32, u32),
    JmpGtSK(Reg, i32, u32),
    JmpGeSK(Reg, i32, u32),
    JmpLtUK(Reg, i32, u32),
    JmpLeUK(Reg, i32, u32),
    JmpGtUK(Reg, i32, u32),
    JmpGeUK(Reg, i32, u32),
}

#[derive(Clone, Debug)]
pub enum FmtPiece {
    Lit(String),
    Arg { arg: u32, spec: FmtSpec, ty: u32 },
}

#[derive(Clone, Debug)]
pub struct FmtDesc {
    pub pieces: Vec<FmtPiece>,
}

impl FmtDesc {
    pub fn count_args(c: &Option<Count>) -> Option<u32> {
        match c {
            Some(Count::Arg(k)) => Some(*k as u32),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Function {
    pub name: String,
    pub nparams: u32,
    pub nregs: u32,
    pub code: Vec<Op>,
    pub spans: Vec<Pos>,
    /// registers that may hold a heap value; `Ret` resets only these
    /// (filled by `specialize::heap_regs`; empty = not computed yet)
    pub heap_regs: Option<Vec<u32>>,
    /// bit i: parameter i has a scalar type (set by the compiler)
    pub scalar_params: u64,
    /// the return type is a scalar (set by the compiler)
    pub scalar_ret: bool,
}

pub enum Constant {
    Bool(bool),
    Float(f64),
    Char(char),
    Str(String),
}

pub struct Program {
    pub funcs: Vec<Function>,
    pub consts: Vec<Constant>,
    pub fmts: Vec<FmtDesc>,
    pub types: Vec<Ty>,
    pub natives: Vec<(String, NativeFn)>,
    pub adts: Vec<AdtDef>,
    pub main: u32,
    pub main_returns_result: bool,
    pub main_err_ty: u32,
    pub file: String,
    /// all source files: `files[0] == file`, then module files (`Pos::file`)
    pub files: Vec<String>,
    /// source text of each file (snapshots carry the program with them)
    pub sources: Vec<String>,
}

impl Op {
    /// Highest register (exclusive) touched by the instruction, for load-time verification.
    pub fn reg_bound(&self) -> u32 {
        use Op::*;
        let m = |xs: &[u32]| xs.iter().map(|x| x + 1).max().unwrap_or(0);
        match *self {
            Fuel(_) | Jmp(_) | Unreachable => 0,
            Const(d, _) | Int(d, _) | Unit(d) | Variant(d, _) | FuncRef(d, _) | Drop(d) => m(&[d]),
            Unref(a, b) => m(&[a, b]),
            Move(a, b)
            | Take(a, b)
            | Load(a, b)
            | FNeg(a, b)
            | Not(a, b)
            | ProjDeref(a, b)
            | Tag(a, b)
            | Len(a, b)
            | RefLocal(a, b)
            | StoreRef(a, b) => m(&[a, b]),
            INeg(_, a, b) | INot(_, a, b) | Cast(_, _, a, b) => m(&[a, b]),
            IBin(_, _, d, a, b) | FBin(_, _, d, a, b) | ICmp(_, _, d, a, b) => m(&[d, a, b]),
            IBinK(_, _, d, a, _) => m(&[d, a]),
            IBinW(_, _, d, a, b) => m(&[d, a, b]),
            JmpICmpNot(_, _, a, b, _) => m(&[a, b]),
            JmpICmpKNot(_, _, a, _, _) => m(&[a]),
            JmpFCmp(_, _, a, b, _) => m(&[a, b]),
            JmpFCmpK(_, _, a, _, _) => m(&[a]),
            JmpCCmp(_, _, a, b, _) => m(&[a, b]),
            JmpCCmpK(_, _, a, _, _) => m(&[a]),
            JmpLenNot(_, a, v, _) => m(&[a, v]),
            FAdd(d, a, b) | FSub(d, a, b) | FMul(d, a, b) | FDiv(d, a, b) => m(&[d, a, b]),
            FCmp(_, d, a, b) | VCmp(_, d, a, b) | StrAdd(d, a, b) | Index(d, a, b) | RefIndex(d, a, b) => m(&[d, a, b]),
            TakeElem(d, a, b) | PutElem(d, a, b) => m(&[d, a, b]),
            JmpIf(c, _) | JmpIfNot(c, _) | Ret(c) | Print(c, _) | Panic(c) => m(&[c]),
            Call(_, a, n, d) => m(&[d]).max(a + n),
            CallSwap(_, a, n, d, s) => m(&[d, s]).max(a + n),
            CallValue(f, a, n, d) => m(&[f, d]).max(a + n),
            Native(_, a, n, d, _) => m(&[d]).max(a + n),
            MakeTuple(d, b, n) | MakeVec(d, b, n) | MakeEnum(d, _, b, n) | MakeClosure(d, _, b, n, _) => m(&[d]).max(b + n),
            SetField(d, _, s) => m(&[d, s]),
            Field(d, s, _) | Proj(d, s, _) | IsTag(d, s, _) | ProjIndex(d, s, _, _) | ProjSlice(d, s, _, _) | RefField(d, s, _) => {
                m(&[d, s])
            }
            Format(d, _, a) => m(&[d, a]),
            IntoIter(d, s, _) => m(&[d, s]),
            IterNext(d, s, _) => m(&[d, s]),
            AddS(d, a, b) | SubS(d, a, b) | MulS(d, a, b) | AddU(d, a, b) | SubU(d, a, b) | MulU(d, a, b) => m(&[d, a, b]),
            WAdd64(d, a, b) | WSub64(d, a, b) | WMul64(d, a, b) | Add32(d, a, b) | Sub32(d, a, b) => m(&[d, a, b]),
            Add32K(d, a, _) | Sub32K(d, a, _) => m(&[d, a]),
            AddSK(d, a, _) | SubSK(d, a, _) | AddUK(d, a, _) | SubUK(d, a, _) | RemUK(d, a, _) | MulSK(d, a, _) | MulUK(d, a, _) => {
                m(&[d, a])
            }
            JmpEq(a, b, _)
            | JmpNe(a, b, _)
            | JmpLtS(a, b, _)
            | JmpLeS(a, b, _)
            | JmpGtS(a, b, _)
            | JmpGeS(a, b, _)
            | JmpLtU(a, b, _)
            | JmpLeU(a, b, _)
            | JmpGtU(a, b, _)
            | JmpGeU(a, b, _) => m(&[a, b]),
            JmpEqK(a, _, _)
            | JmpNeK(a, _, _)
            | JmpLtSK(a, _, _)
            | JmpLeSK(a, _, _)
            | JmpGtSK(a, _, _)
            | JmpGeSK(a, _, _)
            | JmpLtUK(a, _, _)
            | JmpLeUK(a, _, _)
            | JmpGtUK(a, _, _)
            | JmpGeUK(a, _, _) => m(&[a]),
        }
    }
}
