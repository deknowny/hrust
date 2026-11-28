//! Lazy iterators. Adapters hold their source as a shared `Value::Iter`, so
//! `by_ref()` works; closures are called back into the VM.

use std::cell::RefCell;
use std::rc::Rc;

use crate::types::IntTy;
use crate::value::*;
use crate::vm::{type_err, widen, Trap, VResult, Vm};

#[derive(Debug)]
pub enum IterObj {
    Busy,
    Empty,
    Range {
        cur: i128,
        end: i128,
        inclusive: bool,
        open: bool,
        ty: IntTy,
        done: bool,
    },
    CharRange {
        cur: u32,
        end: u32,
        done: bool,
    },
    Seq {
        items: Rc<HVec>,
        front: usize,
        back: usize,
    },
    SeqMut {
        place: Place,
        front: usize,
        back: usize,
    },
    /// map iteration with mutable values: yields (key, &mut value) or &mut value
    MapMut {
        place: Place,
        keys: Vec<Value>,
        front: usize,
        back: usize,
        pairs: bool,
    },
    Chars {
        s: Rc<HStr>,
        front: usize,
        back: usize,
    },
    CharIndices {
        s: Rc<HStr>,
        front: usize,
        back: usize,
    },
    Bytes {
        s: Rc<HStr>,
        front: usize,
        back: usize,
    },
    Map {
        inner: Value,
        f: Value,
    },
    Filter {
        inner: Value,
        f: Value,
    },
    FilterMap {
        inner: Value,
        f: Value,
    },
    MapWhile {
        inner: Value,
        f: Value,
        done: bool,
    },
    Enumerate {
        inner: Value,
        i: usize,
    },
    Zip {
        a: Value,
        b: Value,
    },
    Chain {
        a: Value,
        b: Value,
        a_done: bool,
    },
    Rev {
        inner: Value,
    },
    Take {
        inner: Value,
        n: usize,
    },
    Skip {
        inner: Value,
        n: usize,
    },
    StepBy {
        inner: Value,
        step: usize,
        first: bool,
    },
    TakeWhile {
        inner: Value,
        f: Value,
        done: bool,
    },
    SkipWhile {
        inner: Value,
        f: Value,
        done: bool,
    },
    FlatMap {
        inner: Value,
        f: Option<Value>,
        cur: Option<Value>,
    },
    Peekable {
        inner: Value,
        peeked: Option<Option<Value>>,
    },
    Inspect {
        inner: Value,
        f: Value,
    },
    Scan {
        inner: Value,
        f: Value,
        state: Value,
        done: bool,
    },
    Fuse {
        inner: Value,
        done: bool,
    },
    Repeat(Value),
    Once(Option<Value>),
    Successors {
        next: Option<Value>,
        f: Value,
    },
    FromFn(Value),
    /// blocking iteration over an mpsc receiver
    Recv(Rc<HCell>),
}

pub fn iter_value(o: IterObj) -> Value {
    mem_charge(64);
    Value::Iter(Rc::new(RefCell::new(o)))
}

fn next_char_at(s: &str, pos: usize) -> Option<(char, usize)> {
    s[pos..].chars().next().map(|c| (c, c.len_utf8()))
}

fn prev_char_before(s: &str, pos: usize) -> Option<(char, usize)> {
    s[..pos].chars().next_back().map(|c| (c, c.len_utf8()))
}

impl<'p> Vm<'p> {
    /// IntoIterator for `for` loops and adapters. `kind`: 0 auto, 1+IntTy code = int range, 100 char range.
    pub fn into_iter(&mut self, v: Value, kind: u32) -> VResult<Value> {
        if (1..=10).contains(&kind) {
            let ty = IntTy::from_code(kind - 1);
            let v = self.deref(&v)?;
            let f = v.fields().ok_or_else(|| type_err("range", &v))?.to_vec();
            let cur = match &f[0] {
                Value::Int(i) => widen(ty, *i),
                _ => 0,
            };
            let (end, open) = match &f[1] {
                Value::Int(i) => (widen(ty, *i), false),
                _ => (ty.max(), true),
            };
            let inclusive = matches!(f[2], Value::Bool(true));
            return Ok(iter_value(IterObj::Range { cur, end, inclusive, open, ty, done: false }));
        }
        if kind == 100 {
            let v = self.deref(&v)?;
            let f = v.fields().ok_or_else(|| type_err("range", &v))?.to_vec();
            let cur = match f[0] {
                Value::Char(c) => c as u32,
                _ => 0,
            };
            let end = match f[1] {
                Value::Char(c) => c as u32,
                _ => char::MAX as u32,
            };
            let inclusive = matches!(f[2], Value::Bool(true));
            let end = if inclusive { end } else { end.saturating_sub(1) };
            let done = if inclusive { cur > end } else { f[0] == f[1] || cur > end };
            return Ok(iter_value(IterObj::CharRange { cur, end, done }));
        }
        match v {
            Value::Iter(_) => Ok(v),
            Value::Enum(RECEIVER_TAG, ref h) => match h.v.first() {
                Some(Value::Cell(c)) => Ok(iter_value(IterObj::Recv(c.clone()))),
                _ => Err(type_err("receiver", &v)),
            },
            Value::Enum(RANGE_TAG, ref h) => {
                let k = match &h.v[0] {
                    Value::Char(_) => 100,
                    _ => 1 + IntTy::I64.code(),
                };
                self.into_iter(v, k)
            }
            Value::Vec(h) => {
                let n = h.v.len();
                Ok(iter_value(IterObj::Seq { items: h, front: 0, back: n }))
            }
            Value::Map(m) => {
                let items: Vec<Value> =
                    m.iter().map(|(k, v)| if m.set { k.clone() } else { Value::tuple(vec![k.clone(), v.clone()]) }).collect();
                self.charge(items.len() as u64)?;
                let n = items.len();
                Ok(iter_value(IterObj::Seq { items: Rc::new(HVec::new(items)), front: 0, back: n }))
            }
            Value::BMap(m) => {
                let items: Vec<Value> =
                    m.iter().map(|(k, v)| if m.set { k.clone() } else { Value::tuple(vec![k.clone(), v.clone()]) }).collect();
                self.charge(items.len() as u64)?;
                let n = items.len();
                Ok(iter_value(IterObj::Seq { items: Rc::new(HVec::new(items)), front: 0, back: n }))
            }
            Value::Enum(1, h) if h.v.len() == 1 => Ok(iter_value(IterObj::Once(Some(h.v[0].clone())))),
            Value::Variant(0) => Ok(iter_value(IterObj::Empty)),
            Value::Enum(0, h) if h.v.len() == 1 => Ok(iter_value(IterObj::Once(Some(h.v[0].clone())))),
            Value::Ref(p) => {
                let target = self.load_place(&p)?;
                match target {
                    Value::Vec(h) => {
                        let n = h.v.len();
                        Ok(iter_value(IterObj::SeqMut { place: (*p).clone(), front: 0, back: n }))
                    }
                    Value::Map(m) if !m.set => {
                        let keys = m.keys_vec();
                        let n = keys.len();
                        Ok(iter_value(IterObj::MapMut { place: (*p).clone(), keys, front: 0, back: n, pairs: true }))
                    }
                    Value::BMap(m) if !m.set => {
                        let keys: Vec<Value> = m.iter().map(|e| e.0.clone()).collect();
                        let n = keys.len();
                        Ok(iter_value(IterObj::MapMut { place: (*p).clone(), keys, front: 0, back: n, pairs: true }))
                    }
                    other => self.into_iter(other, 0),
                }
            }
            other => Err(type_err("iterable", &other)),
        }
    }

    fn sub_next(&mut self, it: &Value) -> VResult<Option<Value>> {
        self.iter_next_value(it)
    }

    fn sub_next_back(&mut self, it: &Value) -> VResult<Option<Value>> {
        match it {
            Value::Iter(rc) => {
                let mut obj = match rc.try_borrow_mut() {
                    Ok(mut b) => std::mem::replace(&mut *b, IterObj::Busy),
                    Err(_) => return Err(Trap::internal("iterator is already in use")),
                };
                let r = self.iter_next_back(&mut obj);
                *rc.borrow_mut() = obj;
                r
            }
            v => Err(type_err("iterator", v)),
        }
    }

    pub fn iter_len(&mut self, it: &Value) -> VResult<Option<usize>> {
        match it {
            Value::Iter(rc) => {
                let b = rc.try_borrow().map_err(|_| Trap::internal("iterator is already in use"))?;
                Ok(match &*b {
                    IterObj::Range { cur, end, inclusive, open, done, .. } => {
                        if *done || *open {
                            if *open {
                                None
                            } else {
                                Some(0)
                            }
                        } else {
                            let e = if *inclusive { *end + 1 } else { *end };
                            Some((e - *cur).max(0) as usize)
                        }
                    }
                    IterObj::Seq { front, back, .. } | IterObj::SeqMut { front, back, .. } | IterObj::MapMut { front, back, .. } => {
                        Some(back - front)
                    }
                    IterObj::Bytes { front, back, .. } => Some(back - front),
                    IterObj::Empty => Some(0),
                    IterObj::Once(o) => Some(o.is_some() as usize),
                    IterObj::Map { inner, .. }
                    | IterObj::Enumerate { inner, .. }
                    | IterObj::Rev { inner }
                    | IterObj::Inspect { inner, .. } => {
                        let inner = inner.clone();
                        drop(b);
                        return self.iter_len(&inner);
                    }
                    IterObj::Zip { a, b: bb } => {
                        let (a, bb) = (a.clone(), bb.clone());
                        drop(b);
                        let x = self.iter_len(&a)?;
                        let y = self.iter_len(&bb)?;
                        return Ok(match (x, y) {
                            (Some(x), Some(y)) => Some(x.min(y)),
                            _ => None,
                        });
                    }
                    IterObj::Take { inner, n } => {
                        let (inner, n) = (inner.clone(), *n);
                        drop(b);
                        return Ok(self.iter_len(&inner)?.map(|l| l.min(n)).or(Some(n)));
                    }
                    IterObj::Skip { inner, n } => {
                        let (inner, n) = (inner.clone(), *n);
                        drop(b);
                        return Ok(self.iter_len(&inner)?.map(|l| l.saturating_sub(n)));
                    }
                    IterObj::Chain { a, b: bb, a_done } => {
                        let (a, bb, ad) = (a.clone(), bb.clone(), *a_done);
                        drop(b);
                        let x = if ad { Some(0) } else { self.iter_len(&a)? };
                        let y = self.iter_len(&bb)?;
                        return Ok(match (x, y) {
                            (Some(x), Some(y)) => Some(x + y),
                            _ => None,
                        });
                    }
                    _ => None,
                })
            }
            _ => Ok(None),
        }
    }

    fn call1(&mut self, f: &Value, a: Value) -> VResult<Value> {
        self.call_value(f, &[a])
    }

    pub(crate) fn truthy(&self, v: &Value) -> VResult<bool> {
        match self.deref(v)? {
            Value::Bool(b) => Ok(b),
            v => Err(type_err("bool", &v)),
        }
    }

    pub fn iter_next(&mut self, o: &mut IterObj) -> VResult<Option<Value>> {
        self.charge(1)?;
        match o {
            IterObj::Busy => Err(Trap::internal("iterator is already in use")),
            IterObj::Empty => Ok(None),
            IterObj::Range { cur, end, inclusive, open, done, .. } => {
                if *done {
                    return Ok(None);
                }
                let ok = if *inclusive { *cur <= *end } else { *cur < *end || (*open && *cur <= *end) };
                if !ok {
                    *done = true;
                    return Ok(None);
                }
                let v = *cur;
                if *inclusive && *cur == *end {
                    *done = true;
                } else if *open && *cur == *end {
                    return Err(Trap::panic("attempt to add with overflow"));
                } else {
                    *cur += 1;
                }
                Ok(Some(Value::Int(v as i64)))
            }
            IterObj::CharRange { cur, end, done } => {
                if *done || *cur > *end {
                    *done = true;
                    return Ok(None);
                }
                let c = *cur;
                if c == *end {
                    *done = true;
                } else {
                    *cur = if c == 0xD7FF { 0xE000 } else { c + 1 };
                }
                Ok(char::from_u32(c).map(Value::Char))
            }
            IterObj::Seq { items, front, back } => {
                if *front >= *back {
                    return Ok(None);
                }
                let v = items.v[*front].clone();
                *front += 1;
                Ok(Some(v))
            }
            IterObj::SeqMut { place, front, back } => {
                if *front >= *back {
                    return Ok(None);
                }
                let mut p = place.clone();
                p.path.push(PathElem::Index(*front));
                *front += 1;
                Ok(Some(Value::Ref(Rc::new(p))))
            }
            IterObj::MapMut { place, keys, front, back, pairs } => {
                if *front >= *back {
                    return Ok(None);
                }
                let k = keys[*front].clone();
                *front += 1;
                let mut p = place.clone();
                p.path.push(PathElem::Key(k.clone()));
                let r = Value::Ref(Rc::new(p));
                Ok(Some(if *pairs { Value::tuple(vec![k, r]) } else { r }))
            }
            IterObj::Chars { s, front, back } => {
                if *front >= *back {
                    return Ok(None);
                }
                let (c, l) = next_char_at(&s.s, *front).unwrap();
                *front += l;
                Ok(Some(Value::Char(c)))
            }
            IterObj::CharIndices { s, front, back } => {
                if *front >= *back {
                    return Ok(None);
                }
                let (c, l) = next_char_at(&s.s, *front).unwrap();
                let i = *front;
                *front += l;
                Ok(Some(Value::tuple(vec![Value::Int(i as i64), Value::Char(c)])))
            }
            IterObj::Bytes { s, front, back } => {
                if *front >= *back {
                    return Ok(None);
                }
                let b = s.s.as_bytes()[*front];
                *front += 1;
                Ok(Some(Value::Int(b as i64)))
            }
            IterObj::Map { inner, f } => {
                let (inner, f) = (inner.clone(), f.clone());
                match self.sub_next(&inner)? {
                    Some(v) => Ok(Some(self.call1(&f, v)?)),
                    None => Ok(None),
                }
            }
            IterObj::Filter { inner, f } => {
                let (inner, f) = (inner.clone(), f.clone());
                while let Some(v) = self.sub_next(&inner)? {
                    let keep = self.call1(&f, v.clone())?;
                    if self.truthy(&keep)? {
                        return Ok(Some(v));
                    }
                }
                Ok(None)
            }
            IterObj::FilterMap { inner, f } => {
                let (inner, f) = (inner.clone(), f.clone());
                while let Some(v) = self.sub_next(&inner)? {
                    let r = self.call1(&f, v)?;
                    if let Value::Enum(1, h) = self.deref(&r)? {
                        return Ok(Some(h.v[0].clone()));
                    }
                }
                Ok(None)
            }
            IterObj::MapWhile { inner, f, done } => {
                if *done {
                    return Ok(None);
                }
                let (inner2, f2) = (inner.clone(), f.clone());
                match self.sub_next(&inner2)? {
                    Some(v) => {
                        let r = self.call1(&f2, v)?;
                        if let Value::Enum(1, h) = self.deref(&r)? {
                            return Ok(Some(h.v[0].clone()));
                        }
                        *done = true;
                        Ok(None)
                    }
                    None => Ok(None),
                }
            }
            IterObj::Enumerate { inner, i } => {
                let inner = inner.clone();
                match self.sub_next(&inner)? {
                    Some(v) => {
                        let k = *i;
                        *i += 1;
                        Ok(Some(Value::tuple(vec![Value::Int(k as i64), v])))
                    }
                    None => Ok(None),
                }
            }
            IterObj::Zip { a, b } => {
                let (a, b) = (a.clone(), b.clone());
                let x = match self.sub_next(&a)? {
                    Some(x) => x,
                    None => return Ok(None),
                };
                let y = match self.sub_next(&b)? {
                    Some(y) => y,
                    None => return Ok(None),
                };
                Ok(Some(Value::tuple(vec![x, y])))
            }
            IterObj::Chain { a, b, a_done } => {
                if !*a_done {
                    let a2 = a.clone();
                    if let Some(v) = self.sub_next(&a2)? {
                        return Ok(Some(v));
                    }
                    *a_done = true;
                }
                let b = b.clone();
                self.sub_next(&b)
            }
            IterObj::Rev { inner } => {
                let inner = inner.clone();
                self.sub_next_back(&inner)
            }
            IterObj::Take { inner, n } => {
                if *n == 0 {
                    return Ok(None);
                }
                *n -= 1;
                let inner = inner.clone();
                self.sub_next(&inner)
            }
            IterObj::Skip { inner, n } => {
                let inner = inner.clone();
                while *n > 0 {
                    *n -= 1;
                    if self.sub_next(&inner)?.is_none() {
                        return Ok(None);
                    }
                }
                self.sub_next(&inner)
            }
            IterObj::StepBy { inner, step, first } => {
                let inner = inner.clone();
                if *first {
                    *first = false;
                    return self.sub_next(&inner);
                }
                for _ in 0..*step - 1 {
                    if self.sub_next(&inner)?.is_none() {
                        return Ok(None);
                    }
                }
                self.sub_next(&inner)
            }
            IterObj::TakeWhile { inner, f, done } => {
                if *done {
                    return Ok(None);
                }
                let (inner2, f2) = (inner.clone(), f.clone());
                match self.sub_next(&inner2)? {
                    Some(v) => {
                        let k = self.call1(&f2, v.clone())?;
                        if self.truthy(&k)? {
                            Ok(Some(v))
                        } else {
                            *done = true;
                            Ok(None)
                        }
                    }
                    None => Ok(None),
                }
            }
            IterObj::SkipWhile { inner, f, done } => {
                let (inner2, f2) = (inner.clone(), f.clone());
                if *done {
                    return self.sub_next(&inner2);
                }
                while let Some(v) = self.sub_next(&inner2)? {
                    let k = self.call1(&f2, v.clone())?;
                    if !self.truthy(&k)? {
                        *done = true;
                        return Ok(Some(v));
                    }
                }
                *done = true;
                Ok(None)
            }
            IterObj::FlatMap { inner, f, cur } => loop {
                if let Some(c) = cur.clone() {
                    if let Some(v) = self.sub_next(&c)? {
                        return Ok(Some(v));
                    }
                    *cur = None;
                }
                let inner2 = inner.clone();
                match self.sub_next(&inner2)? {
                    Some(v) => {
                        let produced = match f {
                            Some(f) => {
                                let f = f.clone();
                                self.call1(&f, v)?
                            }
                            None => v,
                        };
                        let it = self.into_iter(produced, 0)?;
                        *cur = Some(it);
                    }
                    None => return Ok(None),
                }
            },
            IterObj::Peekable { inner, peeked } => {
                if let Some(p) = peeked.take() {
                    return Ok(p);
                }
                let inner = inner.clone();
                self.sub_next(&inner)
            }
            IterObj::Inspect { inner, f } => {
                let (inner, f) = (inner.clone(), f.clone());
                match self.sub_next(&inner)? {
                    Some(v) => {
                        self.call1(&f, v.clone())?;
                        Ok(Some(v))
                    }
                    None => Ok(None),
                }
            }
            IterObj::Scan { inner, f, state, done } => {
                if *done {
                    return Ok(None);
                }
                let (inner2, f2) = (inner.clone(), f.clone());
                match self.sub_next(&inner2)? {
                    Some(v) => {
                        let slot = self.push_temp(std::mem::take(state));
                        let r = Value::Ref(Rc::new(Place::stack(slot, self.current)));
                        let res = self.call_value(&f2, &[r, v]);
                        *state = self.pop_temp(slot);
                        let res = res?;
                        match self.deref(&res)? {
                            Value::Enum(1, h) => Ok(Some(h.v[0].clone())),
                            _ => {
                                *done = true;
                                Ok(None)
                            }
                        }
                    }
                    None => Ok(None),
                }
            }
            IterObj::Fuse { inner, done } => {
                if *done {
                    return Ok(None);
                }
                let inner2 = inner.clone();
                let r = self.sub_next(&inner2)?;
                if r.is_none() {
                    *done = true;
                }
                Ok(r)
            }
            IterObj::Repeat(v) => Ok(Some(v.clone())),
            IterObj::Once(v) => Ok(v.take()),
            IterObj::Successors { next, f } => match next.take() {
                Some(v) => {
                    let f = f.clone();
                    let n = self.call1(&f, v.clone())?;
                    *next = match self.deref(&n)? {
                        Value::Enum(1, h) => Some(h.v[0].clone()),
                        _ => None,
                    };
                    Ok(Some(v))
                }
                None => Ok(None),
            },
            IterObj::Recv(c) => {
                let c = c.clone();
                crate::natives::chan_recv(self, &c)
            }
            IterObj::FromFn(f) => {
                let f = f.clone();
                let r = self.call_value(&f, &[])?;
                match self.deref(&r)? {
                    Value::Enum(1, h) => Ok(Some(h.v[0].clone())),
                    _ => Ok(None),
                }
            }
        }
    }

    pub fn iter_next_back(&mut self, o: &mut IterObj) -> VResult<Option<Value>> {
        self.charge(1)?;
        match o {
            IterObj::Empty => Ok(None),
            IterObj::Range { cur, end, inclusive, open, done, .. } => {
                if *done || *open {
                    if *open {
                        return Err(Trap::panic("cannot iterate an open range from the back"));
                    }
                    return Ok(None);
                }
                if *inclusive {
                    if *cur > *end {
                        *done = true;
                        return Ok(None);
                    }
                    let v = *end;
                    if *end == *cur {
                        *done = true;
                    } else {
                        *end -= 1;
                    }
                    Ok(Some(Value::Int(v as i64)))
                } else {
                    if *cur >= *end {
                        *done = true;
                        return Ok(None);
                    }
                    *end -= 1;
                    Ok(Some(Value::Int(*end as i64)))
                }
            }
            IterObj::CharRange { cur, end, done } => {
                if *done || *cur > *end {
                    *done = true;
                    return Ok(None);
                }
                let c = *end;
                if c == *cur {
                    *done = true;
                } else {
                    *end = if c == 0xE000 { 0xD7FF } else { c - 1 };
                }
                Ok(char::from_u32(c).map(Value::Char))
            }
            IterObj::Seq { items, front, back } => {
                if *front >= *back {
                    return Ok(None);
                }
                *back -= 1;
                Ok(Some(items.v[*back].clone()))
            }
            IterObj::SeqMut { place, front, back } => {
                if *front >= *back {
                    return Ok(None);
                }
                *back -= 1;
                let mut p = place.clone();
                p.path.push(PathElem::Index(*back));
                Ok(Some(Value::Ref(Rc::new(p))))
            }
            IterObj::MapMut { place, keys, front, back, pairs } => {
                if *front >= *back {
                    return Ok(None);
                }
                *back -= 1;
                let k = keys[*back].clone();
                let mut p = place.clone();
                p.path.push(PathElem::Key(k.clone()));
                let r = Value::Ref(Rc::new(p));
                Ok(Some(if *pairs { Value::tuple(vec![k, r]) } else { r }))
            }
            IterObj::Chars { s, front, back } => {
                if *front >= *back {
                    return Ok(None);
                }
                let (c, l) = prev_char_before(&s.s, *back).unwrap();
                *back -= l;
                Ok(Some(Value::Char(c)))
            }
            IterObj::CharIndices { s, front, back } => {
                if *front >= *back {
                    return Ok(None);
                }
                let (c, l) = prev_char_before(&s.s, *back).unwrap();
                *back -= l;
                Ok(Some(Value::tuple(vec![Value::Int(*back as i64), Value::Char(c)])))
            }
            IterObj::Bytes { s, front, back } => {
                if *front >= *back {
                    return Ok(None);
                }
                *back -= 1;
                Ok(Some(Value::Int(s.s.as_bytes()[*back] as i64)))
            }
            IterObj::Map { inner, f } => {
                let (inner, f) = (inner.clone(), f.clone());
                match self.sub_next_back(&inner)? {
                    Some(v) => Ok(Some(self.call1(&f, v)?)),
                    None => Ok(None),
                }
            }
            IterObj::Filter { inner, f } => {
                let (inner, f) = (inner.clone(), f.clone());
                while let Some(v) = self.sub_next_back(&inner)? {
                    let keep = self.call1(&f, v.clone())?;
                    if self.truthy(&keep)? {
                        return Ok(Some(v));
                    }
                }
                Ok(None)
            }
            IterObj::FilterMap { inner, f } => {
                let (inner, f) = (inner.clone(), f.clone());
                while let Some(v) = self.sub_next_back(&inner)? {
                    let r = self.call1(&f, v)?;
                    if let Value::Enum(1, h) = self.deref(&r)? {
                        return Ok(Some(h.v[0].clone()));
                    }
                }
                Ok(None)
            }
            IterObj::Enumerate { inner, i } => {
                let inner = inner.clone();
                let len = self.iter_len(&inner)?.ok_or_else(|| Trap::internal("enumerate().rev() needs an iterator of known length"))?;
                match self.sub_next_back(&inner)? {
                    Some(v) => Ok(Some(Value::tuple(vec![Value::Int((*i + len - 1) as i64), v]))),
                    None => Ok(None),
                }
            }
            IterObj::Zip { a, b } => {
                let (a, b) = (a.clone(), b.clone());
                let la = self.iter_len(&a)?.ok_or_else(|| Trap::internal("zip().rev() needs iterators of known length"))?;
                let lb = self.iter_len(&b)?.ok_or_else(|| Trap::internal("zip().rev() needs iterators of known length"))?;
                for _ in lb..la {
                    self.sub_next_back(&a)?;
                }
                for _ in la..lb {
                    self.sub_next_back(&b)?;
                }
                let x = self.sub_next_back(&a)?;
                let y = self.sub_next_back(&b)?;
                match (x, y) {
                    (Some(x), Some(y)) => Ok(Some(Value::tuple(vec![x, y]))),
                    _ => Ok(None),
                }
            }
            IterObj::Chain { a, b, a_done } => {
                let b2 = b.clone();
                if let Some(v) = self.sub_next_back(&b2)? {
                    return Ok(Some(v));
                }
                if *a_done {
                    return Ok(None);
                }
                let a = a.clone();
                self.sub_next_back(&a)
            }
            IterObj::Rev { inner } => {
                let inner = inner.clone();
                self.sub_next(&inner)
            }
            IterObj::Take { inner, n } => {
                let inner2 = inner.clone();
                let len = self.iter_len(&inner2)?.ok_or_else(|| Trap::internal("take().rev() needs an iterator of known length"))?;
                if *n == 0 {
                    return Ok(None);
                }
                for _ in *n..len {
                    self.sub_next_back(&inner2)?;
                }
                *n -= 1;
                self.sub_next_back(&inner2)
            }
            IterObj::Skip { inner, n } => {
                let inner2 = inner.clone();
                let len = self.iter_len(&inner2)?.ok_or_else(|| Trap::internal("skip().rev() needs an iterator of known length"))?;
                if len <= *n {
                    return Ok(None);
                }
                self.sub_next_back(&inner2)
            }
            IterObj::Inspect { inner, f } => {
                let (inner, f) = (inner.clone(), f.clone());
                match self.sub_next_back(&inner)? {
                    Some(v) => {
                        self.call1(&f, v.clone())?;
                        Ok(Some(v))
                    }
                    None => Ok(None),
                }
            }
            IterObj::StepBy { inner, step, first } => {
                let inner2 = inner.clone();
                let len = self.iter_len(&inner2)?.ok_or_else(|| Trap::internal("step_by().rev() needs an iterator of known length"))?;
                if len == 0 {
                    return Ok(None);
                }
                let skip = if *first { (len - 1) % *step } else { len.saturating_sub(1) % *step };
                let _ = skip;
                // collect remaining positions taken by forward iteration, return the last
                let first_taken = if *first { 0 } else { *step - 1 };
                if first_taken >= len {
                    return Ok(None);
                }
                let last_idx = first_taken + ((len - 1 - first_taken) / *step) * *step;
                for _ in last_idx + 1..len {
                    self.sub_next_back(&inner2)?;
                }
                self.sub_next_back(&inner2)
            }
            IterObj::Once(v) => Ok(v.take()),
            IterObj::Fuse { inner, .. } => {
                let inner = inner.clone();
                self.sub_next_back(&inner)
            }
            _ => Err(Trap::internal("this iterator cannot be reversed in hrust v0")),
        }
    }
}
