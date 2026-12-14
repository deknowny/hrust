//! `format!` machinery: Display / Debug / numeric formats, padding, `{:#?}`.

use std::rc::Rc;

use crate::ast::{Align, Count, FmtKind, FmtSpec};
use crate::bytecode::FmtPiece;
use crate::check::FieldsKind;
use crate::iter::IterObj;
use crate::types::{Con, FloatTy, IntTy, Ty};
use crate::value::*;
use crate::vm::{type_err, widen, Trap, VResult, Vm};

pub fn plain_spec(kind: FmtKind) -> FmtSpec {
    FmtSpec { fill: ' ', align: None, plus: false, alt: false, zero: false, width: None, prec: None, kind }
}

/// Resolved spec (counts evaluated).
#[derive(Clone, Debug)]
pub struct Spec {
    pub fill: char,
    pub align: Option<Align>,
    pub plus: bool,
    pub alt: bool,
    pub zero: bool,
    pub width: Option<usize>,
    pub prec: Option<usize>,
    pub kind: FmtKind,
}

impl Spec {
    pub fn plain(kind: FmtKind) -> Spec {
        Spec { fill: ' ', align: None, plus: false, alt: false, zero: false, width: None, prec: None, kind }
    }
}

fn pad(s: &str, spec: &Spec, default_right: bool) -> String {
    let w = match spec.width {
        Some(w) => w,
        None => return s.to_string(),
    };
    let n = s.chars().count();
    if n >= w {
        return s.to_string();
    }
    let fillc = w - n;
    let align = spec.align.unwrap_or(if default_right { Align::Right } else { Align::Left });
    let (l, r) = match align {
        Align::Left => (0, fillc),
        Align::Right => (fillc, 0),
        Align::Center => (fillc / 2, fillc - fillc / 2),
    };
    let mut out = String::with_capacity(s.len() + fillc);
    for _ in 0..l {
        out.push(spec.fill);
    }
    out.push_str(s);
    for _ in 0..r {
        out.push(spec.fill);
    }
    out
}

/// Numbers: sign-aware zero padding.
fn pad_num(neg: bool, prefix: &str, digits: &str, spec: &Spec) -> String {
    let sign = if neg {
        "-"
    } else if spec.plus {
        "+"
    } else {
        ""
    };
    if spec.zero {
        if let Some(w) = spec.width {
            let len = sign.len() + prefix.len() + digits.chars().count();
            let zeros = w.saturating_sub(len);
            return format!("{}{}{}{}", sign, prefix, "0".repeat(zeros), digits);
        }
    }
    pad(&format!("{}{}{}", sign, prefix, digits), spec, true)
}

fn float_digits(x: f64, ft: FloatTy, prec: Option<usize>, debug: bool) -> String {
    let a = x.abs();
    match (ft, prec) {
        (FloatTy::F32, Some(p)) => format!("{:.*}", p, a as f32),
        (FloatTy::F64, Some(p)) => format!("{:.*}", p, a),
        (FloatTy::F32, None) => {
            if debug {
                format!("{:?}", a as f32)
            } else {
                format!("{}", a as f32)
            }
        }
        (FloatTy::F64, None) => {
            if debug {
                format!("{:?}", a)
            } else {
                format!("{}", a)
            }
        }
    }
}

fn fmt_float(x: f64, ft: FloatTy, spec: &Spec, debug: bool) -> String {
    if x.is_nan() {
        return pad("NaN", spec, true);
    }
    let neg = x.is_sign_negative();
    let digits = float_digits(x, ft, spec.prec, debug);
    pad_num(neg, "", &digits, spec)
}

fn is_plain_display(s: &FmtSpec) -> bool {
    s.kind == FmtKind::Display && s.width.is_none() && s.prec.is_none() && !s.plus && !s.alt && !s.zero
}

/// Append `{}` of a scalar or string value without intermediate strings;
/// false when the value needs the general path.
fn push_plain(out: &mut String, v: &Value, t: &Ty) -> bool {
    match (v, t) {
        (Value::Int(x), Ty::Int(it)) => {
            push_dec(out, widen(*it, *x));
            true
        }
        (Value::Str(h), Ty::Str | Ty::App(Con::String, _)) => {
            out.push_str(&h.s);
            true
        }
        (Value::Char(c), Ty::Char) => {
            out.push(*c);
            true
        }
        (Value::Bool(b), Ty::Bool) => {
            out.push_str(if *b { "true" } else { "false" });
            true
        }
        _ => false,
    }
}

const DIGIT_PAIRS: &[u8; 200] = b"0001020304050607080910111213141516171819\
2021222324252627282930313233343536373839\
4041424344454647484950515253545556575859\
6061626364656667686970717273747576777879\
8081828384858687888990919293949596979899";

/// Decimal digits of an integer (the value of an `i64`/`u64` register, so the
/// magnitude fits in a `u64`).
fn push_dec(out: &mut String, w: i128) {
    let mut buf = [0u8; 24];
    let mut i = buf.len();
    let mut u = w.unsigned_abs() as u64;
    while u >= 100 {
        let k = (u % 100) as usize * 2;
        u /= 100;
        i -= 2;
        buf[i] = DIGIT_PAIRS[k];
        buf[i + 1] = DIGIT_PAIRS[k + 1];
    }
    if u >= 10 {
        let k = u as usize * 2;
        i -= 2;
        buf[i] = DIGIT_PAIRS[k];
        buf[i + 1] = DIGIT_PAIRS[k + 1];
    } else {
        i -= 1;
        buf[i] = b'0' + u as u8;
    }
    if w < 0 {
        i -= 1;
        buf[i] = b'-';
    }
    // ASCII digits and '-' only
    out.push_str(std::str::from_utf8(&buf[i..]).unwrap_or_default());
}

fn fmt_int(x: i64, t: IntTy, spec: &Spec) -> String {
    let w = widen(t, x);
    match spec.kind {
        FmtKind::LowerHex | FmtKind::UpperHex | FmtKind::Octal | FmtKind::Binary => {
            let bits = t.bits();
            let u = if bits == 64 { x as u64 } else { (x as u64) & ((1u64 << bits) - 1) };
            let (digits, prefix) = match spec.kind {
                FmtKind::LowerHex => (format!("{:x}", u), "0x"),
                FmtKind::UpperHex => (format!("{:X}", u), "0x"),
                FmtKind::Octal => (format!("{:o}", u), "0o"),
                _ => (format!("{:b}", u), "0b"),
            };
            pad_num(false, if spec.alt { prefix } else { "" }, &digits, spec)
        }
        FmtKind::LowerExp | FmtKind::UpperExp => {
            let s = match spec.prec {
                Some(p) => format!("{:.*e}", p, w.unsigned_abs()),
                None => format!("{:e}", w.unsigned_abs()),
            };
            let s = if spec.kind == FmtKind::UpperExp { s.to_uppercase() } else { s };
            pad_num(w < 0, "", &s, spec)
        }
        _ => pad_num(w < 0, "", &w.unsigned_abs().to_string(), spec),
    }
}

fn indent(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    out.push_str("    ");
    for c in s.chars() {
        out.push(c);
        if c == '\n' {
            out.push_str("    ");
        }
    }
    out
}

pub const PARSE_INT_KINDS: [&str; 5] = ["Empty", "InvalidDigit", "PosOverflow", "NegOverflow", "Zero"];
pub const PARSE_INT_MSGS: [&str; 5] = [
    "cannot parse integer from empty string",
    "invalid digit found in string",
    "number too large to fit in target type",
    "number too small to fit in target type",
    "number would be zero for non-zero type",
];

impl<'p> Vm<'p> {
    pub fn format(&mut self, fi: u32, args_abs: usize) -> VResult<String> {
        let prog: &'p crate::bytecode::Program = self.prog;
        let desc = &prog.fmts[fi as usize];
        let cap: usize = desc
            .pieces
            .iter()
            .map(|p| match p {
                FmtPiece::Lit(s) => s.len(),
                FmtPiece::Arg { .. } => 12,
            })
            .sum();
        let mut out = String::with_capacity(cap);
        for p in &desc.pieces {
            match p {
                FmtPiece::Lit(s) => out.push_str(s),
                // P6: `{}` of a number, string, char or bool goes straight into `out`
                FmtPiece::Arg { arg, spec, ty }
                    if is_plain_display(spec) && push_plain(&mut out, &self.stack[args_abs + *arg as usize], &prog.types[*ty as usize]) => {
                }
                FmtPiece::Arg { arg, spec, ty } => {
                    let v = self.deref(&self.stack[args_abs + *arg as usize])?;
                    let count = |vm: &Vm, c: &Option<Count>| -> VResult<Option<usize>> {
                        Ok(match c {
                            None => None,
                            Some(Count::Lit(n)) => Some(*n),
                            Some(Count::Arg(k)) => match vm.deref(&vm.stack[args_abs + *k])? {
                                Value::Int(i) => Some(i as usize),
                                v => return Err(type_err("usize", &v)),
                            },
                        })
                    };
                    let rs = Spec {
                        fill: spec.fill,
                        align: spec.align,
                        plus: spec.plus,
                        alt: spec.alt,
                        zero: spec.zero,
                        width: count(self, &spec.width)?,
                        prec: count(self, &spec.prec)?,
                        kind: spec.kind,
                    };
                    let t = &prog.types[*ty as usize];
                    let s = self.fmt_value(&v, t, &rs)?;
                    out.push_str(&s);
                }
            }
        }
        self.charge(out.len() as u64 / 8)?;
        if !mem_fits(out.len() as u64) {
            return Err(Trap { kind: crate::vm::TrapKind::Memory, pos: None });
        }
        Ok(out)
    }

    pub fn fmt_value(&mut self, v: &Value, t: &Ty, spec: &Spec) -> VResult<String> {
        match spec.kind {
            FmtKind::Display => self.display(v, t, spec),
            FmtKind::Debug => self.debug(v, t, spec),
            _ => match (v, t) {
                (Value::Int(x), Ty::Int(it)) => Ok(fmt_int(*x, *it, spec)),
                (Value::Float(x), Ty::Float(ft)) => {
                    let mut s = match spec.prec {
                        Some(p) => format!("{:.*e}", p, x.abs()),
                        None => {
                            if *ft == FloatTy::F32 {
                                format!("{:e}", (*x as f32).abs())
                            } else {
                                format!("{:e}", x.abs())
                            }
                        }
                    };
                    if spec.kind == FmtKind::UpperExp {
                        s = s.to_uppercase();
                    }
                    Ok(pad_num(x.is_sign_negative(), "", &s, spec))
                }
                _ => Err(Trap::internal("bad numeric format")),
            },
        }
    }

    pub fn display_string(&mut self, v: &Value, t: &Ty) -> VResult<String> {
        self.display(v, t, &Spec::plain(FmtKind::Display))
    }

    fn display(&mut self, v: &Value, t: &Ty, spec: &Spec) -> VResult<String> {
        let v = self.deref(v)?;
        if let Ty::App(Con::Rc, a) = t {
            return self.display(&v, &a[0], spec);
        }
        Ok(match (&v, t) {
            (Value::Int(x), Ty::Int(it)) => fmt_int(*x, *it, spec),
            (Value::Float(x), Ty::Float(ft)) => fmt_float(*x, *ft, spec, false),
            (Value::Bool(b), _) => pad(if *b { "true" } else { "false" }, spec, false),
            (Value::Char(c), _) => pad(&c.to_string(), spec, false),
            (Value::Str(s), _) => match spec.prec {
                Some(p) => {
                    let t: String = s.s.chars().take(p).collect();
                    pad(&t, spec, false)
                }
                None => pad(&s.s, spec, false),
            },
            (Value::Variant(k), Ty::App(Con::ParseIntError, _)) => pad(PARSE_INT_MSGS[*k as usize % 5], spec, false),
            (Value::Variant(k), Ty::App(Con::ParseFloatError, _)) => {
                pad(if *k == 0 { "cannot parse float from empty string" } else { "invalid float literal" }, spec, false)
            }
            (_, Ty::App(Con::FmtError, _)) => pad("an error occurred when formatting an argument", spec, false),
            (_, Ty::App(Con::IoError | Con::Utf8Error, _)) => {
                let s = match v.fields().map(|f| f[0].clone()) {
                    Some(Value::Str(s)) => s.s.clone(),
                    _ => String::new(),
                };
                pad(&s, spec, false)
            }
            (Value::Variant(k), Ty::App(Con::VarError, _)) => {
                pad(if *k == 0 { "environment variable not found" } else { "environment variable was not valid unicode" }, spec, false)
            }
            (_, Ty::App(Con::SystemTimeError, _)) => pad("second time provided was later than self", spec, false),
            (_, Ty::App(Con::StripPrefixError, _)) => pad("prefix not found", spec, false),
            (Value::Iter(rc), _) => {
                let b = rc.borrow();
                let mut s = String::new();
                if let IterObj::Seq { items, front, back } = &*b {
                    for x in &items.v[*front..*back] {
                        if let Value::Char(c) = x {
                            s.push(*c);
                        }
                    }
                }
                pad(&s, spec, false)
            }
            (_, Ty::Adt(a)) => {
                let prog: &'p crate::bytecode::Program = self.prog;
                let fid = prog.adts[*a as usize].display.ok_or_else(|| Trap::internal("missing Display impl"))?;
                self.call_fmt_impl(fid, &v, "Display")?
            }
            _ => return Err(Trap::internal(format!("cannot display {}", v.kind()))),
        })
    }

    /// Call a user `fmt` (Display or Debug impl) writing into a fresh string.
    fn call_fmt_impl(&mut self, fid: u32, v: &Value, what: &str) -> VResult<String> {
        let slot = self.push_temp(Value::str(String::new()));
        let r = Value::Ref(Rc::new(Place::stack(slot, self.current)));
        let res = self.call_func(fid, &[v.clone(), r]);
        let out = self.pop_temp(slot);
        let res = res?;
        if let Value::Enum(1, _) = res {
            return Err(Trap::panic(format!("a {} implementation returned an error unexpectedly: Error", what)));
        }
        Ok(match out {
            Value::Str(s) => s.s.clone(),
            _ => String::new(),
        })
    }

    pub fn debug_string(&mut self, v: &Value, t: &Ty) -> VResult<String> {
        self.debug(v, t, &Spec::plain(FmtKind::Debug))
    }

    fn debug(&mut self, v: &Value, t: &Ty, spec: &Spec) -> VResult<String> {
        let v = self.deref(v)?;
        let pretty = spec.alt;
        self.charge(1)?;
        match t {
            Ty::App(Con::Rc, a) => return self.debug(&v, &a[0], spec),
            Ty::App(Con::Weak, _) => return Ok("(Weak)".to_string()),
            Ty::App(Con::Duration, _) => {
                if let Value::Int(n) = v {
                    let s = match spec.prec {
                        Some(p) => format!("{:.*?}", p, std::time::Duration::from_nanos(n as u64)),
                        None => format!("{:?}", std::time::Duration::from_nanos(n as u64)),
                    };
                    return Ok(s);
                }
            }
            Ty::App(Con::RecvError, _) => return Ok("RecvError".to_string()),
            Ty::App(Con::TryRecvError, _) => return Ok(if v == Value::Variant(0) { "Empty" } else { "Disconnected" }.to_string()),
            Ty::App(Con::SendError, _) => return Ok("SendError { .. }".to_string()),
            Ty::App(Con::PoisonError, _) => return Ok("PoisonError { .. }".to_string()),
            Ty::App(Con::JoinError, _) => return Ok("Any { .. }".to_string()),
            Ty::App(Con::IoError | Con::Utf8Error, _) => {
                if let Some(f) = v.fields() {
                    if let Value::Str(s) = &f[1] {
                        return Ok(s.s.clone());
                    }
                }
            }
            Ty::App(Con::VarError, _) => return Ok(if v == Value::Variant(0) { "NotPresent" } else { "NotUnicode(..)" }.to_string()),
            // `OsStr`'s Debug: every char through `char::escape_debug` (so `'` is `\'`)
            Ty::App(Con::Path | Con::PathBuf | Con::OsStr | Con::OsString | Con::PathDisplay, _) => {
                if let Value::Str(s) = &v {
                    return Ok(os_debug(&s.s));
                }
            }
            Ty::App(Con::CowStr, _) => return self.debug(&v, &Ty::Str, spec),
            Ty::App(Con::DirEntry, _) => {
                if let Some(Value::Str(s)) = v.fields().and_then(|f| f.first().cloned()) {
                    let p = os_debug(&s.s);
                    return Ok(if pretty { format!("DirEntry(\n{},\n)", indent(&p)) } else { format!("DirEntry({})", p) });
                }
            }
            Ty::App(Con::StripPrefixError, _) => {
                return Ok(if pretty { "StripPrefixError(\n    (),\n)".to_string() } else { "StripPrefixError(())".to_string() })
            }
            Ty::App(Con::Instant, _) | Ty::App(Con::SystemTime, _) => {
                return Ok(format!(
                    "{}({:?})",
                    if matches!(t, Ty::App(Con::Instant, _)) { "Instant" } else { "SystemTime" },
                    std::time::Duration::from_nanos(match v {
                        Value::Int(n) => n as u64,
                        _ => 0,
                    })
                ))
            }
            Ty::App(c @ (Con::RefCell | Con::Cell), a) => {
                let inner = match &v {
                    Value::Cell(h) => h.v.borrow().clone(),
                    other => other.clone(),
                };
                let name = if *c == Con::RefCell { "RefCell" } else { "Cell" };
                let s = self.debug(&inner, &a[0], spec)?;
                return Ok(if pretty {
                    format!("{} {{\n{},\n}}", name, indent(&format!("value: {}", s)))
                } else {
                    format!("{} {{ value: {} }}", name, s)
                });
            }
            _ => {}
        }
        Ok(match (t, &v) {
            (Ty::Int(it), Value::Int(x)) => fmt_int(*x, *it, spec),
            (Ty::Float(ft), Value::Float(x)) => fmt_float(*x, *ft, spec, spec.prec.is_none()),
            (Ty::Bool, Value::Bool(b)) => pad(if *b { "true" } else { "false" }, spec, false),
            (Ty::Char, Value::Char(c)) => format!("{:?}", c),
            (Ty::Str, Value::Str(s)) | (Ty::App(Con::String, _), Value::Str(s)) => format!("{:?}", s.s),
            (Ty::Tuple(ts), _) => {
                if ts.is_empty() {
                    return Ok(pad("()", spec, false));
                }
                let fs = v.fields().ok_or_else(|| type_err("tuple", &v))?.to_vec();
                let mut parts = Vec::new();
                for (x, xt) in fs.iter().zip(ts.iter()) {
                    parts.push(self.debug(x, xt, spec)?);
                }
                if pretty {
                    let mut s = String::from("(\n");
                    for p in parts {
                        s.push_str(&indent(&p));
                        s.push_str(",\n");
                    }
                    s.push(')');
                    s
                } else if parts.len() == 1 {
                    format!("({},)", parts[0])
                } else {
                    format!("({})", parts.join(", "))
                }
            }
            (Ty::Array(_, _), Value::Vec(h))
            | (Ty::App(Con::Vec, _), Value::Vec(h))
            | (Ty::App(Con::Slice, _), Value::Vec(h))
            | (Ty::App(Con::Deque, _), Value::Vec(h)) => {
                let el: &Ty = match t {
                    Ty::Array(e, _) => e,
                    Ty::App(_, a) => &a[0],
                    _ => unreachable!(),
                };
                let items = h.v.clone();
                let mut parts = Vec::new();
                for x in items.iter() {
                    parts.push(self.debug(x, el, spec)?);
                }
                list("[", "]", parts, pretty)
            }
            (Ty::App(Con::HashSet, a), Value::Map(m)) => {
                let keys = m.keys_vec();
                let mut parts = Vec::new();
                for k in keys {
                    parts.push(self.debug(&k, &a[0], spec)?);
                }
                list("{", "}", parts, pretty)
            }
            (Ty::App(Con::BTreeSet, a), Value::BMap(m)) => {
                let keys: Vec<Value> = m.iter().map(|e| e.0.clone()).collect();
                let mut parts = Vec::new();
                for k in keys {
                    parts.push(self.debug(&k, &a[0], spec)?);
                }
                list("{", "}", parts, pretty)
            }
            (Ty::App(Con::HashMap, a), Value::Map(_)) | (Ty::App(Con::BTreeMap, a), Value::BMap(_)) => {
                let pairs: Vec<(Value, Value)> = match &v {
                    Value::Map(m) => m.iter().cloned().collect(),
                    Value::BMap(m) => m.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
                    _ => unreachable!(),
                };
                let mut parts = Vec::new();
                for (k, x) in pairs {
                    let ks = self.debug(&k, &a[0], spec)?;
                    let vs = self.debug(&x, &a[1], spec)?;
                    parts.push(format!("{}: {}", ks, vs));
                }
                list("{", "}", parts, pretty)
            }
            (Ty::App(Con::Option, a), _) => match &v {
                Value::Enum(1, h) => {
                    let inner = self.debug(&h.v[0], &a[0], spec)?;
                    wrap_tuple("Some", vec![inner], pretty)
                }
                _ => "None".to_string(),
            },
            (Ty::App(Con::Result, a), Value::Enum(tag, h)) => {
                let inner = self.debug(&h.v[0], &a[*tag as usize], spec)?;
                wrap_tuple(if *tag == 0 { "Ok" } else { "Err" }, vec![inner], pretty)
            }
            (Ty::App(Con::Ordering, _), Value::Variant(k)) => ["Less", "Equal", "Greater"][*k as usize % 3].to_string(),
            (Ty::App(Con::ParseIntError, _), Value::Variant(k)) => {
                if pretty {
                    format!("ParseIntError {{\n    kind: {},\n}}", PARSE_INT_KINDS[*k as usize % 5])
                } else {
                    format!("ParseIntError {{ kind: {} }}", PARSE_INT_KINDS[*k as usize % 5])
                }
            }
            (Ty::App(Con::ParseFloatError, _), Value::Variant(k)) => {
                let kind = if *k == 0 { "Empty" } else { "Invalid" };
                if pretty {
                    format!("ParseFloatError {{\n    kind: {},\n}}", kind)
                } else {
                    format!("ParseFloatError {{ kind: {} }}", kind)
                }
            }
            (Ty::App(Con::FmtError, _), _) => "Error".to_string(),
            (Ty::App(Con::Range, a), _) | (Ty::App(Con::RangeInclusive, a), _) => {
                let fs = v.fields().ok_or_else(|| type_err("range", &v))?.to_vec();
                let lo = if fs[0] == Value::Unit { String::new() } else { self.debug(&fs[0], &a[0], spec)? };
                let hi = if fs[1] == Value::Unit { String::new() } else { self.debug(&fs[1], &a[0], spec)? };
                format!("{}{}{}", lo, if fs[2] == Value::Bool(true) { "..=" } else { ".." }, hi)
            }
            (Ty::Adt(a), _) if self.prog.adts[*a as usize].debug.is_some() => {
                let fid = self.prog.adts[*a as usize].debug.unwrap_or(0);
                self.call_fmt_impl(fid, &v, "Debug")?
            }
            (Ty::Adt(a), _) => {
                let prog: &'p crate::bytecode::Program = self.prog;
                let adt = &prog.adts[*a as usize];
                let tag = if adt.is_enum { v.tag().ok_or_else(|| type_err("enum", &v))? as usize } else { 0 };
                let var = &adt.variants[tag];
                let fs: Vec<Value> = v.fields().map(|f| f.to_vec()).unwrap_or_default();
                match var.kind {
                    FieldsKind::Unit => var.name.clone(),
                    FieldsKind::Tuple => {
                        let mut parts = Vec::new();
                        for (x, (_, ft)) in fs.iter().zip(var.fields.iter()) {
                            parts.push(self.debug(x, ft, spec)?);
                        }
                        wrap_tuple(&var.name, parts, pretty)
                    }
                    FieldsKind::Named => {
                        if var.fields.is_empty() {
                            return Ok(var.name.clone());
                        }
                        let mut parts = Vec::new();
                        for (x, (fname, ft)) in fs.iter().zip(var.fields.iter()) {
                            let s = self.debug(x, ft, spec)?;
                            parts.push(format!("{}: {}", fname, s));
                        }
                        if pretty {
                            let mut s = format!("{} {{\n", var.name);
                            for p in parts {
                                s.push_str(&indent(&p));
                                s.push_str(",\n");
                            }
                            s.push('}');
                            s
                        } else {
                            format!("{} {{ {} }}", var.name, parts.join(", "))
                        }
                    }
                }
            }
            _ => return Err(Trap::internal(format!("cannot debug-format {} as {:?}", v.kind(), t))),
        })
    }
}

fn list(open: &str, close: &str, parts: Vec<String>, pretty: bool) -> String {
    if parts.is_empty() {
        return format!("{}{}", open, close);
    }
    if pretty {
        let mut s = format!("{}\n", open);
        for p in parts {
            s.push_str(&indent(&p));
            s.push_str(",\n");
        }
        s.push_str(close);
        s
    } else {
        format!("{}{}{}", open, parts.join(", "), close)
    }
}

fn wrap_tuple(name: &str, parts: Vec<String>, pretty: bool) -> String {
    if pretty {
        let mut s = format!("{}(\n", name);
        for p in parts {
            s.push_str(&indent(&p));
            s.push_str(",\n");
        }
        s.push(')');
        s
    } else {
        format!("{}({})", name, parts.join(", "))
    }
}

/// `Debug` of an `OsStr` / `Path` holding UTF-8: quoted, each char escaped
/// with `char::escape_debug` (std's `Utf8Chunks` debug form).
fn os_debug(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        out.extend(c.escape_debug());
    }
    out.push('"');
    out
}
