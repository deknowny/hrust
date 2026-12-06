//! P1: rewrite generic integer opcodes into forms specialized by operation
//! and type, so the VM's hot loop does no runtime `match` on `IntOp`/`IntTy`.
//! A pure bytecode-to-bytecode pass: instruction count and positions do not
//! change (jump targets, spans and fuel stay valid).

use crate::bytecode::{CmpOp, IntOp, Op, Program};
use crate::types::{FloatTy, IntTy};

fn is_s64(t: IntTy) -> bool {
    matches!(t, IntTy::I64 | IntTy::Isize)
}

fn is_u64(t: IntTy) -> bool {
    matches!(t, IntTy::U64 | IntTy::Usize)
}

/// Comparison that holds when the generic `JmpICmpNot(o, ..)` jumps.
fn negate(o: CmpOp) -> CmpOp {
    match o {
        CmpOp::Eq => CmpOp::Ne,
        CmpOp::Ne => CmpOp::Eq,
        CmpOp::Lt => CmpOp::Ge,
        CmpOp::Le => CmpOp::Gt,
        CmpOp::Gt => CmpOp::Le,
        CmpOp::Ge => CmpOp::Lt,
    }
}

fn op(o: Op) -> Op {
    use Op::*;
    match o {
        IBin(io, t, d, a, b) if is_s64(t) => match io {
            IntOp::Add => AddS(d, a, b),
            IntOp::Sub => SubS(d, a, b),
            IntOp::Mul => MulS(d, a, b),
            _ => o,
        },
        IBin(io, t, d, a, b) if is_u64(t) => match io {
            IntOp::Add => AddU(d, a, b),
            IntOp::Sub => SubU(d, a, b),
            IntOp::Mul => MulU(d, a, b),
            _ => o,
        },
        FBin(fo, FloatTy::F64, d, a, b) => match fo {
            IntOp::Add => FAdd(d, a, b),
            IntOp::Sub => FSub(d, a, b),
            IntOp::Mul => FMul(d, a, b),
            IntOp::Div => FDiv(d, a, b),
            _ => o,
        },
        IBin(IntOp::Add, IntTy::I32, d, a, b) => Add32(d, a, b),
        IBin(IntOp::Sub, IntTy::I32, d, a, b) => Sub32(d, a, b),
        IBinK(IntOp::Add, IntTy::I32, d, a, k) => Add32K(d, a, k),
        IBinK(IntOp::Sub, IntTy::I32, d, a, k) => Sub32K(d, a, k),
        IBinK(io, t, d, a, k) if is_s64(t) => match io {
            IntOp::Add => AddSK(d, a, k),
            IntOp::Sub => SubSK(d, a, k),
            IntOp::Mul => MulSK(d, a, k),
            _ => o,
        },
        IBinK(io, t, d, a, k) if is_u64(t) => match io {
            IntOp::Add => AddUK(d, a, k),
            IntOp::Sub => SubUK(d, a, k),
            IntOp::Mul => MulUK(d, a, k),
            IntOp::Rem if k > 0 => RemUK(d, a, k),
            _ => o,
        },
        IBinW(io, t, d, a, b) if is_s64(t) || is_u64(t) => match io {
            IntOp::Add => WAdd64(d, a, b),
            IntOp::Sub => WSub64(d, a, b),
            IntOp::Mul => WMul64(d, a, b),
            _ => o,
        },
        JmpICmpNot(c, t, a, b, j) => match (negate(c), is_u64(t)) {
            (CmpOp::Eq, _) => JmpEq(a, b, j),
            (CmpOp::Ne, _) => JmpNe(a, b, j),
            (CmpOp::Lt, false) => JmpLtS(a, b, j),
            (CmpOp::Le, false) => JmpLeS(a, b, j),
            (CmpOp::Gt, false) => JmpGtS(a, b, j),
            (CmpOp::Ge, false) => JmpGeS(a, b, j),
            (CmpOp::Lt, true) => JmpLtU(a, b, j),
            (CmpOp::Le, true) => JmpLeU(a, b, j),
            (CmpOp::Gt, true) => JmpGtU(a, b, j),
            (CmpOp::Ge, true) => JmpGeU(a, b, j),
        },
        JmpICmpKNot(c, t, a, k, j) => match (negate(c), is_u64(t)) {
            (CmpOp::Eq, _) => JmpEqK(a, k, j),
            (CmpOp::Ne, _) => JmpNeK(a, k, j),
            (CmpOp::Lt, false) => JmpLtSK(a, k, j),
            (CmpOp::Le, false) => JmpLeSK(a, k, j),
            (CmpOp::Gt, false) => JmpGtSK(a, k, j),
            (CmpOp::Ge, false) => JmpGeSK(a, k, j),
            (CmpOp::Lt, true) => JmpLtUK(a, k, j),
            (CmpOp::Le, true) => JmpLeUK(a, k, j),
            (CmpOp::Gt, true) => JmpGtUK(a, k, j),
            (CmpOp::Ge, true) => JmpGeUK(a, k, j),
        },
        _ => o,
    }
}

pub fn run(prog: &mut Program) {
    for f in prog.funcs.iter_mut() {
        for o in f.code.iter_mut() {
            *o = op(*o);
        }
    }
    heap_regs(prog);
}

/// How an instruction writes its destination register.
enum Write {
    /// always a scalar (`Unit`, `bool`, integer, float, `char`)
    Scalar(u32),
    /// a copy of another register
    Copy(u32, u32),
    /// anything
    Any(u32),
}

fn write_of(o: &Op) -> Option<Write> {
    use Op::*;
    use Write::*;
    Some(match *o {
        Int(d, _) | Unit(d) => Scalar(d),
        IBin(_, _, d, _, _) | IBinK(_, _, d, _, _) | IBinW(_, _, d, _, _) | FBin(_, _, d, _, _) => Scalar(d),
        ICmp(_, _, d, _, _) | FCmp(_, d, _, _) | VCmp(_, d, _, _) => Scalar(d),
        INeg(_, d, _) | FNeg(d, _) | Not(d, _) | INot(_, d, _) | Cast(_, _, d, _) => Scalar(d),
        Tag(d, _) | IsTag(d, _, _) | Len(d, _) => Scalar(d),
        AddS(d, _, _) | SubS(d, _, _) | MulS(d, _, _) | AddU(d, _, _) | SubU(d, _, _) | MulU(d, _, _) => Scalar(d),
        AddSK(d, _, _) | SubSK(d, _, _) | AddUK(d, _, _) | SubUK(d, _, _) | RemUK(d, _, _) | MulSK(d, _, _) | MulUK(d, _, _) => Scalar(d),
        WAdd64(d, _, _) | WSub64(d, _, _) | WMul64(d, _, _) => Scalar(d),
        FAdd(d, _, _) | FSub(d, _, _) | FMul(d, _, _) | FDiv(d, _, _) => Scalar(d),
        Add32(d, _, _) | Sub32(d, _, _) | Add32K(d, _, _) | Sub32K(d, _, _) => Scalar(d),
        Move(d, s) | Take(d, s) => Copy(d, s),
        Const(d, _) | Load(d, _) | StrAdd(d, _, _) | Variant(d, _) | FuncRef(d, _) => Any(d),
        Call(_, _, _, d) | CallSwap(_, _, _, d, _) | CallValue(_, _, _, d) | Native(_, _, _, d, _) => Any(d),
        MakeTuple(d, _, _) | MakeVec(d, _, _) | MakeEnum(d, _, _, _) | MakeClosure(d, _, _, _, _) => Any(d),
        Field(d, _, _) | Proj(d, _, _) | ProjDeref(d, _) | Unref(d, _) | Index(d, _, _) => Any(d),
        ProjIndex(d, _, _, _) | ProjSlice(d, _, _, _) | RefLocal(d, _) | RefField(d, _, _) | RefIndex(d, _, _) => Any(d),
        TakeElem(d, _, _) => Any(d),
        Format(d, _, _) | IntoIter(d, _, _) | IterNext(d, _, _) | SetField(d, _, _) => Any(d),
        // no register written (Drop only resets to Unit)
        Fuel(_) | Jmp(_) | JmpIf(..) | JmpIfNot(..) | JmpICmpNot(..) | JmpICmpKNot(..) | JmpFCmp(..) | JmpFCmpK(..) | JmpCCmp(..)
        | JmpCCmpK(..) | JmpLenNot(..) | Ret(_) | Print(..) | Panic(_) | Drop(_) | StoreRef(..) | PutElem(..) | Unreachable => return None,
        JmpEq(..) | JmpNe(..) | JmpLtS(..) | JmpLeS(..) | JmpGtS(..) | JmpGeS(..) | JmpLtU(..) | JmpLeU(..) | JmpGtU(..) | JmpGeU(..) => {
            return None
        }
        JmpEqK(..) | JmpNeK(..) | JmpLtSK(..) | JmpLeSK(..) | JmpGtSK(..) | JmpGeSK(..) | JmpLtUK(..) | JmpLeUK(..) | JmpGtUK(..)
        | JmpGeUK(..) => return None,
    })
}

/// P2: find the registers of each function that only ever hold scalars, so
/// `Ret` does not have to scan the whole frame. A register is scalar when
/// every write to it produces a scalar (or copies a scalar register), it is
/// not a parameter or closure capture, and no reference to it is taken.
/// A call's callee window overlaps the caller's registers from the argument
/// base on; the callee resets its own heap registers when it returns, so only
/// scalars are left behind there.
pub fn heap_regs(prog: &mut Program) {
    let scalar_ret: Vec<bool> = prog.funcs.iter().map(|f| f.scalar_ret).collect();
    let mut nenv = vec![0u32; prog.funcs.len()];
    for f in &prog.funcs {
        for o in &f.code {
            if let Op::MakeClosure(_, func, _, n, _) = *o {
                let e = &mut nenv[func as usize];
                *e = (*e).max(n);
            }
        }
    }
    for (fi, f) in prog.funcs.iter_mut().enumerate() {
        let n = f.nregs as usize;
        // 0 = never written, 1 = scalar, 2 = heap
        let mut kind = vec![0u8; n];
        let fixed = (f.nparams + nenv[fi]) as usize;
        for (i, k) in kind.iter_mut().take(fixed.min(n)).enumerate() {
            let scalar_param = i < f.nparams as usize && i < 64 && f.scalar_params & (1 << i) != 0;
            *k = if scalar_param { 1 } else { 2 };
        }
        let mut copies = vec![];
        for o in &f.code {
            match o {
                Op::RefLocal(_, s) | Op::RefField(_, s, _) | Op::RefIndex(_, s, _) => {
                    if let Some(k) = kind.get_mut(*s as usize) {
                        *k = 2;
                    }
                }
                _ => {}
            }
            let w = match *o {
                Op::Call(func, _, _, d) if scalar_ret.get(func as usize) == Some(&true) => Some(Write::Scalar(d)),
                Op::CallSwap(func, _, _, d, s) => {
                    // the receiver is put back into `s` when it held the value itself
                    if let Some(k) = kind.get_mut(s as usize) {
                        *k = 2;
                    }
                    if scalar_ret.get(func as usize) == Some(&true) {
                        Some(Write::Scalar(d))
                    } else {
                        Some(Write::Any(d))
                    }
                }
                _ => write_of(o),
            };
            match w {
                Some(Write::Scalar(d)) => {
                    if let Some(k) = kind.get_mut(d as usize) {
                        *k = (*k).max(1);
                    }
                }
                Some(Write::Any(d)) => {
                    if let Some(k) = kind.get_mut(d as usize) {
                        *k = 2;
                    }
                }
                Some(Write::Copy(d, s)) => copies.push((d as usize, s as usize)),
                None => {}
            }
        }
        // a copy of a heap (or unknown) register is heap
        loop {
            let mut changed = false;
            for &(d, s) in &copies {
                let ks = kind.get(s).copied().unwrap_or(2);
                let ks = if ks == 0 { 2 } else { ks };
                if d < n && ks == 2 && kind[d] != 2 {
                    kind[d] = 2;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        for &(d, _) in &copies {
            if d < n && kind[d] == 0 {
                kind[d] = 1;
            }
        }
        // registers never written here can still hold a callee's leftovers
        // (scalars) — or, if never written at all, nothing; treat 0 as heap
        // only when it is read somewhere we cannot see, which cannot happen,
        // so 0 stays "nothing to reset"
        f.heap_regs = Some((0..n as u32).filter(|&r| kind[r as usize] == 2).collect());
    }
}
