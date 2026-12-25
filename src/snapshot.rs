//! Snapshot and resume (`.hsnap`).
//!
//! Layout: magic `HRSNAP\0\0`, `format: u32`, `bytecode_format: u32`, the hrust
//! version string and `program_hash: u64`, then sections `(tag: [u8; 4], len:
//! u64, payload)`; unknown sections are skipped. Sections: `PROG` (source and
//! file name — `resume` needs no file), `LIMS` (fuel left, memory limit),
//! `STAT` (VM state: clock, fibers, frames, registers). Values form a graph:
//! every reference-counted object (strings, vectors, maps, cells, closures,
//! places, iterators) is written once and referenced by id afterwards; ids
//! follow traversal order, so the same state always gives the same bytes.
//! Permissions and already printed output are not part of a snapshot.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::iter::IterObj;
use crate::types::IntTy;
use crate::value::*;
use crate::vm::{Extra, Fiber, FiberState, Frame, Vm, NATIVE_RET};

pub const MAGIC: &[u8; 8] = b"HRSNAP\0\0";
pub const FORMAT: u32 = 3;
/// bump whenever the bytecode or value layout changes
pub const BYTECODE_FORMAT: u32 = 2;
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Deterministic hash of the program a snapshot belongs to (all its files).
pub fn program_hash(files: &[(String, String)]) -> u64 {
    use std::hash::Hasher;
    let mut h = FxHasher::default();
    for (name, src) in files {
        h.write(name.as_bytes());
        h.write_u8(0);
        h.write(src.as_bytes());
        h.write_u8(0);
    }
    h.write(VERSION.as_bytes());
    h.write_u32(BYTECODE_FORMAT);
    h.finish()
}

// ------------------------------------------------------------------ writer

struct W {
    out: Vec<u8>,
    ids: HashMap<(u8, usize), u64>,
    next: u64,
}

impl W {
    fn u8(&mut self, b: u8) {
        self.out.push(b);
    }
    fn uv(&mut self, mut v: u64) {
        loop {
            let b = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                self.out.push(b);
                return;
            }
            self.out.push(b | 0x80);
        }
    }
    fn iv(&mut self, v: i64) {
        self.uv(((v << 1) ^ (v >> 63)) as u64);
    }
    /// Key order of an ordered map (`crate::ord::OrdDesc`).
    fn ord(&mut self, d: &crate::ord::Ord_) {
        use crate::ord::OrdDesc;
        match d.as_deref() {
            None => self.u8(0),
            Some(OrdDesc::Unsigned) => self.u8(1),
            Some(OrdDesc::Seq(e)) => {
                self.u8(2);
                self.ord(e);
            }
            Some(OrdDesc::Fields(fs)) => {
                self.u8(3);
                self.uv(fs.len() as u64);
                for f in fs {
                    self.ord(f);
                }
            }
            Some(OrdDesc::Variants(vs)) => {
                self.u8(4);
                self.uv(vs.len() as u64);
                for fs in vs {
                    self.uv(fs.len() as u64);
                    for f in fs {
                        self.ord(f);
                    }
                }
            }
            Some(OrdDesc::Cell(e)) => {
                self.u8(5);
                self.ord(e);
            }
            Some(OrdDesc::Path) => self.u8(6),
        }
    }
    fn bytes(&mut self, b: &[u8]) {
        self.uv(b.len() as u64);
        self.out.extend_from_slice(b);
    }
    /// Returns true if the object is new (its payload must follow).
    fn obj(&mut self, kind: u8, ptr: usize) -> bool {
        match self.ids.get(&(kind, ptr)) {
            Some(id) => {
                let id = *id;
                self.uv(id + 1);
                false
            }
            None => {
                self.ids.insert((kind, ptr), self.next);
                self.next += 1;
                self.uv(0);
                true
            }
        }
    }

    fn value(&mut self, v: &Value) {
        match v {
            Value::Unit => self.u8(0),
            Value::Bool(b) => {
                self.u8(1);
                self.u8(*b as u8);
            }
            Value::Int(i) => {
                self.u8(2);
                self.iv(*i);
            }
            Value::Float(f) => {
                self.u8(3);
                self.uv(f.to_bits());
            }
            Value::Char(c) => {
                self.u8(4);
                self.uv(*c as u64);
            }
            Value::Str(h) => {
                self.u8(5);
                if self.obj(0, Rc::as_ptr(h) as usize) {
                    self.bytes(h.s.as_bytes());
                }
            }
            Value::Tuple(h) => {
                self.u8(6);
                self.hvec(h);
            }
            Value::Variant(t) => {
                self.u8(7);
                self.uv(*t as u64);
            }
            Value::Enum(t, h) => {
                self.u8(8);
                self.uv(*t as u64);
                self.hvec(h);
            }
            Value::Vec(h) => {
                self.u8(9);
                self.hvec(h);
            }
            Value::Map(m) => {
                self.u8(10);
                if self.obj(2, Rc::as_ptr(m) as usize) {
                    self.u8(m.set as u8);
                    self.uv(m.len() as u64);
                    for (k, x) in m.iter() {
                        self.value(k);
                        self.value(x);
                    }
                }
            }
            Value::BMap(m) => {
                self.u8(11);
                if self.obj(3, Rc::as_ptr(m) as usize) {
                    self.u8(m.set as u8);
                    self.ord(&m.ord);
                    self.uv(m.len() as u64);
                    for (k, x) in m.iter() {
                        self.value(k);
                        self.value(x);
                    }
                }
            }
            Value::Func(f) => {
                self.u8(12);
                self.uv(*f as u64);
            }
            Value::Closure(c) => {
                self.u8(13);
                self.closure(c);
            }
            Value::Ref(p) => {
                self.u8(14);
                if self.obj(5, Rc::as_ptr(p) as usize) {
                    self.place(p);
                }
            }
            Value::Iter(it) => {
                self.u8(15);
                if self.obj(6, Rc::as_ptr(it) as usize) {
                    self.iter(&it.borrow());
                }
            }
            Value::Rc(c) => {
                self.u8(16);
                self.cell(c);
            }
            Value::Cell(c) => {
                self.u8(17);
                self.cell(c);
            }
            Value::Weak(w) => {
                self.u8(18);
                match w {
                    None => self.u8(0),
                    Some(c) => {
                        self.u8(1);
                        self.cell(c);
                    }
                }
            }
        }
    }

    fn hvec(&mut self, h: &Rc<HVec>) {
        if self.obj(1, Rc::as_ptr(h) as usize) {
            self.uv(h.v.len() as u64);
            for x in &h.v {
                self.value(x);
            }
        }
    }

    fn cell(&mut self, c: &Rc<HCell>) {
        if self.obj(4, Rc::as_ptr(c) as usize) {
            self.uv(c.strong.get() as u64);
            self.uv(c.weak.get() as u64);
            let v = c.v.borrow().clone();
            self.value(&v);
        }
    }

    fn closure(&mut self, c: &Rc<Closure>) {
        if self.obj(7, Rc::as_ptr(c) as usize) {
            self.uv(c.func as u64);
            self.u8(c.writeback as u8 | (c.owns as u8) << 1);
            let env = c.env.borrow().clone();
            self.uv(env.len() as u64);
            for v in &env {
                self.value(v);
            }
        }
    }

    fn place(&mut self, p: &Place) {
        self.uv(p.root as u64);
        self.uv(p.fiber as u64);
        match &p.cell {
            None => self.u8(0),
            Some(c) => {
                self.u8(1);
                self.cell(c);
            }
        }
        self.uv(p.path.len() as u64);
        for e in &p.path {
            match e {
                PathElem::Field(i) => {
                    self.u8(0);
                    self.uv(*i as u64);
                }
                PathElem::Index(i) => {
                    self.u8(1);
                    self.uv(*i as u64);
                }
                PathElem::Key(k) => {
                    self.u8(2);
                    self.value(k);
                }
                PathElem::Slice(lo, hi) => {
                    self.u8(3);
                    self.uv(*lo as u64);
                    self.uv(*hi as u64);
                }
            }
        }
    }

    fn opt(&mut self, v: &Option<Value>) {
        match v {
            None => self.u8(0),
            Some(x) => {
                self.u8(1);
                self.value(x);
            }
        }
    }

    fn iter(&mut self, o: &IterObj) {
        use IterObj::*;
        match o {
            Busy | Empty => self.u8(0),
            Range { cur, end, inclusive, open, ty, done } => {
                self.u8(1);
                self.out.extend_from_slice(&cur.to_le_bytes());
                self.out.extend_from_slice(&end.to_le_bytes());
                self.u8(*inclusive as u8 | (*open as u8) << 1 | (*done as u8) << 2);
                self.uv(ty.code() as u64);
            }
            CharRange { cur, end, done } => {
                self.u8(2);
                self.uv(*cur as u64);
                self.uv(*end as u64);
                self.u8(*done as u8);
            }
            Seq { items, front, back } => {
                self.u8(3);
                self.hvec(items);
                self.uv(*front as u64);
                self.uv(*back as u64);
            }
            SeqMut { place, front, back } => {
                self.u8(4);
                self.place(place);
                self.uv(*front as u64);
                self.uv(*back as u64);
            }
            MapMut { place, keys, front, back, pairs } => {
                self.u8(5);
                self.place(place);
                self.uv(keys.len() as u64);
                for k in keys {
                    self.value(k);
                }
                self.uv(*front as u64);
                self.uv(*back as u64);
                self.u8(*pairs as u8);
            }
            Chars { s, front, back } | CharIndices { s, front, back } | Bytes { s, front, back } => {
                self.u8(match o {
                    Chars { .. } => 6,
                    CharIndices { .. } => 7,
                    _ => 8,
                });
                self.value(&Value::Str(s.clone()));
                self.uv(*front as u64);
                self.uv(*back as u64);
            }
            Map { inner, f } | Filter { inner, f } | FilterMap { inner, f } | Inspect { inner, f } => {
                self.u8(match o {
                    Map { .. } => 9,
                    Filter { .. } => 10,
                    FilterMap { .. } => 11,
                    _ => 12,
                });
                self.value(inner);
                self.value(f);
            }
            MapWhile { inner, f, done } | TakeWhile { inner, f, done } | SkipWhile { inner, f, done } => {
                self.u8(match o {
                    MapWhile { .. } => 13,
                    TakeWhile { .. } => 14,
                    _ => 15,
                });
                self.value(inner);
                self.value(f);
                self.u8(*done as u8);
            }
            Enumerate { inner, i } | Take { inner, n: i } | Skip { inner, n: i } => {
                self.u8(match o {
                    Enumerate { .. } => 16,
                    Take { .. } => 17,
                    _ => 18,
                });
                self.value(inner);
                self.uv(*i as u64);
            }
            Zip { a, b } => {
                self.u8(19);
                self.value(a);
                self.value(b);
            }
            Chain { a, b, a_done } => {
                self.u8(20);
                self.value(a);
                self.value(b);
                self.u8(*a_done as u8);
            }
            Rev { inner } => {
                self.u8(21);
                self.value(inner);
            }
            StepBy { inner, step, first } => {
                self.u8(22);
                self.value(inner);
                self.uv(*step as u64);
                self.u8(*first as u8);
            }
            FlatMap { inner, f, cur } => {
                self.u8(23);
                self.value(inner);
                self.opt(f);
                self.opt(cur);
            }
            Peekable { inner, peeked } => {
                self.u8(24);
                self.value(inner);
                match peeked {
                    None => self.u8(0),
                    Some(p) => {
                        self.u8(1);
                        self.opt(p);
                    }
                }
            }
            Scan { inner, f, state, done } => {
                self.u8(25);
                self.value(inner);
                self.value(f);
                self.value(state);
                self.u8(*done as u8);
            }
            Fuse { inner, done } => {
                self.u8(26);
                self.value(inner);
                self.u8(*done as u8);
            }
            Repeat(v) => {
                self.u8(27);
                self.value(v);
            }
            Once(v) => {
                self.u8(28);
                self.opt(v);
            }
            Successors { next, f } => {
                self.u8(29);
                self.opt(next);
                self.value(f);
            }
            FromFn(f) => {
                self.u8(30);
                self.value(f);
            }
            Recv(c) => {
                self.u8(31);
                self.cell(c);
            }
        }
    }

    fn frame(&mut self, f: &Frame) {
        self.uv(f.func as u64);
        self.uv(f.pc as u64);
        self.uv(f.base as u64);
        self.uv(if f.ret == NATIVE_RET { 0 } else { f.ret as u64 + 1 });
        match &f.extra {
            Extra::None => self.u8(0),
            Extra::WriteBack(c) => {
                self.u8(1);
                self.closure(c);
            }
            Extra::SwapPlace(p) => {
                self.u8(2);
                self.value(&Value::Ref(p.clone()));
            }
            Extra::SwapSlot(s) => {
                self.u8(3);
                self.uv(*s as u64);
            }
        }
    }

    fn section(&mut self, tag: &[u8; 4], payload: Vec<u8>) {
        self.out.extend_from_slice(tag);
        self.out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        self.out.extend_from_slice(&payload);
    }
}

// ------------------------------------------------------------------ reader

struct R<'a> {
    b: &'a [u8],
    i: usize,
    objs: Vec<Option<Obj>>,
}

#[derive(Clone)]
enum Obj {
    Str(Rc<HStr>),
    Vec(Rc<HVec>),
    Map(Rc<HMap>),
    BMap(Rc<HBMap>),
    Cell(Rc<HCell>),
    Place(Rc<Place>),
    Iter(Rc<RefCell<IterObj>>),
    Closure(Rc<Closure>),
}

type RResult<T> = Result<T, String>;

impl<'a> R<'a> {
    fn u8(&mut self) -> RResult<u8> {
        let b = *self.b.get(self.i).ok_or("truncated snapshot")?;
        self.i += 1;
        Ok(b)
    }
    fn uv(&mut self) -> RResult<u64> {
        let mut v = 0u64;
        let mut shift = 0;
        loop {
            let b = self.u8()?;
            if shift >= 64 {
                return Err("corrupt varint".into());
            }
            v |= ((b & 0x7f) as u64) << shift;
            if b & 0x80 == 0 {
                return Ok(v);
            }
            shift += 7;
        }
    }
    fn i128(&mut self) -> RResult<i128> {
        let mut b = [0u8; 16];
        for x in b.iter_mut() {
            *x = self.u8()?;
        }
        Ok(i128::from_le_bytes(b))
    }
    fn us(&mut self) -> RResult<usize> {
        Ok(self.uv()? as usize)
    }
    fn iv(&mut self) -> RResult<i64> {
        let u = self.uv()?;
        Ok(((u >> 1) as i64) ^ -((u & 1) as i64))
    }
    fn ord(&mut self, depth: u32) -> RResult<crate::ord::Ord_> {
        use crate::ord::OrdDesc;
        if depth > 64 {
            return Err("corrupt key order".into());
        }
        let d = depth + 1;
        let list = |r: &mut Self| -> RResult<Vec<crate::ord::Ord_>> {
            let n = r.us()?;
            let mut v = Vec::new();
            for _ in 0..n {
                v.push(r.ord(d)?);
            }
            Ok(v)
        };
        Ok(Some(Rc::new(match self.u8()? {
            0 => return Ok(None),
            1 => OrdDesc::Unsigned,
            2 => OrdDesc::Seq(self.ord(d)?),
            3 => OrdDesc::Fields(list(self)?),
            4 => {
                let n = self.us()?;
                let mut vs = Vec::new();
                for _ in 0..n {
                    vs.push(list(self)?);
                }
                OrdDesc::Variants(vs)
            }
            5 => OrdDesc::Cell(self.ord(d)?),
            6 => OrdDesc::Path,
            _ => return Err("corrupt key order".into()),
        })))
    }
    fn bytes(&mut self) -> RResult<&'a [u8]> {
        let n = self.us()?;
        let end = self.i.checked_add(n).ok_or("corrupt length")?;
        let s = self.b.get(self.i..end).ok_or("truncated snapshot")?;
        self.i = end;
        Ok(s)
    }
    /// Read an object header: Ok(Err(id)) for a new object (payload follows), Ok(Ok(obj)) for a reference.
    fn obj(&mut self) -> RResult<Result<Obj, usize>> {
        let x = self.uv()?;
        if x == 0 {
            self.objs.push(None);
            return Ok(Err(self.objs.len() - 1));
        }
        match self.objs.get((x - 1) as usize) {
            Some(Some(o)) => Ok(Ok(o.clone())),
            _ => Err("dangling object reference in snapshot".into()),
        }
    }

    fn value(&mut self) -> RResult<Value> {
        Ok(match self.u8()? {
            0 => Value::Unit,
            1 => Value::Bool(self.u8()? != 0),
            2 => Value::Int(self.iv()?),
            3 => Value::Float(f64::from_bits(self.uv()?)),
            4 => Value::Char(char::from_u32(self.uv()? as u32).ok_or("bad char")?),
            5 => match self.obj()? {
                Ok(Obj::Str(s)) => Value::Str(s),
                Ok(_) => return Err("type confusion in snapshot".into()),
                Err(id) => {
                    let s = String::from_utf8(self.bytes()?.to_vec()).map_err(|_| "bad utf-8")?;
                    let h = Rc::new(HStr::new(s));
                    self.objs[id] = Some(Obj::Str(h.clone()));
                    Value::Str(h)
                }
            },
            6 => Value::Tuple(self.hvec()?),
            7 => Value::Variant(self.uv()? as u32),
            8 => {
                let t = self.uv()? as u32;
                Value::Enum(t, self.hvec()?)
            }
            9 => Value::Vec(self.hvec()?),
            10 => match self.obj()? {
                Ok(Obj::Map(m)) => Value::Map(m),
                Ok(_) => return Err("type confusion in snapshot".into()),
                Err(id) => {
                    let set = self.u8()? != 0;
                    let n = self.us()?;
                    let mut m = HMap::new(set);
                    for _ in 0..n {
                        let k = self.value()?;
                        let v = self.value()?;
                        m.insert(k, v);
                    }
                    let m = Rc::new(m);
                    self.objs[id] = Some(Obj::Map(m.clone()));
                    Value::Map(m)
                }
            },
            11 => match self.obj()? {
                Ok(Obj::BMap(m)) => Value::BMap(m),
                Ok(_) => return Err("type confusion in snapshot".into()),
                Err(id) => {
                    let set = self.u8()? != 0;
                    let ord = self.ord(0)?;
                    let n = self.us()?;
                    let mut m = HBMap::new(set);
                    m.set_ord(ord);
                    for _ in 0..n {
                        let k = self.value()?;
                        let v = self.value()?;
                        m.insert(k, v);
                    }
                    m.recharge();
                    let m = Rc::new(m);
                    self.objs[id] = Some(Obj::BMap(m.clone()));
                    Value::BMap(m)
                }
            },
            12 => Value::Func(self.uv()? as u32),
            13 => Value::Closure(self.closure()?),
            14 => match self.obj()? {
                Ok(Obj::Place(p)) => Value::Ref(p),
                Ok(_) => return Err("type confusion in snapshot".into()),
                Err(id) => {
                    let p = Rc::new(self.place()?);
                    self.objs[id] = Some(Obj::Place(p.clone()));
                    Value::Ref(p)
                }
            },
            15 => match self.obj()? {
                Ok(Obj::Iter(it)) => Value::Iter(it),
                Ok(_) => return Err("type confusion in snapshot".into()),
                Err(id) => {
                    let it = Rc::new(RefCell::new(IterObj::Empty));
                    self.objs[id] = Some(Obj::Iter(it.clone()));
                    let o = self.iter()?;
                    *it.borrow_mut() = o;
                    Value::Iter(it)
                }
            },
            16 => Value::Rc(self.cell()?),
            17 => Value::Cell(self.cell()?),
            18 => {
                if self.u8()? == 0 {
                    Value::Weak(None)
                } else {
                    Value::Weak(Some(self.cell()?))
                }
            }
            t => return Err(format!("unknown value tag {} in snapshot", t)),
        })
    }

    fn hvec(&mut self) -> RResult<Rc<HVec>> {
        match self.obj()? {
            Ok(Obj::Vec(h)) => Ok(h),
            Ok(_) => Err("type confusion in snapshot".into()),
            Err(id) => {
                let n = self.us()?;
                let mut v = Vec::with_capacity(n.min(1 << 20));
                for _ in 0..n {
                    v.push(self.value()?);
                }
                let h = Rc::new(HVec::new(v));
                self.objs[id] = Some(Obj::Vec(h.clone()));
                Ok(h)
            }
        }
    }

    fn cell(&mut self) -> RResult<Rc<HCell>> {
        match self.obj()? {
            Ok(Obj::Cell(c)) => Ok(c),
            Ok(_) => Err("type confusion in snapshot".into()),
            Err(id) => {
                let c = HCell::new(Value::Unit);
                self.objs[id] = Some(Obj::Cell(c.clone()));
                c.strong.set(self.us()?);
                c.weak.set(self.us()?);
                let v = self.value()?;
                *c.v.borrow_mut() = v;
                Ok(c)
            }
        }
    }

    fn closure(&mut self) -> RResult<Rc<Closure>> {
        match self.obj()? {
            Ok(Obj::Closure(c)) => Ok(c),
            Ok(_) => Err("type confusion in snapshot".into()),
            Err(id) => {
                let func = self.uv()? as u32;
                let flags = self.u8()?;
                let n = self.us()?;
                let mut env = Vec::with_capacity(n.min(1 << 16));
                for _ in 0..n {
                    env.push(self.value()?);
                }
                let c = Rc::new(Closure { func, env: RefCell::new(env), writeback: flags & 1 != 0, owns: flags & 2 != 0 });
                self.objs[id] = Some(Obj::Closure(c.clone()));
                Ok(c)
            }
        }
    }

    fn place(&mut self) -> RResult<Place> {
        let root = self.us()?;
        let fiber = self.uv()? as u32;
        let cell = if self.u8()? == 0 { None } else { Some(self.cell()?) };
        let n = self.us()?;
        let mut path = Vec::with_capacity(n.min(1 << 16));
        for _ in 0..n {
            path.push(match self.u8()? {
                0 => PathElem::Field(self.uv()? as u32),
                1 => PathElem::Index(self.us()?),
                2 => PathElem::Key(self.value()?),
                _ => PathElem::Slice(self.us()?, self.us()?),
            });
        }
        Ok(Place { root, fiber, path, cell })
    }

    fn opt(&mut self) -> RResult<Option<Value>> {
        Ok(if self.u8()? == 0 { None } else { Some(self.value()?) })
    }

    fn str(&mut self) -> RResult<Rc<HStr>> {
        match self.value()? {
            Value::Str(s) => Ok(s),
            _ => Err("expected a string in snapshot".into()),
        }
    }

    fn iter(&mut self) -> RResult<IterObj> {
        use IterObj::*;
        Ok(match self.u8()? {
            0 => Empty,
            1 => {
                let cur = self.i128()?;
                let end = self.i128()?;
                let fl = self.u8()?;
                let ty = IntTy::from_code(self.uv()? as u32);
                Range { cur, end, inclusive: fl & 1 != 0, open: fl & 2 != 0, done: fl & 4 != 0, ty }
            }
            2 => CharRange { cur: self.uv()? as u32, end: self.uv()? as u32, done: self.u8()? != 0 },
            3 => Seq { items: self.hvec()?, front: self.us()?, back: self.us()? },
            4 => SeqMut { place: self.place()?, front: self.us()?, back: self.us()? },
            5 => {
                let place = self.place()?;
                let n = self.us()?;
                let mut keys = Vec::with_capacity(n.min(1 << 20));
                for _ in 0..n {
                    keys.push(self.value()?);
                }
                MapMut { place, keys, front: self.us()?, back: self.us()?, pairs: self.u8()? != 0 }
            }
            t @ 6..=8 => {
                let s = self.str()?;
                let (front, back) = (self.us()?, self.us()?);
                match t {
                    6 => Chars { s, front, back },
                    7 => CharIndices { s, front, back },
                    _ => Bytes { s, front, back },
                }
            }
            t @ 9..=12 => {
                let inner = self.value()?;
                let f = self.value()?;
                match t {
                    9 => Map { inner, f },
                    10 => Filter { inner, f },
                    11 => FilterMap { inner, f },
                    _ => Inspect { inner, f },
                }
            }
            t @ 13..=15 => {
                let inner = self.value()?;
                let f = self.value()?;
                let done = self.u8()? != 0;
                match t {
                    13 => MapWhile { inner, f, done },
                    14 => TakeWhile { inner, f, done },
                    _ => SkipWhile { inner, f, done },
                }
            }
            t @ 16..=18 => {
                let inner = self.value()?;
                let n = self.us()?;
                match t {
                    16 => Enumerate { inner, i: n },
                    17 => Take { inner, n },
                    _ => Skip { inner, n },
                }
            }
            19 => Zip { a: self.value()?, b: self.value()? },
            20 => Chain { a: self.value()?, b: self.value()?, a_done: self.u8()? != 0 },
            21 => Rev { inner: self.value()? },
            22 => StepBy { inner: self.value()?, step: self.us()?, first: self.u8()? != 0 },
            23 => FlatMap { inner: self.value()?, f: self.opt()?, cur: self.opt()? },
            24 => {
                let inner = self.value()?;
                let peeked = if self.u8()? == 0 { None } else { Some(self.opt()?) };
                Peekable { inner, peeked }
            }
            25 => Scan { inner: self.value()?, f: self.value()?, state: self.value()?, done: self.u8()? != 0 },
            26 => Fuse { inner: self.value()?, done: self.u8()? != 0 },
            27 => Repeat(self.value()?),
            28 => Once(self.opt()?),
            29 => Successors { next: self.opt()?, f: self.value()? },
            30 => FromFn(self.value()?),
            31 => Recv(self.cell()?),
            t => return Err(format!("unknown iterator tag {} in snapshot", t)),
        })
    }

    fn frame(&mut self) -> RResult<Frame> {
        let func = self.uv()? as u32;
        let pc = self.uv()? as u32;
        let base = self.uv()? as u32;
        let ret = match self.uv()? {
            0 => NATIVE_RET,
            r => (r - 1) as u32,
        };
        let extra = match self.u8()? {
            0 => Extra::None,
            1 => Extra::WriteBack(self.closure()?),
            2 => match self.value()? {
                Value::Ref(p) => Extra::SwapPlace(p),
                _ => return Err("bad frame in snapshot".into()),
            },
            _ => Extra::SwapSlot(self.uv()? as u32),
        };
        Ok(Frame { func, pc, base, ret, extra })
    }
}

/// A parsed snapshot header and sections.
pub struct Snapshot {
    pub version: String,
    pub program_hash: u64,
    /// (file name, source) of every program file; the main file first
    pub files: Vec<(String, String)>,
    pub fuel: u64,
    pub mem: u64,
    state: Vec<u8>,
}

fn checksum(b: &[u8]) -> u64 {
    use std::hash::Hasher;
    let mut h = FxHasher::default();
    h.write(b);
    h.finish()
}

pub fn parse(bytes: &[u8]) -> Result<Snapshot, String> {
    if bytes.len() < 24 || &bytes[..8] != MAGIC {
        return Err("not an hrust snapshot (bad magic)".into());
    }
    let (bytes, sum) = bytes.split_at(bytes.len() - 8);
    if checksum(bytes).to_le_bytes() != sum {
        return Err("snapshot is corrupted (checksum mismatch)".into());
    }
    let mut r = R { b: bytes, i: 8, objs: vec![] };
    let u32le = |r: &mut R| -> RResult<u32> {
        let mut x = [0u8; 4];
        for b in x.iter_mut() {
            *b = r.u8()?;
        }
        Ok(u32::from_le_bytes(x))
    };
    let format = u32le(&mut r)?;
    let bc = u32le(&mut r)?;
    let version = String::from_utf8(r.bytes()?.to_vec()).map_err(|_| "bad version")?;
    if format != FORMAT || bc != BYTECODE_FORMAT || version != VERSION {
        return Err(format!(
            "snapshot from hrust {} (format {}/{}), this is hrust {} (format {}/{}): snapshots are tied to the exact version",
            version, format, bc, VERSION, FORMAT, BYTECODE_FORMAT
        ));
    }
    let mut h = [0u8; 8];
    for b in h.iter_mut() {
        *b = r.u8()?;
    }
    let program_hash = u64::from_le_bytes(h);
    let mut snap = Snapshot { version, program_hash, files: vec![], fuel: 0, mem: 0, state: vec![] };
    while r.i < bytes.len() {
        let tag: [u8; 4] = bytes.get(r.i..r.i + 4).ok_or("truncated section")?.try_into().map_err(|_| "bad tag")?;
        r.i += 4;
        let len = u64::from_le_bytes(bytes.get(r.i..r.i + 8).ok_or("truncated section")?.try_into().map_err(|_| "bad length")?) as usize;
        r.i += 8;
        let payload = bytes.get(r.i..r.i.checked_add(len).ok_or("bad length")?).ok_or("truncated section")?;
        r.i += len;
        let mut pr = R { b: payload, i: 0, objs: vec![] };
        match &tag {
            b"PROG" => {
                let n = pr.us()?;
                for _ in 0..n {
                    let name = String::from_utf8(pr.bytes()?.to_vec()).map_err(|_| "bad file name")?;
                    let src = String::from_utf8(pr.bytes()?.to_vec()).map_err(|_| "bad source")?;
                    snap.files.push((name, src));
                }
            }
            b"LIMS" => {
                snap.fuel = pr.uv()?;
                snap.mem = pr.uv()?;
            }
            b"STAT" => snap.state = payload.to_vec(),
            _ => {} // unknown sections are skipped
        }
    }
    if snap.files.is_empty() || snap.state.is_empty() {
        return Err("snapshot is missing its program or state".into());
    }
    if program_hash != self::program_hash(&snap.files) {
        return Err("snapshot program hash does not match its source".into());
    }
    Ok(snap)
}

impl Snapshot {
    /// Source of a module file stored in the snapshot.
    pub fn source_of(&self, name: &str) -> Option<String> {
        self.files.iter().skip(1).find(|f| f.0 == name).map(|f| f.1.clone())
    }
}

/// (file, source) pairs of a compiled program.
fn program_files(prog: &crate::bytecode::Program) -> Vec<(String, String)> {
    prog.files.iter().cloned().zip(prog.sources.iter().cloned()).collect()
}

impl<'p> Vm<'p> {
    /// Can a snapshot be taken right now? (main fiber at a checkpoint, no
    /// fiber waiting inside a host call)
    pub fn can_snapshot(&self) -> bool {
        self.current == 0
            && self.async_calls.is_none()
            && !self.processes.live()
            && self.locks.is_empty()
            && self.files.is_empty()
            && self.native_depth == 0
            && self.fibers.iter().enumerate().all(|(i, f)| i == 0 || (!f.active && f.native_depth == 0))
    }

    /// Serialize the whole VM state.
    pub fn snapshot(&self) -> Vec<u8> {
        let files = program_files(self.prog);
        let mut w = W { out: Vec::new(), ids: HashMap::new(), next: 0 };
        w.out.extend_from_slice(MAGIC);
        w.out.extend_from_slice(&FORMAT.to_le_bytes());
        w.out.extend_from_slice(&BYTECODE_FORMAT.to_le_bytes());
        w.bytes(VERSION.as_bytes());
        w.out.extend_from_slice(&program_hash(&files).to_le_bytes());
        let mut prog = W { out: Vec::new(), ids: HashMap::new(), next: 0 };
        prog.uv(files.len() as u64);
        for (name, src) in &files {
            prog.bytes(name.as_bytes());
            prog.bytes(src.as_bytes());
        }
        let mut lims = W { out: Vec::new(), ids: HashMap::new(), next: 0 };
        lims.uv(self.fuel);
        lims.uv(crate::value::mem_limit());
        let mut st = W { out: Vec::new(), ids: HashMap::new(), next: 0 };
        st.uv(self.clock);
        st.uv(self.events);
        st.uv(self.mem_tick as u64);
        st.uv(self.fibers.len() as u64);
        for (i, f) in self.fibers.iter().enumerate() {
            let (frames, stack) = if i as u32 == self.current { (&self.frames, &self.stack) } else { (&f.frames, &f.stack) };
            match &f.state {
                FiberState::Ready => st.u8(0),
                FiberState::Done(v) => {
                    st.u8(1);
                    st.value(v);
                }
                FiberState::Panicked => st.u8(2),
                FiberState::Joined => st.u8(3),
            }
            st.uv(f.wake_at);
            st.u8(f.sleeping as u8);
            match f.scope {
                None => st.u8(0),
                Some(s) => {
                    st.u8(1);
                    st.uv(s as u64);
                }
            }
            match &f.closure {
                None => st.u8(0),
                Some(c) => {
                    st.u8(1);
                    st.closure(c);
                }
            }
            st.uv(frames.len() as u64);
            for fr in frames {
                st.frame(fr);
            }
            st.uv(stack.len() as u64);
            for v in stack {
                st.value(v);
            }
        }
        w.section(b"PROG", prog.out);
        w.section(b"LIMS", lims.out);
        w.section(b"STAT", st.out);
        let sum = checksum(&w.out);
        w.out.extend_from_slice(&sum.to_le_bytes());
        w.out
    }

    /// Restore the VM state of a parsed snapshot (program already compiled from it).
    pub fn restore(&mut self, snap: &Snapshot) -> Result<(), String> {
        let mut r = R { b: &snap.state, i: 0, objs: vec![] };

        self.clock = r.uv()?;
        self.events = r.uv()?;
        self.mem_tick = r.uv()? as u32;
        self.set_fuel_slow();
        let n = r.us()?;
        let mut fibers = Vec::with_capacity(n.min(10_000));
        for _ in 0..n {
            let state = match r.u8()? {
                0 => FiberState::Ready,
                1 => FiberState::Done(r.value()?),
                2 => FiberState::Panicked,
                _ => FiberState::Joined,
            };
            let wake_at = r.uv()?;
            let sleeping = r.u8()? != 0;
            let scope = if r.u8()? == 0 { None } else { Some(r.uv()? as u32) };
            let closure = if r.u8()? == 0 { None } else { Some(r.closure()?) };
            let nf = r.us()?;
            let mut frames = Vec::with_capacity(nf.min(1 << 16));
            for _ in 0..nf {
                let f = r.frame()?;
                if f.func as usize >= self.prog.funcs.len() || f.pc as usize >= self.prog.funcs[f.func as usize].code.len() {
                    return Err("snapshot does not match the program".into());
                }
                frames.push(f);
            }
            let ns = r.us()?;
            let mut stack = Vec::with_capacity(ns.min(1 << 22));
            for _ in 0..ns {
                stack.push(r.value()?);
            }
            for f in &frames {
                let regs = self.prog.funcs[f.func as usize].nregs as usize;
                let bad_slot = matches!(f.extra, Extra::SwapSlot(s) if s as usize >= stack.len());
                if bad_slot || f.base as usize + regs > stack.len() || (f.ret != NATIVE_RET && f.ret as usize >= stack.len()) {
                    return Err("snapshot does not match the program".into());
                }
            }
            fibers.push(Fiber { frames, stack, native_depth: 0, state, wake_at, sleeping, scope, active: false, closure });
        }
        if fibers.is_empty() {
            return Err("snapshot has no main thread".into());
        }
        let main = &mut fibers[0];
        self.frames = std::mem::take(&mut main.frames);
        self.stack = std::mem::take(&mut main.stack);
        main.active = true;
        self.fibers = fibers;
        self.current = 0;
        self.native_depth = 0;
        Ok(())
    }
}
