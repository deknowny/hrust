//! Type-directed ordering. `u64`/`usize` values live in `Value::Int(i64)` as
//! their bits, so the untyped `Value::cmp` orders values above `i64::MAX` as
//! negative numbers. Natives that compare (`cmp`, `max`, `sort`, `BTreeMap`, ...)
//! get the static type and build an [`OrdDesc`] for it: `None` means the plain
//! value order is already right (no unsigned 64-bit integer inside).

use std::cmp::Ordering;
use std::rc::Rc;

use crate::bytecode::Program;
use crate::types::{Con, IntTy, Ty};
use crate::value::Value;
use crate::vm::partial_cmp_values;

#[derive(Debug, PartialEq)]
pub enum OrdDesc {
    /// `u64` / `usize`: compare the bits unsigned
    Unsigned,
    /// `Vec`, slices, arrays, `VecDeque`: lexicographic over the elements
    Seq(Ord_),
    /// tuples and structs: field by field
    Fields(Vec<Ord_>),
    /// enums, `Option`, `Result`: the variant index, then the fields of that variant
    Variants(Vec<Vec<Ord_>>),
    /// `Rc`, `RefCell`, `Cell`: the inner value
    Cell(Ord_),
    /// `Path`, `PathBuf`: component by component (`a/b` < `a-b`, as std)
    Path,
}

/// `None` = the plain value order.
#[allow(non_camel_case_types)]
pub type Ord_ = Option<Rc<OrdDesc>>;

fn all_plain(v: &[Ord_]) -> bool {
    v.iter().all(|d| d.is_none())
}

/// The ordering descriptor of a (monomorphic, runtime) type.
pub fn ord_desc(prog: &Program, t: &Ty) -> Ord_ {
    desc(prog, t, 0)
}

fn desc(prog: &Program, t: &Ty, depth: u32) -> Ord_ {
    if depth > 12 {
        return None;
    }
    let d = depth + 1;
    match t {
        Ty::Int(IntTy::U64 | IntTy::Usize) => Some(Rc::new(OrdDesc::Unsigned)),
        Ty::App(Con::Path | Con::PathBuf, _) => Some(Rc::new(OrdDesc::Path)),
        Ty::Ref(_, i) => desc(prog, i, d),
        Ty::Tuple(ts) => {
            let f: Vec<Ord_> = ts.iter().map(|x| desc(prog, x, d)).collect();
            if all_plain(&f) {
                None
            } else {
                Some(Rc::new(OrdDesc::Fields(f)))
            }
        }
        Ty::Array(e, _) => desc(prog, e, d).map(|e| Rc::new(OrdDesc::Seq(Some(e)))),
        Ty::App(Con::Vec | Con::Slice | Con::Deque, a) if a.len() == 1 => desc(prog, &a[0], d).map(|e| Rc::new(OrdDesc::Seq(Some(e)))),
        Ty::App(Con::Option, a) if a.len() == 1 => desc(prog, &a[0], d).map(|e| Rc::new(OrdDesc::Variants(vec![vec![], vec![Some(e)]]))),
        Ty::App(Con::Result, a) if a.len() == 2 => {
            let (x, y) = (desc(prog, &a[0], d), desc(prog, &a[1], d));
            if x.is_none() && y.is_none() {
                None
            } else {
                Some(Rc::new(OrdDesc::Variants(vec![vec![x], vec![y]])))
            }
        }
        Ty::App(Con::Rc | Con::RefCell | Con::Cell, a) if a.len() == 1 => desc(prog, &a[0], d).map(|e| Rc::new(OrdDesc::Cell(Some(e)))),
        Ty::Adt(id) => {
            let adt = prog.adts.get(*id as usize)?;
            let vs: Vec<Vec<Ord_>> = adt.variants.iter().map(|v| v.fields.iter().map(|(_, ft)| desc(prog, ft, d)).collect()).collect();
            if vs.iter().all(|f| all_plain(f)) {
                None
            } else if adt.is_enum {
                Some(Rc::new(OrdDesc::Variants(vs)))
            } else {
                Some(Rc::new(OrdDesc::Fields(vs.into_iter().next().unwrap_or_default())))
            }
        }
        _ => None,
    }
}

/// Element type of a sequence or iterator type (`Vec<T>`, `[T]`, `Iter<T>`, ...).
pub fn elem_ty(t: &Ty) -> Option<&Ty> {
    match t {
        Ty::Ref(_, i) => elem_ty(i),
        Ty::Array(e, _) => Some(e),
        Ty::App(Con::Vec | Con::Slice | Con::Deque | Con::Iter | Con::Range | Con::RangeInclusive, a) => a.first(),
        _ => None,
    }
}

/// Key type of a map, set or entry type.
pub fn key_ty(t: &Ty) -> Option<&Ty> {
    match t {
        Ty::Ref(_, i) => key_ty(i),
        Ty::App(Con::BTreeMap | Con::BTreeSet | Con::HashMap | Con::HashSet | Con::Entry, a) => a.first(),
        _ => None,
    }
}

/// Partial order of two values under a descriptor (`None` only for NaN).
pub fn cmp_d(d: Option<&OrdDesc>, a: &Value, b: &Value) -> Option<Ordering> {
    let d = match d {
        None => return partial_cmp_values(a, b),
        Some(d) => d,
    };
    match (d, a, b) {
        (OrdDesc::Unsigned, Value::Int(x), Value::Int(y)) => Some((*x as u64).cmp(&(*y as u64))),
        (OrdDesc::Path, Value::Str(x), Value::Str(y)) => Some(std::path::Path::new(&x.s).cmp(std::path::Path::new(&y.s))),
        (OrdDesc::Seq(e), Value::Vec(x), Value::Vec(y)) => seq(e.as_deref(), &x.v, &y.v),
        (OrdDesc::Fields(fs), Value::Tuple(x), Value::Tuple(y)) => fields(fs, &x.v, &y.v),
        (OrdDesc::Variants(vs), _, _) => match (a.tag(), b.tag()) {
            (Some(ta), Some(tb)) if ta != tb => Some(ta.cmp(&tb)),
            (Some(ta), Some(_)) => match vs.get(ta as usize) {
                Some(fs) => fields(fs, a.fields().unwrap_or(&[]), b.fields().unwrap_or(&[])),
                None => partial_cmp_values(a, b),
            },
            _ => partial_cmp_values(a, b),
        },
        (OrdDesc::Cell(e), Value::Rc(x) | Value::Cell(x), Value::Rc(y) | Value::Cell(y)) => {
            let (p, q) = (x.v.borrow().clone(), y.v.borrow().clone());
            cmp_d(e.as_deref(), &p, &q)
        }
        (OrdDesc::Cell(e), _, _) => cmp_d(e.as_deref(), a, b),
        _ => partial_cmp_values(a, b),
    }
}

/// Total order (NaN compares equal, like the untyped `value_cmp`).
pub fn cmp_total(d: Option<&OrdDesc>, a: &Value, b: &Value) -> Ordering {
    cmp_d(d, a, b).unwrap_or(Ordering::Equal)
}

fn seq(e: Option<&OrdDesc>, x: &[Value], y: &[Value]) -> Option<Ordering> {
    for (p, q) in x.iter().zip(y.iter()) {
        match cmp_d(e, p, q) {
            Some(Ordering::Equal) => continue,
            other => return other,
        }
    }
    Some(x.len().cmp(&y.len()))
}

fn fields(fs: &[Ord_], x: &[Value], y: &[Value]) -> Option<Ordering> {
    for (i, (p, q)) in x.iter().zip(y.iter()).enumerate() {
        match cmp_d(fs.get(i).and_then(|d| d.as_deref()), p, q) {
            Some(Ordering::Equal) => continue,
            other => return other,
        }
    }
    Some(x.len().cmp(&y.len()))
}

/// Key of an ordered map: the value with the descriptor of the map's key type.
#[derive(Clone, Debug)]
pub struct BKey {
    pub v: Value,
    pub d: Ord_,
}

impl PartialEq for BKey {
    fn eq(&self, o: &BKey) -> bool {
        self.v == o.v
    }
}
impl Eq for BKey {}
impl PartialOrd for BKey {
    fn partial_cmp(&self, o: &BKey) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for BKey {
    fn cmp(&self, o: &BKey) -> Ordering {
        match &self.d {
            None => self.v.cmp(&o.v),
            Some(d) => cmp_total(Some(d), &self.v, &o.v),
        }
    }
}
