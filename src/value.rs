//! Runtime values. Aggregates are reference counted and copied on write, which
//! gives every value plain value semantics ("move = copy", spec §3).

use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasherDefault, Hash, Hasher};
use std::rc::Rc;

use crate::iter::IterObj;
use crate::ord::{BKey, Ord_};

// ------------------------------------------------------------------ memory accounting

thread_local! {
    static MEM_USED: Cell<i64> = const { Cell::new(0) };
    static MEM_LIMIT: Cell<i64> = const { Cell::new(i64::MAX) };
    static MEM_EXCEEDED: Cell<bool> = const { Cell::new(false) };
}

pub const SLOT: usize = 16;

/// Ranges are represented as an enum value with this tag and fields [start, end, inclusive].
pub const RANGE_TAG: u32 = 0xFFFF_FF00;
/// `mpsc::Sender` / `Receiver`: tagged values holding the channel cell
/// (contents: tuple `[queue: Vec, senders: Int]`).
pub const SENDER_TAG: u32 = 0xFFFF_FF01;
pub const RECEIVER_TAG: u32 = 0xFFFF_FF02;

pub fn mem_reset(limit: u64) {
    MEM_USED.with(|m| m.set(0));
    MEM_LIMIT.with(|m| m.set(limit.min(i64::MAX as u64) as i64));
    MEM_EXCEEDED.with(|m| m.set(false));
}

pub fn mem_limit() -> u64 {
    MEM_LIMIT.with(|m| m.get()).max(0) as u64
}

pub fn mem_used() -> i64 {
    MEM_USED.with(|m| m.get())
}

/// Account `delta` bytes; sets the exceeded flag (checked by the VM).
pub fn mem_charge(delta: i64) {
    MEM_USED.with(|m| {
        let v = m.get() + delta;
        m.set(v);
        if delta > 0 && v > MEM_LIMIT.with(|l| l.get()) {
            MEM_EXCEEDED.with(|e| e.set(true));
        }
    });
}

/// Would an allocation of `bytes` fit? Used before explicit-size allocations.
pub fn mem_fits(bytes: u64) -> bool {
    let used = MEM_USED.with(|m| m.get()).max(0) as u64;
    let limit = MEM_LIMIT.with(|l| l.get()) as u64;
    used.saturating_add(bytes) <= limit
}

pub fn mem_exceeded() -> bool {
    MEM_EXCEEDED.with(|e| e.get())
}

// ------------------------------------------------------------------ heap objects

#[derive(Debug)]
pub struct HStr {
    pub s: String,
    charged: i64,
}

impl HStr {
    pub fn new(s: String) -> HStr {
        let c = s.capacity() as i64 + 24;
        mem_charge(c);
        HStr { s, charged: c }
    }
    pub fn recharge(&mut self) {
        let c = self.s.capacity() as i64 + 24;
        if c != self.charged {
            mem_charge(c - self.charged);
            self.charged = c;
        }
    }
}

impl Clone for HStr {
    fn clone(&self) -> HStr {
        HStr::new(self.s.clone())
    }
}

impl Drop for HStr {
    fn drop(&mut self) {
        mem_charge(-self.charged);
    }
}

#[derive(Debug)]
pub struct HVec {
    pub v: Vec<Value>,
    charged: i64,
}

impl HVec {
    pub fn new(v: Vec<Value>) -> HVec {
        let c = (v.capacity() * SLOT) as i64 + 24;
        mem_charge(c);
        HVec { v, charged: c }
    }
    pub fn recharge(&mut self) {
        let c = (self.v.capacity() * SLOT) as i64 + 24;
        if c != self.charged {
            mem_charge(c - self.charged);
            self.charged = c;
        }
    }
}

impl Clone for HVec {
    fn clone(&self) -> HVec {
        HVec::new(self.v.clone())
    }
}

impl Drop for HVec {
    fn drop(&mut self) {
        mem_charge(-self.charged);
        // iterative drop of long chains (e.g. linked lists) to keep the host stack shallow
        let mut stack: Vec<Value> = std::mem::take(&mut self.v);
        while let Some(v) = stack.pop() {
            match v {
                Value::Tuple(rc) | Value::Vec(rc) | Value::Enum(_, rc) => {
                    if let Ok(mut inner) = Rc::try_unwrap(rc) {
                        stack.append(&mut inner.v);
                    }
                }
                _ => {}
            }
        }
    }
}

/// Small deterministic hasher (FxHash-style) for map indexes.
#[derive(Default, Clone, Copy)]
pub struct FxHasher {
    hash: u64,
}

impl FxHasher {
    #[inline]
    fn add(&mut self, w: u64) {
        self.hash = (self.hash.rotate_left(5) ^ w).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let (chunks, rest) = bytes.as_chunks::<8>();
        for c in chunks {
            self.add(u64::from_le_bytes(*c));
        }
        let mut tail = 0u64;
        for (i, b) in rest.iter().enumerate() {
            tail |= (*b as u64) << (8 * i);
        }
        self.add(tail ^ (bytes.len() as u64) << 56);
    }
    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add(i as u64);
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add(i as u64);
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add(i);
    }
    #[inline]
    fn write_i64(&mut self, i: i64) {
        self.add(i as u64);
    }
    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add(i as u64);
    }
    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }
}

pub type FastHash = BuildHasherDefault<FxHasher>;

/// Insertion-ordered hash map (HashMap / HashSet; sets store `Unit` values).
#[derive(Debug, Default)]
pub struct HMap {
    pub entries: Vec<Option<(Value, Value)>>,
    pub index: HashMap<Value, usize, FastHash>,
    pub set: bool,
    charged: i64,
}

impl HMap {
    pub fn new(set: bool) -> HMap {
        HMap { entries: vec![], index: HashMap::default(), set, charged: 0 }
    }
    pub fn recharge(&mut self) {
        let c = (self.entries.capacity() * 40 + self.index.capacity() * 32) as i64 + 48;
        mem_charge(c - self.charged);
        self.charged = c;
    }
    pub fn len(&self) -> usize {
        self.index.len()
    }
    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }
    pub fn get(&self, k: &Value) -> Option<&Value> {
        self.index.get(k).and_then(|&i| self.entries[i].as_ref().map(|e| &e.1))
    }
    pub fn get_mut(&mut self, k: &Value) -> Option<&mut Value> {
        match self.index.get(k) {
            Some(&i) => self.entries[i].as_mut().map(|e| &mut e.1),
            None => None,
        }
    }
    pub fn insert(&mut self, k: Value, v: Value) -> Option<Value> {
        if let Some(&i) = self.index.get(&k) {
            let e = self.entries[i].as_mut().unwrap();
            return Some(std::mem::replace(&mut e.1, v));
        }
        self.index.insert(k.clone(), self.entries.len());
        self.entries.push(Some((k, v)));
        self.recharge();
        None
    }
    pub fn remove(&mut self, k: &Value) -> Option<(Value, Value)> {
        let i = self.index.remove(k)?;
        let e = self.entries[i].take();
        if self.entries.len() > 32 && self.index.len() * 2 < self.entries.len() {
            self.compact();
        }
        e
    }
    fn compact(&mut self) {
        let old = std::mem::take(&mut self.entries);
        self.index.clear();
        for e in old.into_iter().flatten() {
            self.index.insert(e.0.clone(), self.entries.len());
            self.entries.push(Some(e));
        }
        self.recharge();
    }
    pub fn iter(&self) -> impl Iterator<Item = &(Value, Value)> {
        self.entries.iter().flatten()
    }
    pub fn clear(&mut self) {
        self.entries.clear();
        self.index.clear();
        self.recharge();
    }
    pub fn keys_vec(&self) -> Vec<Value> {
        self.iter().map(|e| e.0.clone()).collect()
    }
}

impl Clone for HMap {
    fn clone(&self) -> HMap {
        let mut m = HMap { entries: self.entries.clone(), index: self.index.clone(), set: self.set, charged: 0 };
        m.recharge();
        m
    }
}

impl Drop for HMap {
    fn drop(&mut self) {
        mem_charge(-self.charged);
    }
}

/// Ordered map (BTreeMap / BTreeSet). Keys carry the ordering descriptor of
/// the key type (`ord`), set by the first native that inserts with a known type.
#[derive(Debug, Default)]
pub struct HBMap {
    pub m: BTreeMap<BKey, Value>,
    pub set: bool,
    pub ord: Ord_,
    charged: i64,
}

impl HBMap {
    pub fn new(set: bool) -> HBMap {
        HBMap { m: BTreeMap::new(), set, ord: None, charged: 0 }
    }
    pub fn recharge(&mut self) {
        let c = (self.m.len() * 48) as i64 + 48;
        mem_charge(c - self.charged);
        self.charged = c;
    }
    /// Use the key order `ord` of the key type (re-sorting the keys present).
    pub fn set_ord(&mut self, ord: Ord_) {
        if ord.is_some() && self.ord.is_none() {
            self.ord = ord;
            // keys are compared by value (interior mutability of `Rc` cells is not part of the order)
            #[allow(clippy::mutable_key_type)]
            let old = std::mem::take(&mut self.m);
            for (k, v) in old {
                self.insert(k.v, v);
            }
        }
    }
    pub fn key(&self, k: Value) -> BKey {
        BKey { v: k, d: self.ord.clone() }
    }
    pub fn get(&self, k: &Value) -> Option<&Value> {
        self.m.get(&self.key(k.clone()))
    }
    pub fn get_mut(&mut self, k: &Value) -> Option<&mut Value> {
        let k = self.key(k.clone());
        self.m.get_mut(&k)
    }
    pub fn contains_key(&self, k: &Value) -> bool {
        self.m.contains_key(&self.key(k.clone()))
    }
    pub fn insert(&mut self, k: Value, v: Value) -> Option<Value> {
        let k = self.key(k);
        self.m.insert(k, v)
    }
    /// Insert unless present (sets keep the first key).
    pub fn insert_new(&mut self, k: Value, v: Value) {
        let k = self.key(k);
        self.m.entry(k).or_insert(v);
    }
    pub fn remove_entry(&mut self, k: &Value) -> Option<(Value, Value)> {
        let k = self.key(k.clone());
        self.m.remove_entry(&k).map(|(k, v)| (k.v, v))
    }
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (&Value, &Value)> {
        self.m.iter().map(|(k, v)| (&k.v, v))
    }
    pub fn len(&self) -> usize {
        self.m.len()
    }
    pub fn is_empty(&self) -> bool {
        self.m.is_empty()
    }
}

impl Clone for HBMap {
    fn clone(&self) -> HBMap {
        let mut m = HBMap { m: self.m.clone(), set: self.set, ord: self.ord.clone(), charged: 0 };
        m.recharge();
        m
    }
}

impl Drop for HBMap {
    fn drop(&mut self) {
        mem_charge(-self.charged);
    }
}

#[derive(Debug)]
pub struct Closure {
    pub func: u32,
    pub env: RefCell<Vec<Value>>,
    pub writeback: bool,
    /// a `move` closure that took ownership of Rc/cells: releases them when dropped
    pub owns: bool,
}

/// Shared mutable box: backs `Rc<T>` (with logical strong/weak counts),
/// `RefCell<T>` and `Cell<T>`.
#[derive(Debug)]
pub struct HCell {
    pub v: RefCell<Value>,
    pub strong: Cell<usize>,
    pub weak: Cell<usize>,
}

impl HCell {
    pub fn new(v: Value) -> Rc<HCell> {
        mem_charge(48);
        Rc::new(HCell { v: RefCell::new(v), strong: Cell::new(1), weak: Cell::new(0) })
    }
}

impl Drop for HCell {
    fn drop(&mut self) {
        mem_charge(-48);
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum PathElem {
    Field(u32),
    Index(usize),
    Key(Value),
    /// Elements `lo..hi` of a vector: what `&mut v[lo..hi]` refers to. Always
    /// the last element of a path (see `Place::push`).
    Slice(usize, usize),
}

/// `&mut` reference: an absolute stack slot (or, when `cell` is set, the
/// contents of a shared cell) plus a path inside it.
#[derive(Clone, Debug)]
pub struct Place {
    pub root: usize,
    /// fiber whose value stack holds `root`
    pub fiber: u32,
    pub path: Vec<PathElem>,
    pub cell: Option<Rc<HCell>>,
}

impl Place {
    pub fn stack(root: usize, fiber: u32) -> Place {
        Place { root, fiber, path: vec![], cell: None }
    }
    pub fn of_cell(c: Rc<HCell>) -> Place {
        Place { root: 0, fiber: 0, path: vec![], cell: Some(c) }
    }
    /// Go one step further into the place. A step inside a slice becomes a
    /// step inside the vector it is part of.
    #[inline]
    pub fn push(&mut self, el: PathElem) {
        if let Some(PathElem::Slice(lo, _)) = self.path.last() {
            let el = match el {
                PathElem::Index(i) => PathElem::Index(lo + i),
                PathElem::Slice(from, to) => PathElem::Slice(lo + from, lo + to),
                other => other,
            };
            self.path.pop();
            self.path.push(el);
            return;
        }
        self.path.push(el);
    }
    pub fn extend(&mut self, path: &[PathElem]) {
        for el in path {
            self.push(el.clone());
        }
    }
}

impl PartialEq for Place {
    fn eq(&self, o: &Place) -> bool {
        let cells = match (&self.cell, &o.cell) {
            (None, None) => true,
            (Some(a), Some(b)) => Rc::ptr_eq(a, b),
            _ => false,
        };
        cells && self.root == o.root && self.fiber == o.fiber && self.path == o.path
    }
}

// ------------------------------------------------------------------ values

#[derive(Clone, Debug, Default)]
pub enum Value {
    #[default]
    Unit,
    Bool(bool),
    Int(i64),
    Float(f64),
    Char(char),
    Str(Rc<HStr>),
    /// tuples, structs, ranges
    Tuple(Rc<HVec>),
    /// enum variant without fields
    Variant(u32),
    /// enum variant with fields
    Enum(u32, Rc<HVec>),
    /// Vec, arrays, slices, VecDeque
    Vec(Rc<HVec>),
    Map(Rc<HMap>),
    BMap(Rc<HBMap>),
    Func(u32),
    Closure(Rc<Closure>),
    Ref(Rc<Place>),
    Iter(Rc<RefCell<IterObj>>),
    /// `Rc<T>`: reads see through it like a reference
    Rc(Rc<HCell>),
    /// `RefCell<T>` / `Cell<T>`
    Cell(Rc<HCell>),
    /// `Weak<T>` (None = `Weak::new()`)
    Weak(Option<Rc<HCell>>),
}

impl Value {
    /// Holds no heap object (dropping it does nothing).
    #[inline(always)]
    pub fn is_scalar(&self) -> bool {
        matches!(self, Value::Unit | Value::Bool(_) | Value::Int(_) | Value::Float(_) | Value::Char(_) | Value::Variant(_) | Value::Func(_))
    }
    pub fn str(s: impl Into<String>) -> Value {
        Value::Str(Rc::new(HStr::new(s.into())))
    }
    pub fn tuple(v: Vec<Value>) -> Value {
        Value::Tuple(Rc::new(HVec::new(v)))
    }
    pub fn vec(v: Vec<Value>) -> Value {
        Value::Vec(Rc::new(HVec::new(v)))
    }
    pub fn some(v: Value) -> Value {
        Value::Enum(1, Rc::new(HVec::new(vec![v])))
    }
    pub fn none() -> Value {
        Value::Variant(0)
    }
    pub fn ok(v: Value) -> Value {
        Value::Enum(0, Rc::new(HVec::new(vec![v])))
    }
    pub fn err(v: Value) -> Value {
        Value::Enum(1, Rc::new(HVec::new(vec![v])))
    }
    pub fn opt(o: Option<Value>) -> Value {
        match o {
            Some(v) => Value::some(v),
            None => Value::none(),
        }
    }
    pub fn ordering(o: Ordering) -> Value {
        Value::Variant(match o {
            Ordering::Less => 0,
            Ordering::Equal => 1,
            Ordering::Greater => 2,
        })
    }
    pub fn tag(&self) -> Option<u32> {
        match self {
            Value::Variant(t) | Value::Enum(t, _) => Some(*t),
            _ => None,
        }
    }
    pub fn kind(&self) -> &'static str {
        match self {
            Value::Unit => "unit",
            Value::Bool(_) => "bool",
            Value::Int(_) => "int",
            Value::Float(_) => "float",
            Value::Char(_) => "char",
            Value::Str(_) => "str",
            Value::Tuple(_) => "tuple",
            Value::Variant(_) => "variant",
            Value::Enum(..) => "enum",
            Value::Vec(_) => "vec",
            Value::Map(_) => "map",
            Value::BMap(_) => "bmap",
            Value::Func(_) => "fn",
            Value::Closure(_) => "closure",
            Value::Ref(_) => "ref",
            Value::Iter(_) => "iter",
            Value::Rc(_) => "rc",
            Value::Cell(_) => "cell",
            Value::Weak(_) => "weak",
        }
    }
    /// Fields of a tuple/struct/enum payload.
    pub fn fields(&self) -> Option<&[Value]> {
        match self {
            Value::Tuple(h) | Value::Enum(_, h) => Some(&h.v),
            Value::Variant(_) => Some(&[]),
            _ => None,
        }
    }
}

fn rank(v: &Value) -> u8 {
    match v {
        Value::Unit => 0,
        Value::Bool(_) => 1,
        Value::Int(_) => 2,
        Value::Float(_) => 3,
        Value::Char(_) => 4,
        Value::Str(_) => 5,
        Value::Tuple(_) => 6,
        Value::Variant(_) | Value::Enum(..) => 7,
        Value::Vec(_) => 8,
        Value::Map(_) => 9,
        Value::BMap(_) => 10,
        Value::Func(_) => 11,
        Value::Closure(_) => 12,
        Value::Ref(_) => 13,
        Value::Iter(_) => 14,
        Value::Rc(_) => 15,
        Value::Cell(_) => 16,
        Value::Weak(_) => 17,
    }
}

impl PartialEq for Value {
    fn eq(&self, o: &Value) -> bool {
        match (self, o) {
            (Value::Unit, Value::Unit) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Int(a), Value::Int(b)) => a == b,
            (Value::Float(a), Value::Float(b)) => a == b,
            (Value::Char(a), Value::Char(b)) => a == b,
            (Value::Str(a), Value::Str(b)) => a.s == b.s,
            (Value::Tuple(a), Value::Tuple(b)) | (Value::Vec(a), Value::Vec(b)) => Rc::ptr_eq(a, b) || a.v == b.v,
            (Value::Variant(a), Value::Variant(b)) => a == b,
            (Value::Enum(t1, a), Value::Enum(t2, b)) => t1 == t2 && a.v == b.v,
            (Value::Map(a), Value::Map(b)) => a.len() == b.len() && a.iter().all(|(k, v)| b.get(k) == Some(v)),
            (Value::BMap(a), Value::BMap(b)) => a.m == b.m,
            (Value::Func(a), Value::Func(b)) => a == b,
            (Value::Closure(a), Value::Closure(b)) => Rc::ptr_eq(a, b),
            (Value::Ref(a), Value::Ref(b)) => a == b,
            (Value::Iter(a), Value::Iter(b)) => Rc::ptr_eq(a, b),
            (Value::Rc(a), Value::Rc(b)) | (Value::Cell(a), Value::Cell(b)) => Rc::ptr_eq(a, b) || *a.v.borrow() == *b.v.borrow(),
            (Value::Weak(a), Value::Weak(b)) => match (a, b) {
                (Some(x), Some(y)) => Rc::ptr_eq(x, y),
                (None, None) => true,
                _ => false,
            },
            _ => false,
        }
    }
}

impl Eq for Value {}

impl PartialOrd for Value {
    fn partial_cmp(&self, o: &Value) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl Ord for Value {
    fn cmp(&self, o: &Value) -> Ordering {
        match (self, o) {
            (Value::Unit, Value::Unit) => Ordering::Equal,
            (Value::Bool(a), Value::Bool(b)) => a.cmp(b),
            (Value::Int(a), Value::Int(b)) => a.cmp(b),
            (Value::Float(a), Value::Float(b)) => a.partial_cmp(b).unwrap_or(Ordering::Equal),
            (Value::Char(a), Value::Char(b)) => a.cmp(b),
            (Value::Str(a), Value::Str(b)) => a.s.cmp(&b.s),
            (Value::Tuple(a), Value::Tuple(b)) | (Value::Vec(a), Value::Vec(b)) => a.v.cmp(&b.v),
            (Value::Variant(_) | Value::Enum(..), Value::Variant(_) | Value::Enum(..)) => {
                let ta = self.tag().unwrap();
                let tb = o.tag().unwrap();
                ta.cmp(&tb).then_with(|| self.fields().unwrap_or(&[]).cmp(o.fields().unwrap_or(&[])))
            }
            (Value::BMap(a), Value::BMap(b)) => a.m.iter().cmp(b.m.iter()),
            (Value::Map(a), Value::Map(b)) => a.len().cmp(&b.len()),
            (Value::Rc(a), Value::Rc(b)) | (Value::Cell(a), Value::Cell(b)) => a.v.borrow().cmp(&b.v.borrow()),
            _ => rank(self).cmp(&rank(o)),
        }
    }
}

impl Hash for Value {
    fn hash<H: Hasher>(&self, h: &mut H) {
        rank(self).hash(h);
        match self {
            Value::Unit => {}
            Value::Bool(b) => b.hash(h),
            Value::Int(i) => i.hash(h),
            Value::Float(f) => f.to_bits().hash(h),
            Value::Char(c) => c.hash(h),
            Value::Str(s) => s.s.hash(h),
            Value::Tuple(v) | Value::Vec(v) => v.v.hash(h),
            Value::Variant(t) => {
                t.hash(h);
            }
            Value::Enum(t, v) => {
                t.hash(h);
                v.v.hash(h);
            }
            Value::BMap(m) => {
                for (k, v) in m.iter() {
                    k.hash(h);
                    v.hash(h);
                }
            }
            Value::Map(m) => m.len().hash(h),
            Value::Func(f) => f.hash(h),
            Value::Rc(c) | Value::Cell(c) => c.v.borrow().hash(h),
            _ => {}
        }
    }
}
