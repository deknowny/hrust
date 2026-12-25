//! Built-in functions and methods, keyed by the names the checker resolves
//! (`kind.method`, `Type::function`, ...). Each native gets its arguments as a
//! window of the value stack and an auxiliary operand (int type code or type id).

use std::cmp::Ordering;
use std::rc::Rc;

use crate::ast::FmtKind;
use crate::bytecode::IntOp;
use crate::check::FieldsKind;
use crate::format::Spec;
use crate::iter::{iter_value, IterObj};
use crate::ord::{cmp_d, cmp_total, ord_desc, Ord_};
use crate::perms::Access;
use crate::types::{Con, FloatTy, IntTy, Ty};
use crate::value::*;
use crate::vm::{
    float_to_int, int_bin, narrow, partial_cmp_values, round_f, type_err, widen, wrap, Args, FiberState, NativeFn, Sock, Trap, TrapKind,
    VResult, Vm,
};

#[path = "fsio.rs"]
pub(crate) mod fsio;

fn int(v: &Value) -> VResult<i64> {
    match v {
        Value::Int(i) => Ok(*i),
        v => Err(type_err("int", v)),
    }
}
fn flt(v: &Value) -> VResult<f64> {
    match v {
        Value::Float(f) => Ok(*f),
        v => Err(type_err("float", v)),
    }
}
fn chr(v: &Value) -> VResult<char> {
    match v {
        Value::Char(c) => Ok(*c),
        v => Err(type_err("char", v)),
    }
}
fn boo(v: &Value) -> VResult<bool> {
    match v {
        Value::Bool(b) => Ok(*b),
        v => Err(type_err("bool", v)),
    }
}
fn sv(v: &Value) -> VResult<Rc<HStr>> {
    match v {
        Value::Str(h) => Ok(h.clone()),
        v => Err(type_err("str", v)),
    }
}
fn vv(v: &Value) -> VResult<Rc<HVec>> {
    match v {
        Value::Vec(h) => Ok(h.clone()),
        v => Err(type_err("vec", v)),
    }
}
fn usz(v: &Value) -> VResult<usize> {
    Ok(int(v)? as u64 as usize)
}
fn ity(aux: u32) -> IntTy {
    IntTy::from_code(aux)
}
fn fty(aux: u32) -> FloatTy {
    if aux == 0 {
        FloatTy::F32
    } else {
        FloatTy::F64
    }
}
fn ordv(o: Ordering) -> Value {
    Value::ordering(o)
}
fn ord_of(v: &Value) -> VResult<Ordering> {
    match v {
        Value::Variant(0) => Ok(Ordering::Less),
        Value::Variant(1) => Ok(Ordering::Equal),
        Value::Variant(2) => Ok(Ordering::Greater),
        v => Err(type_err("Ordering", v)),
    }
}
fn some_inner(v: &Value) -> Option<Value> {
    match v {
        Value::Enum(1, h) => Some(h.v[0].clone()),
        _ => None,
    }
}
fn place_of(v: &Value) -> VResult<Place> {
    match v {
        Value::Ref(p) => Ok((**p).clone()),
        v => Err(type_err("&mut reference", v)),
    }
}
fn sub_ref(p: &Place, e: PathElem) -> Value {
    let mut np = p.clone();
    np.push(e);
    Value::Ref(Rc::new(np))
}
fn charge_mem(bytes: u64) -> VResult<()> {
    if !mem_fits(bytes) {
        return Err(Trap { kind: TrapKind::Memory, pos: None });
    }
    Ok(())
}
/// `Rc` handle behind an argument (following `&mut` references, not unwrapping the Rc).
fn rc_handle(vm: &Vm, a: Args, i: usize) -> VResult<Rc<HCell>> {
    match vm.unref(&vm.raw(a, i))? {
        Value::Rc(h) => Ok(h),
        v => Err(type_err("Rc", &v)),
    }
}

/// `RefCell` / `Cell` handle behind an argument (through `&mut` and `Rc`).
fn cell_handle(vm: &Vm, a: Args, i: usize) -> VResult<Rc<HCell>> {
    match vm.arg(a, i)? {
        Value::Cell(h) => Ok(h),
        v => Err(type_err("RefCell", &v)),
    }
}

/// `Clone::clone`: cells are copied (a new cell), `Rc`s are shared (strong + 1).
pub fn deep_clone(v: &Value) -> Value {
    match v {
        Value::Cell(c) => Value::Cell(HCell::new(deep_clone(&c.v.borrow()))),
        Value::Rc(h) => {
            h.strong.set(h.strong.get() + 1);
            Value::Rc(h.clone())
        }
        Value::Weak(Some(h)) => {
            h.weak.set(h.weak.get() + 1);
            v.clone()
        }
        Value::Enum(SENDER_TAG, h) => {
            if let Some(Value::Cell(c)) = h.v.first() {
                chan_add_senders(c, 1);
            }
            v.clone()
        }
        Value::Tuple(h) if h.v.iter().any(crate::vm::holds_owner) => Value::tuple(h.v.iter().map(deep_clone).collect()),
        Value::Vec(h) if h.v.iter().any(crate::vm::holds_owner) => Value::vec(h.v.iter().map(deep_clone).collect()),
        Value::Enum(t, h) if h.v.iter().any(crate::vm::holds_owner) => {
            Value::Enum(*t, Rc::new(HVec::new(h.v.iter().map(deep_clone).collect())))
        }
        _ => v.clone(),
    }
}

fn chan_add_senders(c: &HCell, d: i64) {
    if let Value::Tuple(t) = &mut *c.v.borrow_mut() {
        if let Value::Int(n) = &mut Rc::make_mut(t).v[1] {
            *n += d;
        }
    }
}

/// (queue length, live senders) of a channel cell
fn chan_state(c: &HCell) -> (usize, i64) {
    match &*c.v.borrow() {
        Value::Tuple(t) => {
            let q = match &t.v[0] {
                Value::Vec(v) => v.v.len(),
                _ => 0,
            };
            let s = match t.v[1] {
                Value::Int(n) => n,
                _ => 0,
            };
            (q, s)
        }
        _ => (0, 0),
    }
}

fn chan_pop(c: &HCell) -> Option<Value> {
    match &mut *c.v.borrow_mut() {
        Value::Tuple(t) => match &mut Rc::make_mut(t).v[0] {
            Value::Vec(q) if !q.v.is_empty() => Some(Rc::make_mut(q).v.remove(0)),
            _ => None,
        },
        _ => None,
    }
}

fn chan_of(vm: &Vm, a: Args, i: usize) -> VResult<Rc<HCell>> {
    match vm.arg(a, i)? {
        Value::Enum(_, h) => match h.v.first() {
            Some(Value::Cell(c)) => Ok(c.clone()),
            _ => Err(Trap::internal("bad channel")),
        },
        v => Err(type_err("channel", &v)),
    }
}

/// Receive from a channel, waiting for a message while senders are alive.
pub fn chan_recv(vm: &mut Vm, c: &Rc<HCell>) -> VResult<Option<Value>> {
    let c2 = c.clone();
    vm.block_on(&move |_| {
        let (q, s) = chan_state(&c2);
        q > 0 || s <= 0
    })?;
    let v = chan_pop(c);
    if v.is_some() {
        vm.events += 1;
    }
    Ok(v)
}

fn io_err(e: &std::io::Error) -> Value {
    Value::tuple(vec![Value::str(e.to_string()), Value::str(format!("{:?}", e))])
}

/// `io::ErrorKind` by name (`hrust_rt::io_error`).
pub fn io_kind(name: &str) -> std::io::ErrorKind {
    use std::io::ErrorKind as K;
    match name {
        "NotFound" => K::NotFound,
        "PermissionDenied" => K::PermissionDenied,
        "ConnectionRefused" => K::ConnectionRefused,
        "ConnectionReset" => K::ConnectionReset,
        "NotConnected" => K::NotConnected,
        "InvalidInput" => K::InvalidInput,
        "InvalidData" => K::InvalidData,
        "TimedOut" => K::TimedOut,
        "UnexpectedEof" => K::UnexpectedEof,
        "WriteZero" => K::WriteZero,
        "Unsupported" => K::Unsupported,
        _ => K::Other,
    }
}

fn io_res(r: std::io::Result<Value>) -> Value {
    match r {
        Ok(v) => Value::ok(v),
        Err(e) => Value::err(io_err(&e)),
    }
}

/// Path argument checked against `--allow-read` / `--allow-write`; outside the
/// grant the call returns an `io::Error` of kind `PermissionDenied` (an
/// ordinary value, as with hrust-std).
fn fs_path(vm: &Vm, a: Args, i: usize, access: Access) -> VResult<Result<std::path::PathBuf, Value>> {
    let p = sv(&vm.arg(a, i)?)?;
    Ok(checked_path(vm, &p.s, access).map_err(|m| io_err(&std::io::Error::new(std::io::ErrorKind::PermissionDenied, m))))
}

macro_rules! fs_arg {
    ($vm:expr, $a:expr, $i:expr, $access:expr) => {
        match fs_path($vm, $a, $i, $access)? {
            Ok(p) => p,
            Err(e) => return Ok(Value::err(e)),
        }
    };
}

fn checked_path(vm: &Vm, path: &str, access: Access) -> Result<std::path::PathBuf, String> {
    if let Some(context) = &vm.host.process_context {
        vm.perms.check_path(&context.directory.join(path).to_string_lossy(), access)
    } else {
        vm.perms.check_path(path, access)
    }
}

fn child_environment(vm: &Vm, envs: &mut Vec<(String, String)>, clear: &mut bool, dir: &mut String) {
    if let Some(context) = &vm.host.process_context {
        *dir = context.directory.join(&*dir).to_string_lossy().into_owned();
        if !*clear {
            let mut selected = context.env.clone();
            selected.append(envs);
            *envs = selected;
            *clear = true;
        }
    }
}

fn native_string(value: &Value) -> VResult<String> {
    Ok(sv(value)?.s.clone())
}

fn native_strings(value: &Value) -> VResult<Vec<String>> {
    vv(value)?.v.iter().map(native_string).collect()
}

fn native_bytes(value: &Value) -> VResult<Vec<u8>> {
    vv(value)?.v.iter().map(|value| int(value).map(|byte| byte as u8)).collect()
}

fn native_byte_values(bytes: Vec<u8>) -> Value {
    Value::vec(bytes.into_iter().map(|byte| Value::Int(byte as i64)).collect())
}

fn denied_io(message: String) -> Value {
    Value::err(io_err(&std::io::Error::new(std::io::ErrorKind::PermissionDenied, message)))
}

fn child_op(vm: &mut Vm, args: Args, operation: impl FnOnce(&mut crate::process_ops::Process) -> std::io::Result<Value>) -> VResult<Value> {
    let token = int(&vm.arg(args, 0)?)? as u64;
    let result =
        vm.off_cpu(|vm| vm.processes.get(token).and_then(|process| operation(&mut process.lock().unwrap_or_else(|e| e.into_inner()))))?;
    Ok(io_res(result))
}

/// Connect to the first address of `host:port` that answers (timeout in ms, 0 = none).
fn tcp_connect(host: &str, port: u16, ms: u64) -> std::io::Result<std::net::TcpStream> {
    use std::net::ToSocketAddrs;
    let mut last = std::io::Error::new(std::io::ErrorKind::NotFound, "could not resolve to any address");
    for addr in (host, port).to_socket_addrs()? {
        let c = if ms > 0 {
            std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(ms))
        } else {
            std::net::TcpStream::connect(addr)
        };
        match c {
            Ok(s) => return Ok(s),
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn add_socket(vm: &mut Vm, s: Sock) -> u64 {
    let id = vm.next_socket;
    vm.next_socket += 1;
    vm.sockets.insert(id, s);
    id
}

fn fiber_id(vm: &Vm, a: Args, i: usize) -> VResult<u32> {
    Ok(int(&vm.arg(a, i)?)? as u32)
}

fn n(f: NativeFn) -> Option<NativeFn> {
    Some(f)
}

// ------------------------------------------------------------------ mutation helpers

fn str_mut<R>(vm: &mut Vm, r: &Value, f: impl FnOnce(&mut String) -> VResult<R>) -> VResult<R> {
    vm.with_mut(r, |slot| match slot {
        Value::Str(h) => {
            let hh = Rc::make_mut(h);
            let out = f(&mut hh.s);
            hh.recharge();
            out
        }
        v => Err(type_err("String", v)),
    })
}

/// Element type of a Vec/slice/array type (the receiver type of slice methods).
fn vec_mut<R>(vm: &mut Vm, r: &Value, f: impl FnOnce(&mut Vec<Value>) -> VResult<R>) -> VResult<R> {
    vm.with_mut(r, |slot| match slot {
        Value::Vec(h) => {
            let hh = Rc::make_mut(h);
            let out = f(&mut hh.v);
            hh.recharge();
            out
        }
        v => Err(type_err("Vec", v)),
    })
}

enum MapRef<'a> {
    H(&'a mut HMap),
    B(&'a mut HBMap),
}

impl MapRef<'_> {
    /// Path element of the value under `k` (which must be present): the
    /// entry's slot for hash maps (no rehashing on each access), the key for
    /// ordered maps.
    fn slot(&self, k: Value) -> PathElem {
        match self {
            MapRef::H(m) => match m.index.get(&k) {
                Some(&i) => PathElem::Index(i),
                None => PathElem::Key(k),
            },
            MapRef::B(_) => PathElem::Key(k),
        }
    }
    fn insert(&mut self, k: Value, v: Value) -> Option<Value> {
        match self {
            MapRef::H(m) => m.insert(k, v),
            MapRef::B(m) => {
                let r = m.insert(k, v);
                m.recharge();
                r
            }
        }
    }
    fn remove(&mut self, k: &Value) -> Option<(Value, Value)> {
        match self {
            MapRef::H(m) => m.remove(k),
            MapRef::B(m) => m.remove_entry(k),
        }
    }
    fn contains(&self, k: &Value) -> bool {
        match self {
            MapRef::H(m) => m.index.contains_key(k),
            MapRef::B(m) => m.contains_key(k),
        }
    }
    fn clear(&mut self) {
        match self {
            MapRef::H(m) => m.clear(),
            MapRef::B(m) => {
                m.m.clear();
                m.recharge()
            }
        }
    }
}

/// Mutate the map behind `r`; `x` is the map's type (sets the key order of an
/// ordered map), `u32::MAX` if unknown.
fn map_mut<R>(vm: &mut Vm, r: &Value, x: u32, f: impl FnOnce(&mut MapRef) -> VResult<R>) -> VResult<R> {
    let ord = vm.key_ord(x);
    vm.with_mut(r, |slot| match slot {
        Value::Map(h) => {
            let hh = Rc::make_mut(h);
            f(&mut MapRef::H(hh))
        }
        Value::BMap(h) => {
            let hh = Rc::make_mut(h);
            hh.set_ord(ord);
            let out = f(&mut MapRef::B(hh));
            hh.recharge();
            out
        }
        v => Err(type_err("map", v)),
    })
}

/// Snapshot of map entries in iteration order.
fn map_pairs(v: &Value) -> VResult<Vec<(Value, Value)>> {
    Ok(match v {
        Value::Map(m) => m.iter().cloned().collect(),
        Value::BMap(m) => m.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        v => return Err(type_err("map", v)),
    })
}
fn map_get(v: &Value, k: &Value) -> VResult<Option<Value>> {
    Ok(match v {
        Value::Map(m) => m.get(k).cloned(),
        Value::BMap(m) => m.get(k).cloned(),
        v => return Err(type_err("map", v)),
    })
}
fn map_len(v: &Value) -> VResult<usize> {
    Ok(match v {
        Value::Map(m) => m.len(),
        Value::BMap(m) => m.len(),
        v => return Err(type_err("map", v)),
    })
}
fn is_set(v: &Value) -> bool {
    match v {
        Value::Map(m) => m.set,
        Value::BMap(m) => m.set,
        _ => false,
    }
}

fn seq(items: Vec<Value>) -> Value {
    let n = items.len();
    iter_value(IterObj::Seq { items: Rc::new(HVec::new(items)), front: 0, back: n })
}

fn range_bounds(r: &Value, len: usize) -> VResult<(usize, usize)> {
    let f = r.fields().ok_or_else(|| type_err("range", r))?;
    let lo = match &f[0] {
        Value::Int(i) => *i as u64 as usize,
        _ => 0,
    };
    let hi = match &f[1] {
        Value::Int(i) => {
            let h = *i as u64 as usize;
            if matches!(f[2], Value::Bool(true)) {
                h + 1
            } else {
                h
            }
        }
        _ => len,
    };
    Ok((lo, hi))
}

fn check_slice_range(lo: usize, hi: usize, len: usize) -> VResult<()> {
    if lo > hi {
        return Err(Trap::panic(format!("slice index starts at {} but ends at {}", lo, hi)));
    }
    if hi > len {
        return Err(Trap::panic(format!("range end index {} out of range for slice of length {}", hi, len)));
    }
    Ok(())
}

fn check_str_range(s: &str, lo: usize, hi: usize) -> VResult<()> {
    let show = |s: &str| -> String {
        if s.len() > 256 {
            format!("{}[...]", &s[..s.floor_char_boundary_compat(256)])
        } else {
            s.to_string()
        }
    };
    if hi > s.len() {
        return Err(Trap::panic(format!("byte index {} is out of bounds of `{}`", hi, show(s))));
    }
    if lo > hi {
        return Err(Trap::panic(format!("begin <= end ({} <= {}) when slicing `{}`", lo, hi, show(s))));
    }
    for i in [lo, hi] {
        if !s.is_char_boundary(i) {
            let start = (0..i).rev().find(|&k| s.is_char_boundary(k)).unwrap_or(0);
            let c = s[start..].chars().next().unwrap();
            return Err(Trap::panic(format!(
                "byte index {} is not a char boundary; it is inside {:?} (bytes {}..{}) of `{}`",
                i,
                c,
                start,
                start + c.len_utf8(),
                show(s)
            )));
        }
    }
    Ok(())
}

trait FloorBoundary {
    fn floor_char_boundary_compat(&self, i: usize) -> usize;
}
impl FloorBoundary for str {
    fn floor_char_boundary_compat(&self, i: usize) -> usize {
        let mut i = i.min(self.len());
        while !self.is_char_boundary(i) {
            i -= 1;
        }
        i
    }
}

// ------------------------------------------------------------------ string patterns

enum Pat {
    Char(char),
    Str(String),
    Chars(Vec<char>),
    Fn(Value),
}

fn pat_of(v: &Value) -> VResult<Pat> {
    Ok(match v {
        Value::Char(c) => Pat::Char(*c),
        Value::Str(s) => Pat::Str(s.s.clone()),
        Value::Vec(h) => Pat::Chars(h.v.iter().filter_map(|x| if let Value::Char(c) = x { Some(*c) } else { None }).collect()),
        Value::Func(_) | Value::Closure(_) => Pat::Fn(v.clone()),
        v => return Err(type_err("pattern", v)),
    })
}

/// Length of a match of `p` at byte `i` of `s`.
fn match_at(vm: &mut Vm, s: &str, i: usize, p: &Pat) -> VResult<Option<usize>> {
    Ok(match p {
        Pat::Str(t) => {
            if s[i..].starts_with(t.as_str()) {
                Some(t.len())
            } else {
                None
            }
        }
        Pat::Char(c) => match s[i..].chars().next() {
            Some(x) if x == *c => Some(x.len_utf8()),
            _ => None,
        },
        Pat::Chars(cs) => match s[i..].chars().next() {
            Some(x) if cs.contains(&x) => Some(x.len_utf8()),
            _ => None,
        },
        Pat::Fn(f) => match s[i..].chars().next() {
            Some(x) => {
                let r = vm.call_value(f, &[Value::Char(x)])?;
                if boo(&vm.deref(&r)?)? {
                    Some(x.len_utf8())
                } else {
                    None
                }
            }
            None => None,
        },
    })
}

/// All non-overlapping matches (start, len), left to right.
fn find_all(vm: &mut Vm, s: &str, p: &Pat, limit: usize) -> VResult<Vec<(usize, usize)>> {
    vm.charge(s.len() as u64 / 8 + 1)?;
    let mut out = Vec::new();
    if let Pat::Str(t) = p {
        if t.is_empty() {
            let mut idx: Vec<usize> = s.char_indices().map(|(i, _)| i).collect();
            idx.push(s.len());
            return Ok(idx.into_iter().take(limit).map(|i| (i, 0)).collect());
        }
        let mut start = 0;
        while out.len() < limit {
            match s[start..].find(t.as_str()) {
                Some(k) => {
                    out.push((start + k, t.len()));
                    start += k + t.len();
                }
                None => break,
            }
        }
        return Ok(out);
    }
    let mut i = 0;
    while i < s.len() && out.len() < limit {
        if let Some(l) = match_at(vm, s, i, p)? {
            out.push((i, l));
            i += l.max(1);
        } else {
            i += s[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
        }
    }
    Ok(out)
}

fn split_by(vm: &mut Vm, s: &str, p: &Pat, limit: usize) -> VResult<Vec<String>> {
    if let Pat::Str(t) = p {
        if t.is_empty() {
            let mut v = vec![String::new()];
            v.extend(s.chars().map(|c| c.to_string()));
            v.push(String::new());
            return Ok(v);
        }
    }
    let ms = find_all(vm, s, p, limit.saturating_sub(1))?;
    let mut out = Vec::new();
    let mut last = 0;
    for (st, l) in ms {
        out.push(s[last..st].to_string());
        last = st + l;
    }
    out.push(s[last..].to_string());
    Ok(out)
}

fn strs(v: Vec<String>) -> Vec<Value> {
    v.into_iter().map(Value::str).collect()
}

// ------------------------------------------------------------------ sorting

fn merge_sort(vm: &mut Vm, items: Vec<Value>, cmp: &mut dyn FnMut(&mut Vm, &Value, &Value) -> VResult<Ordering>) -> VResult<Vec<Value>> {
    let n = items.len();
    if n < 2 {
        return Ok(items);
    }
    let mut a = items;
    let mut width = 1;
    while width < n {
        vm.charge(n as u64)?;
        let mut out = Vec::with_capacity(n);
        let mut i = 0;
        while i < n {
            let mid = (i + width).min(n);
            let end = (i + 2 * width).min(n);
            let (mut l, mut r) = (i, mid);
            while l < mid && r < end {
                if cmp(vm, &a[r], &a[l])? == Ordering::Less {
                    out.push(a[r].clone());
                    r += 1;
                } else {
                    out.push(a[l].clone());
                    l += 1;
                }
            }
            out.extend_from_slice(&a[l..mid]);
            out.extend_from_slice(&a[r..end]);
            i = end;
        }
        a = out;
        width *= 2;
    }
    Ok(a)
}

fn value_cmp(a: &Value, b: &Value) -> Ordering {
    partial_cmp_values(a, b).unwrap_or(Ordering::Equal)
}

// ------------------------------------------------------------------ type-directed helpers

impl<'p> Vm<'p> {
    pub fn ty(&self, id: u32) -> &'p Ty {
        let prog: &'p crate::bytecode::Program = self.prog;
        &prog.types[id as usize]
    }

    /// Ordering descriptor of type `x` (part 0), its element type (1) or key type (2);
    /// `u32::MAX` = unknown type.
    fn ord_part(&mut self, x: u32, part: u8) -> Ord_ {
        if x as usize >= self.prog.types.len() {
            return None;
        }
        if let Some(d) = self.ord_cache.get(&(x, part)) {
            return d.clone();
        }
        let prog: &'p crate::bytecode::Program = self.prog;
        let t = &prog.types[x as usize];
        let d = match part {
            0 => Some(t),
            1 => crate::ord::elem_ty(t),
            _ => crate::ord::key_ty(t),
        }
        .and_then(|t| ord_desc(prog, t));
        self.ord_cache.insert((x, part), d.clone());
        d
    }
    pub fn ord_of(&mut self, x: u32) -> Ord_ {
        self.ord_part(x, 0)
    }
    pub fn elem_ord(&mut self, x: u32) -> Ord_ {
        self.ord_part(x, 1)
    }
    pub fn key_ord(&mut self, x: u32) -> Ord_ {
        self.ord_part(x, 2)
    }

    pub fn default_value(&mut self, t: &Ty) -> VResult<Value> {
        Ok(match t {
            Ty::Int(_) => Value::Int(0),
            Ty::Float(_) => Value::Float(0.0),
            Ty::Bool => Value::Bool(false),
            Ty::Char => Value::Char('\0'),
            Ty::Str | Ty::App(Con::String, _) => Value::str(String::new()),
            Ty::Tuple(ts) if ts.is_empty() => Value::Unit,
            Ty::Tuple(ts) => {
                let mut v = Vec::new();
                for x in ts {
                    v.push(self.default_value(x)?);
                }
                Value::tuple(v)
            }
            Ty::Array(e, n) => {
                let d = self.default_value(e)?;
                Value::vec(vec![d; *n])
            }
            Ty::App(Con::Vec, _) | Ty::App(Con::Deque, _) | Ty::App(Con::Slice, _) => Value::vec(vec![]),
            Ty::App(Con::HashMap, _) => Value::Map(Rc::new(HMap::new(false))),
            Ty::App(Con::HashSet, _) => Value::Map(Rc::new(HMap::new(true))),
            Ty::App(c @ (Con::BTreeMap | Con::BTreeSet), a) => {
                let mut m = HBMap::new(*c == Con::BTreeSet);
                m.set_ord(a.first().and_then(|k| ord_desc(self.prog, k)));
                Value::BMap(Rc::new(m))
            }
            Ty::App(Con::Option, _) => Value::none(),
            Ty::Adt(a) => {
                let prog: &'p crate::bytecode::Program = self.prog;
                let adt = &prog.adts[*a as usize];
                if let Some(f) = adt.default_fn {
                    return self.call_func(f, &[]);
                }
                let var = &adt.variants[0];
                let mut v = Vec::new();
                for (_, ft) in &var.fields {
                    v.push(self.default_value(ft)?);
                }
                if adt.is_enum {
                    if v.is_empty() {
                        Value::Variant(0)
                    } else {
                        Value::Enum(0, Rc::new(HVec::new(v)))
                    }
                } else if var.kind == FieldsKind::Unit {
                    Value::tuple(vec![])
                } else {
                    Value::tuple(v)
                }
            }
            _ => return Err(Trap::internal("no default value for this type")),
        })
    }

    pub fn collect_into(&mut self, it: Value, target: &Ty) -> VResult<Value> {
        let it = self.into_iter(it, 0)?;
        match target {
            Ty::App(Con::Result, a) | Ty::App(Con::Option, a) => {
                let is_res = matches!(target, Ty::App(Con::Result, _));
                let mut items = Vec::new();
                while let Some(x) = self.iter_next_value(&it)? {
                    let x = self.deref(&x)?;
                    match (&x, is_res) {
                        (Value::Enum(0, h), true) | (Value::Enum(1, h), false) => items.push(h.v[0].clone()),
                        (Value::Enum(1, _), true) => return Ok(x),
                        (Value::Variant(0), false) => return Ok(Value::none()),
                        _ => return Err(type_err("Result/Option", &x)),
                    }
                }
                let inner = self.collect_into(seq(items), &a[0])?;
                Ok(if is_res { Value::ok(inner) } else { Value::some(inner) })
            }
            Ty::App(Con::String, _) => {
                let mut s = String::new();
                while let Some(x) = self.iter_next_value(&it)? {
                    match self.deref(&x)? {
                        Value::Char(c) => s.push(c),
                        Value::Str(t) => s.push_str(&t.s),
                        v => return Err(type_err("char or str", &v)),
                    }
                    if s.len().is_multiple_of(4096) {
                        charge_mem(s.len() as u64)?;
                    }
                }
                Ok(Value::str(s))
            }
            Ty::App(Con::HashMap, _) | Ty::App(Con::HashSet, _) => {
                let set = matches!(target, Ty::App(Con::HashSet, _));
                let mut m = HMap::new(set);
                while let Some(x) = self.iter_next_value(&it)? {
                    let x = self.deref(&x)?;
                    if set {
                        if m.get(&x).is_none() {
                            m.insert(x, Value::Unit);
                        }
                    } else {
                        let f = x.fields().ok_or_else(|| type_err("pair", &x))?;
                        m.insert(self.deref(&f[0])?, self.deref(&f[1])?);
                    }
                    if mem_exceeded() {
                        return Err(Trap { kind: TrapKind::Memory, pos: None });
                    }
                }
                Ok(Value::Map(Rc::new(m)))
            }
            Ty::App(Con::BTreeMap, _) | Ty::App(Con::BTreeSet, _) => {
                let set = matches!(target, Ty::App(Con::BTreeSet, _));
                let mut m = HBMap::new(set);
                m.set_ord(crate::ord::key_ty(target).and_then(|k| ord_desc(self.prog, k)));
                while let Some(x) = self.iter_next_value(&it)? {
                    let x = self.deref(&x)?;
                    if set {
                        m.insert_new(x, Value::Unit);
                    } else {
                        let f = x.fields().ok_or_else(|| type_err("pair", &x))?;
                        m.insert(self.deref(&f[0])?, self.deref(&f[1])?);
                    }
                }
                m.recharge();
                Ok(Value::BMap(Rc::new(m)))
            }
            _ => {
                // `s.chars().collect::<Vec<char>>()`: straight from the string
                if let Value::Iter(rc) = &it {
                    if let Ok(mut b) = rc.try_borrow_mut() {
                        if let IterObj::Chars { s, front, back } = &mut *b {
                            let v: Vec<Value> = s.s[*front..*back].chars().map(Value::Char).collect();
                            *front = *back;
                            self.charge(v.len() as u64)?;
                            charge_mem((v.len() * SLOT) as u64)?;
                            return Ok(Value::vec(v));
                        }
                    }
                }
                let mut v = Vec::new();
                while let Some(x) = self.iter_next_value(&it)? {
                    v.push(x);
                    if v.len() % 1024 == 0 {
                        charge_mem((v.len() * SLOT) as u64)?;
                    }
                }
                Ok(Value::vec(v))
            }
        }
    }

    fn iter_of(&mut self, a: Args, i: usize) -> VResult<Value> {
        let v = self.raw(a, i);
        match v {
            Value::Iter(_) => Ok(v),
            Value::Ref(_) => {
                let d = self.deref(&v)?;
                if let Value::Iter(_) = d {
                    return Ok(d);
                }
                self.into_iter(v, 0)
            }
            other => self.into_iter(other, 0),
        }
    }

    fn collect_items(&mut self, v: Value) -> VResult<Vec<Value>> {
        let it = self.into_iter(v, 0)?;
        let mut out = Vec::new();
        while let Some(x) = self.iter_next_value(&it)? {
            out.push(x);
        }
        Ok(out)
    }
}

fn adapter(vm: &mut Vm, a: Args, mk: impl FnOnce(Value) -> IterObj) -> VResult<Value> {
    let inner = vm.iter_of(a, 0)?;
    Ok(iter_value(mk(inner)))
}

fn int_parse(s: &str, t: IntTy) -> Result<i64, u32> {
    macro_rules! p {
        ($ty:ty) => {
            s.parse::<$ty>().map(|v| v as i64).map_err(|e| match e.kind() {
                std::num::IntErrorKind::Empty => 0,
                std::num::IntErrorKind::InvalidDigit => 1,
                std::num::IntErrorKind::PosOverflow => 2,
                std::num::IntErrorKind::NegOverflow => 3,
                _ => 4,
            })
        };
    }
    match t {
        IntTy::I8 => p!(i8),
        IntTy::I16 => p!(i16),
        IntTy::I32 => p!(i32),
        IntTy::I64 | IntTy::Isize => p!(i64),
        IntTy::U8 => p!(u8),
        IntTy::U16 => p!(u16),
        IntTy::U32 => p!(u32),
        IntTy::U64 | IntTy::Usize => p!(u64),
    }
}

fn int_radix(s: &str, r: u32, t: IntTy) -> Result<i64, u32> {
    macro_rules! p {
        ($ty:ty) => {
            <$ty>::from_str_radix(s, r).map(|v| v as i64).map_err(|e| match e.kind() {
                std::num::IntErrorKind::Empty => 0,
                std::num::IntErrorKind::InvalidDigit => 1,
                std::num::IntErrorKind::PosOverflow => 2,
                std::num::IntErrorKind::NegOverflow => 3,
                _ => 4,
            })
        };
    }
    match t {
        IntTy::I8 => p!(i8),
        IntTy::I16 => p!(i16),
        IntTy::I32 => p!(i32),
        IntTy::I64 | IntTy::Isize => p!(i64),
        IntTy::U8 => p!(u8),
        IntTy::U16 => p!(u16),
        IntTy::U32 => p!(u32),
        IntTy::U64 | IntTy::Usize => p!(u64),
    }
}

fn opt_int(t: IntTy, v: Option<i128>) -> Value {
    match v.and_then(|x| narrow(t, x)) {
        Some(x) => Value::some(Value::Int(x)),
        None => Value::none(),
    }
}

fn ipow(t: IntTy, base: i64, e: u32) -> Option<i64> {
    let mut acc: i128 = 1;
    let b = widen(t, base);
    for _ in 0..e {
        acc = acc.checked_mul(b)?;
        if acc < t.min() || acc > t.max() {
            return None;
        }
    }
    narrow(t, acc)
}

fn sat(t: IntTy, v: i128) -> i64 {
    narrow(t, v.clamp(t.min(), t.max())).unwrap()
}

/// Look up a native by key.
pub fn lookup(key: &str) -> Option<NativeFn> {
    if key.starts_with("host.call:") {
        return n(crate::engine::host_call);
    }
    if let Some(rest) = key.strip_prefix("cast.int:") {
        let _ = rest;
        return n(|vm, a, x| {
            let v = int(&vm.arg(a, 0)?)?;
            let from = ity(x >> 8);
            let to = ity(x & 0xff);
            Ok(Value::Int(wrap(to, widen(from, v))))
        });
    }
    if key.starts_with("cast.int_float:") {
        return n(|vm, a, x| {
            let v = int(&vm.arg(a, 0)?)?;
            let from = ity(x >> 8);
            Ok(Value::Float(round_f(fty(x & 0xff), widen(from, v) as f64)))
        });
    }
    match key {
        // ---------------------------------------------------------- misc / std functions
        "identity"
        | "any.borrow"
        | "any.as_ref"
        | "opt.as_ref"
        | "opt.as_deref"
        | "opt.cloned"
        | "opt.copied"
        | "res.as_ref"
        | "res.cloned"
        | "res.copied"
        | "iter.cloned"
        | "iter.copied"
        | "iter.into_iter"
        | "iter.iter"
        | "string.into_boxed_str"
        | "vec.into_boxed_slice"
        | "slice.as_slice"
        | "string.as_mut_str" => n(|vm, a, _| vm.arg(a, 0)),
        "iter.by_ref" => n(|vm, a, _| vm.iter_of(a, 0)),
        "drop" => n(|vm, a, _| {
            let v = vm.unref(&vm.raw(a, 0))?;
            vm.release(v);
            Ok(Value::Unit)
        }),
        // ---------------------------------------------------------- Rc / Weak / RefCell / Cell
        "Rc::new" => n(|vm, a, _| Ok(Value::Rc(HCell::new(vm.unref(&vm.raw(a, 0))?)))),
        "rc.clone" | "Rc::clone" => n(|vm, a, _| {
            let h = rc_handle(vm, a, 0)?;
            h.strong.set(h.strong.get() + 1);
            Ok(Value::Rc(h))
        }),
        "Rc::strong_count" => n(|vm, a, _| Ok(Value::Int(rc_handle(vm, a, 0)?.strong.get() as i64))),
        "Rc::weak_count" => n(|vm, a, _| Ok(Value::Int(rc_handle(vm, a, 0)?.weak.get() as i64))),
        "Rc::downgrade" => n(|vm, a, _| {
            let h = rc_handle(vm, a, 0)?;
            h.weak.set(h.weak.get() + 1);
            Ok(Value::Weak(Some(h)))
        }),
        "Rc::ptr_eq" => n(|vm, a, _| Ok(Value::Bool(Rc::ptr_eq(&rc_handle(vm, a, 0)?, &rc_handle(vm, a, 1)?)))),
        "Rc::try_unwrap" => n(|vm, a, _| {
            let h = rc_handle(vm, a, 0)?;
            if h.strong.get() == 1 {
                h.strong.set(0);
                let inner = std::mem::take(&mut *h.v.borrow_mut());
                Ok(Value::ok(inner))
            } else {
                Ok(Value::err(Value::Rc(h)))
            }
        }),
        "Weak::new" => n(|_, _, _| Ok(Value::Weak(None))),
        // ---------------------------------------------------------- fs / env / io / time / process
        "fs::read_to_string" => n(|vm, a, _| {
            let p = fs_arg!(vm, a, 0, Access::Read);
            vm.charge(64)?;
            Ok(io_res(std::fs::read_to_string(&p).map(Value::str)))
        }),
        "fs::read" => n(|vm, a, _| {
            let p = fs_arg!(vm, a, 0, Access::Read);
            Ok(io_res(std::fs::read(&p).map(|b| Value::vec(b.into_iter().map(|x| Value::Int(x as i64)).collect()))))
        }),
        "fs::write" => n(|vm, a, _| {
            let p = fs_arg!(vm, a, 0, Access::Write);
            let bytes: Vec<u8> = match vm.arg(a, 1)? {
                Value::Str(s) => s.s.as_bytes().to_vec(),
                Value::Vec(v) => v.v.iter().map(|x| int(x).unwrap_or(0) as u8).collect(),
                v => return Err(type_err("contents", &v)),
            };
            Ok(io_res(std::fs::write(&p, bytes).map(|_| Value::Unit)))
        }),
        "fs::create_dir" => n(|vm, a, _| {
            let p = fs_arg!(vm, a, 0, Access::Write);
            Ok(io_res(std::fs::create_dir(&p).map(|_| Value::Unit)))
        }),
        "fs::create_dir_all" => n(|vm, a, _| {
            let p = fs_arg!(vm, a, 0, Access::Write);
            Ok(io_res(std::fs::create_dir_all(&p).map(|_| Value::Unit)))
        }),
        "fs::remove_file" => n(|vm, a, _| {
            let p = fs_arg!(vm, a, 0, Access::Write);
            Ok(io_res(std::fs::remove_file(&p).map(|_| Value::Unit)))
        }),
        "fs::remove_dir" => n(|vm, a, _| {
            let p = fs_arg!(vm, a, 0, Access::Write);
            Ok(io_res(std::fs::remove_dir(&p).map(|_| Value::Unit)))
        }),
        "fs::remove_dir_all" => n(|vm, a, _| {
            let p = fs_arg!(vm, a, 0, Access::Write);
            Ok(io_res(std::fs::remove_dir_all(&p).map(|_| Value::Unit)))
        }),
        "fs::rename" => n(|vm, a, _| {
            let p = fs_arg!(vm, a, 0, Access::Write);
            let q = fs_arg!(vm, a, 1, Access::Write);
            Ok(io_res(std::fs::rename(&p, &q).map(|_| Value::Unit)))
        }),
        "fs::copy" => n(|vm, a, _| {
            let p = fs_arg!(vm, a, 0, Access::Read);
            let q = fs_arg!(vm, a, 1, Access::Write);
            Ok(io_res(std::fs::copy(&p, &q).map(|n| Value::Int(n as i64))))
        }),
        "fs::exists" => n(|vm, a, _| {
            let p = fs_arg!(vm, a, 0, Access::Read);
            Ok(io_res(p.try_exists().map(Value::Bool)))
        }),
        "env::var" => n(|vm, a, _| {
            let k = sv(&vm.arg(a, 0)?)?;
            if !vm.perms.check_env(&k.s) {
                // outside `--allow-env=NAME,..`: as if the variable were not set
                return Ok(Value::err(Value::Variant(0)));
            }
            Ok(match std::env::var(&k.s) {
                Ok(v) => Value::ok(Value::str(v)),
                Err(std::env::VarError::NotPresent) => Value::err(Value::Variant(0)),
                Err(std::env::VarError::NotUnicode(_)) => Value::err(Value::Variant(1)),
            })
        }),
        "env::vars" => n(|vm, _, _| {
            let mut vars: Vec<(String, String)> = std::env::vars().filter(|(k, _)| vm.perms.check_env(k)).collect();
            vars.sort();
            Ok(seq(vars.into_iter().map(|(k, v)| Value::tuple(vec![Value::str(k), Value::str(v)])).collect()))
        }),
        "env::args" => n(|vm, _, _| Ok(seq(vm.perms.args.iter().map(|s| Value::str(s.clone())).collect()))),
        "identity_unit" => n(|_, _, _| Ok(Value::Unit)),
        "rt.process_run" => n(|vm, a, _| {
            let named = sv(&vm.arg(a, 0)?)?.s.clone();
            let program = match vm.perms.check_run(&named) {
                Ok(p) => p,
                Err(m) => return Ok(Value::err(io_err(&std::io::Error::new(std::io::ErrorKind::PermissionDenied, m)))),
            };
            fn strs(v: &Value) -> VResult<Vec<String>> {
                vv(v)?.v.iter().map(|x| sv(x).map(|s| s.s.clone())).collect()
            }
            let args = strs(&vm.arg(a, 1)?)?;
            let mut envs = Vec::new();
            for p in vv(&vm.arg(a, 2)?)?.v.iter() {
                let f = p.fields().ok_or_else(|| type_err("pair", p))?;
                envs.push((sv(&f[0])?.s.clone(), sv(&f[1])?.s.clone()));
            }
            let removed = strs(&vm.arg(a, 3)?)?;
            let mut clear = boo(&vm.arg(a, 4)?)?;
            let mut dir = sv(&vm.arg(a, 5)?)?.s.clone();
            let stdin: Vec<u8> = vv(&vm.arg(a, 6)?)?.v.iter().map(|x| int(x).map(|b| b as u8)).collect::<VResult<_>>()?;
            let modes = vm.arg(a, 7)?;
            let m: Vec<i64> = modes.fields().unwrap_or(&[]).iter().map(int).collect::<VResult<_>>()?;
            let (min, mout, merr) = (m.first().copied().unwrap_or(3), m.get(1).copied().unwrap_or(2), m.get(2).copied().unwrap_or(2));
            child_environment(vm, &mut envs, &mut clear, &mut dir);
            vm.charge(10_000)?;
            use std::process::Stdio;
            let mut cmd = std::process::Command::new(&program);
            cmd.args(&args);
            if clear {
                cmd.env_clear();
            }
            cmd.envs(envs);
            for k in &removed {
                cmd.env_remove(k);
            }
            if !dir.is_empty() {
                cmd.current_dir(&dir);
            }
            // 1 inherit, 2 piped, 3 null; inherited output is captured and written
            // to the program's own stdout/stderr (so it stays in order and in captures)
            cmd.stdin(match min {
                1 => Stdio::inherit(),
                2 => Stdio::piped(),
                _ => Stdio::null(),
            });
            cmd.stdout(if mout == 3 { Stdio::null() } else { Stdio::piped() });
            cmd.stderr(if merr == 3 { Stdio::null() } else { Stdio::piped() });
            vm.flush();
            let out = vm.off_cpu(|_| {
                cmd.spawn().and_then(|mut child| {
                    if let Some(mut w) = child.stdin.take() {
                        use std::io::Write;
                        let _ = w.write_all(&stdin);
                    }
                    child.wait_with_output()
                })
            })?;
            let out = match out {
                Ok(o) => o,
                Err(e) => return Ok(Value::err(io_err(&e))),
            };
            let bytes = |b: Vec<u8>| Value::vec(b.into_iter().map(|x| Value::Int(x as i64)).collect());
            let (mut so, mut se) = (out.stdout, out.stderr);
            if mout == 1 {
                vm.write_out(&String::from_utf8_lossy(&so), false);
                so = Vec::new();
            }
            if merr == 1 {
                vm.write_out(&String::from_utf8_lossy(&se), true);
                se = Vec::new();
            }
            #[cfg(unix)]
            let raw = std::os::unix::process::ExitStatusExt::into_raw(out.status);
            #[cfg(not(unix))]
            let raw = out.status.code().unwrap_or(1) << 8;
            let code = out.status.code().unwrap_or(i32::MIN);
            Ok(Value::ok(Value::tuple(vec![Value::Int(raw as i64), Value::Int(code as i64), bytes(so), bytes(se)])))
        }),
        "rt.process_spawn" => n(|vm, a, _| {
            let named = native_string(&vm.arg(a, 0)?)?;
            let program = match vm.perms.check_run(&named) {
                Ok(p) => p,
                Err(message) => return Ok(denied_io(message)),
            };
            let mut envs = Vec::new();
            for pair in vv(&vm.arg(a, 2)?)?.v.iter() {
                let fields = pair.fields().ok_or_else(|| type_err("pair", pair))?;
                envs.push((native_string(&fields[0])?, native_string(&fields[1])?));
            }
            let modes = vm.arg(a, 6)?;
            let m = modes.fields().ok_or_else(|| type_err("tuple", &modes))?;
            let paths = vm.arg(a, 9)?;
            let paths = paths.fields().ok_or_else(|| type_err("tuple", &paths))?;
            let mut files = [None, None, None];
            // stdin reads its file, stdout and stderr write theirs
            let accesses = [Access::Read, Access::Write, Access::Write];
            for ((file, value), access) in files.iter_mut().zip(paths).zip(accesses) {
                let path = native_string(value)?;
                if !path.is_empty() {
                    match checked_path(vm, &path, access) {
                        Ok(checked) => *file = Some(checked),
                        Err(message) => return Ok(denied_io(message)),
                    }
                }
            }
            let mut clear = boo(&vm.arg(a, 4)?)?;
            let mut dir = native_string(&vm.arg(a, 5)?)?;
            child_environment(vm, &mut envs, &mut clear, &mut dir);
            let launch = crate::process_ops::Launch {
                program,
                args: native_strings(&vm.arg(a, 1)?)?,
                envs,
                removed: native_strings(&vm.arg(a, 3)?)?,
                clear,
                dir,
                modes: (int(&m[0])? as u8, int(&m[1])? as u8, int(&m[2])? as u8),
                group: boo(&vm.arg(a, 7)?)?,
                input: int(&vm.arg(a, 8)?)? as u64,
                files,
                merge_stderr: boo(&vm.arg(a, 10)?)?,
            };
            vm.charge(10_000)?;
            vm.flush();
            Ok(io_res(vm.processes.spawn(launch).map(|id| Value::Int(id as i64))))
        }),
        "rt.process_pending_signal" => n(|vm, _, _| {
            let signal = vm
                .host
                .signal_flag
                .as_deref()
                .or(vm.host.signal_atomic)
                .map(|flag| flag.load(std::sync::atomic::Ordering::SeqCst))
                .unwrap_or(0);
            Ok(Value::Int(signal as i64))
        }),
        "rt.process_id" => n(|vm, a, _| child_op(vm, a, |child| child.id().map(|id| Value::Int(id as i64)))),
        "rt.process_read" => n(|vm, a, _| {
            let stderr = boo(&vm.arg(a, 1)?)?;
            let size = usz(&vm.arg(a, 2)?)?;
            child_op(vm, a, |child| child.read(stderr, size).map(native_byte_values))
        }),
        "rt.process_write" => n(|vm, a, _| {
            let bytes = native_bytes(&vm.arg(a, 1)?)?;
            child_op(vm, a, |child| child.write(&bytes).map(|size| Value::Int(size as i64)))
        }),
        "rt.process_peek_exit" => n(|vm, a, _| child_op(vm, a, |child| child.peek_exit().map(Value::Bool))),
        "rt.process_close_input" => n(|vm, a, _| child_op(vm, a, |child| child.close_input().map(|()| Value::Unit))),
        "rt.process_close" => n(|vm, a, _| {
            let id = int(&vm.arg(a, 0)?)? as u64;
            Ok(io_res(vm.processes.close(id).map(|()| Value::Unit)))
        }),
        "rt.process_wait" => n(|vm, a, _| {
            let mode = int(&vm.arg(a, 1)?)?;
            let time = std::time::Duration::from_millis(int(&vm.arg(a, 2)?)? as u64);
            child_op(vm, a, |child| {
                let status = match mode {
                    0 => child.try_wait(),
                    1 => child.wait_timeout(None),
                    _ => child.wait_timeout(Some(time)),
                };
                status.map(|value| {
                    value
                        .map(|(raw, code)| Value::some(Value::tuple(vec![Value::Int(raw as i64), Value::Int(code as i64)])))
                        .unwrap_or_else(Value::none)
                })
            })
        }),
        "rt.process_capture" => n(|vm, a, _| {
            child_op(vm, a, |child| {
                child.collect().map(|(raw, code, stdout, stderr)| {
                    Value::tuple(vec![
                        Value::Int(raw as i64),
                        Value::Int(code as i64),
                        native_byte_values(stdout),
                        native_byte_values(stderr),
                    ])
                })
            })
        }),
        "rt.process_signal" => n(|vm, a, _| {
            let signal = int(&vm.arg(a, 1)?)? as u8;
            let group = boo(&vm.arg(a, 2)?)?;
            child_op(vm, a, |child| child.signal(signal, group).map(|()| Value::Unit))
        }),
        "rt.lock_open" => n(|vm, a, _| {
            let path = fs_arg!(vm, a, 0, Access::Write);
            Ok(io_res(vm.locks.open(&path).map(|handle| Value::Int(handle as i64))))
        }),
        "rt.lock_try" => n(|vm, a, _| {
            let token = int(&vm.arg(a, 0)?)? as u64;
            let exclusive = boo(&vm.arg(a, 1)?)?;
            let result = vm.locks.get(token).and_then(|file| crate::fs_ops::try_lock(file, exclusive));
            Ok(io_res(result.map(Value::Bool)))
        }),
        "rt.lock_unlock" => n(|vm, a, _| {
            let token = int(&vm.arg(a, 0)?)? as u64;
            Ok(io_res(vm.locks.get(token).and_then(crate::fs_ops::unlock).map(|()| Value::Unit)))
        }),
        "rt.lock_close" => n(|vm, a, _| {
            let token = int(&vm.arg(a, 0)?)? as u64;
            Ok(io_res(vm.locks.close(token).map(|()| Value::Unit)))
        }),
        "rt.write_atomic" => n(|vm, a, _| {
            let path = fs_arg!(vm, a, 0, Access::Write);
            let bytes = native_bytes(&vm.arg(a, 1)?)?;
            Ok(io_res(crate::fs_ops::write_atomic(&path, &bytes).map(|()| Value::Unit)))
        }),
        "rt.tcp_connect" => n(|vm, a, _| {
            let host = sv(&vm.arg(a, 0)?)?.s.clone();
            let port = int(&vm.arg(a, 1)?)? as u16;
            let ms = int(&vm.arg(a, 2)?)? as u64;
            if let Err(m) = vm.perms.check_host(&host, port) {
                return Ok(Value::err(io_err(&std::io::Error::new(std::io::ErrorKind::PermissionDenied, m))));
            }
            vm.charge(10_000)?;
            Ok(match vm.off_cpu(|_| tcp_connect(&host, port, ms))? {
                Ok(s) => Value::ok(Value::Int(add_socket(vm, Sock::Tcp(s)) as i64)),
                Err(e) => Value::err(io_err(&e)),
            })
        }),
        // TCP + TLS client handshake through the host's connector (`Host::tls`)
        "rt.tls_connect" => n(|vm, a, _| {
            let host = sv(&vm.arg(a, 0)?)?.s.clone();
            let port = int(&vm.arg(a, 1)?)? as u16;
            let ms = int(&vm.arg(a, 2)?)? as u64;
            if let Err(m) = vm.perms.check_host(&host, port) {
                return Ok(Value::err(io_err(&std::io::Error::new(std::io::ErrorKind::PermissionDenied, m))));
            }
            let tls = match vm.host.tls.clone() {
                Some(t) => t,
                None => {
                    let e = std::io::Error::new(std::io::ErrorKind::Unsupported, "hrust: no TLS in this build (enable the `tls` feature)");
                    return Ok(Value::err(io_err(&e)));
                }
            };
            vm.charge(100_000)?;
            let server = host.trim_start_matches('[').trim_end_matches(']');
            Ok(match vm.off_cpu(|_| tcp_connect(&host, port, ms).and_then(|s| tls.connect(server, s)))? {
                Ok(t) => Value::ok(Value::Int(add_socket(vm, Sock::Tls(t)) as i64)),
                Err(e) => Value::err(io_err(&e)),
            })
        }),
        "rt.tcp_write" => n(|vm, a, _| {
            let id = int(&vm.arg(a, 0)?)? as u64;
            let data: Vec<u8> = vv(&vm.arg(a, 1)?)?.v.iter().map(|x| int(x).map(|b| b as u8)).collect::<VResult<_>>()?;
            vm.charge(data.len() as u64 / 16 + 100)?;
            use std::io::Write;
            let r = vm.off_cpu(|vm| match vm.sockets.get_mut(&id) {
                Some(s) => s.write_all(&data).map(|_| data.len()),
                None => Err(std::io::Error::new(std::io::ErrorKind::NotConnected, "socket is closed")),
            })?;
            Ok(io_res(r.map(|n| Value::Int(n as i64))))
        }),
        "rt.tcp_read" => n(|vm, a, _| {
            let id = int(&vm.arg(a, 0)?)? as u64;
            let max = (int(&vm.arg(a, 1)?)? as usize).min(1 << 20);
            vm.charge(max as u64 / 16 + 100)?;
            use std::io::Read;
            let r = vm.off_cpu(|vm| match vm.sockets.get_mut(&id) {
                Some(s) => {
                    let mut buf = vec![0u8; max];
                    s.read(&mut buf).map(|n| {
                        buf.truncate(n);
                        buf
                    })
                }
                None => Err(std::io::Error::new(std::io::ErrorKind::NotConnected, "socket is closed")),
            })?;
            match r {
                Ok(b) => {
                    charge_mem((b.len() * SLOT) as u64)?;
                    Ok(Value::ok(Value::vec(b.into_iter().map(|x| Value::Int(x as i64)).collect())))
                }
                Err(e) => Ok(Value::err(io_err(&e))),
            }
        }),
        "rt.tcp_shutdown" => n(|vm, a, _| {
            let id = int(&vm.arg(a, 0)?)? as u64;
            let how = match int(&vm.arg(a, 1)?)? {
                0 => std::net::Shutdown::Read,
                1 => std::net::Shutdown::Write,
                _ => std::net::Shutdown::Both,
            };
            let r = match vm.sockets.get_mut(&id) {
                Some(s) => s.shutdown(how),
                None => Err(std::io::Error::new(std::io::ErrorKind::NotConnected, "socket is closed")),
            };
            Ok(io_res(r.map(|_| Value::Unit)))
        }),
        "rt.tcp_timeout" => n(|vm, a, _| {
            let id = int(&vm.arg(a, 0)?)? as u64;
            let ms = int(&vm.arg(a, 1)?)? as u64;
            let t = if ms == 0 { None } else { Some(std::time::Duration::from_millis(ms)) };
            let r = match vm.sockets.get(&id) {
                Some(s) => s.tcp().set_read_timeout(t).and_then(|_| s.tcp().set_write_timeout(t)),
                None => Err(std::io::Error::new(std::io::ErrorKind::NotConnected, "socket is closed")),
            };
            Ok(io_res(r.map(|_| Value::Unit)))
        }),
        "rt.io_error" => n(|vm, a, _| {
            let kind = sv(&vm.arg(a, 0)?)?.s.clone();
            let msg = sv(&vm.arg(a, 1)?)?.s.clone();
            Ok(io_err(&std::io::Error::new(io_kind(&kind), msg)))
        }),
        "rt.tcp_close" => n(|vm, a, _| {
            let id = int(&vm.arg(a, 0)?)? as u64;
            vm.sockets.remove(&id);
            Ok(Value::Unit)
        }),
        "rt.tcp_peer" => n(|vm, a, _| {
            let id = int(&vm.arg(a, 0)?)? as u64;
            let r = match vm.sockets.get(&id) {
                Some(s) => s.tcp().peer_addr().map(|p| p.to_string()),
                None => Err(std::io::Error::new(std::io::ErrorKind::NotConnected, "socket is closed")),
            };
            Ok(io_res(r.map(Value::str)))
        }),
        "process::exit" => n(|vm, a, _| {
            let c = int(&vm.arg(a, 0)?)? as i32;
            Err(Trap { kind: TrapKind::Exit(c), pos: None })
        }),
        "Instant::now" => {
            n(|vm, _, _| Ok(Value::Int(if vm.perms.time { vm.started.elapsed().as_nanos() as i64 } else { vm.clock as i64 })))
        }
        "instant.elapsed" => n(|vm, a, _| {
            let t = int(&vm.arg(a, 0)?)?;
            let now = if vm.perms.time { vm.started.elapsed().as_nanos() as i64 } else { vm.clock as i64 };
            Ok(Value::Int(now.saturating_sub(t).max(0)))
        }),
        "instant.duration_since" => n(|vm, a, _| {
            let t = int(&vm.arg(a, 0)?)? as u64;
            let e = int(&vm.arg(a, 1)?)? as u64;
            Ok(Value::Int(t.saturating_sub(e) as i64))
        }),
        "SystemTime::now" => n(|vm, _, _| {
            if !vm.perms.time {
                // virtual clock: --epoch plus the time slept so far
                return Ok(Value::Int((vm.perms.epoch as i64).saturating_mul(1_000_000_000).saturating_add(vm.clock as i64)));
            }
            let d = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
            Ok(Value::Int(d.as_nanos() as i64))
        }),
        // times and durations are u64 nanoseconds (compare unsigned)
        "systemtime.duration_since" => n(|vm, a, _| {
            let t = int(&vm.arg(a, 0)?)? as u64;
            let e = int(&vm.arg(a, 1)?)? as u64;
            Ok(if t >= e { Value::ok(Value::Int((t - e) as i64)) } else { Value::err(Value::Int((e - t) as i64)) })
        }),
        "systemtime.elapsed" => n(|vm, a, _| {
            let t = int(&vm.arg(a, 0)?)? as u64;
            let now = if vm.perms.time {
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos() as u64
            } else {
                vm.perms.epoch.saturating_mul(1_000_000_000).saturating_add(vm.clock)
            };
            Ok(if now >= t { Value::ok(Value::Int((now - t) as i64)) } else { Value::err(Value::Int((t - now) as i64)) })
        }),
        "stdin.read_line" => n(|vm, a, _| {
            let r = vm.raw(a, 1);
            vm.flush();
            let mut line = String::new();
            let res = vm.off_cpu(|_| std::io::stdin().read_line(&mut line))?;
            match res {
                Ok(nr) => {
                    str_mut(vm, &r, |s| {
                        s.push_str(&line);
                        Ok(())
                    })?;
                    Ok(Value::ok(Value::Int(nr as i64)))
                }
                Err(e) => Ok(Value::err(io_err(&e))),
            }
        }),
        "stdin.read_to_string" => n(|vm, a, _| {
            use std::io::Read;
            let r = vm.raw(a, 1);
            let mut all = String::new();
            let res = vm.off_cpu(|_| std::io::stdin().read_to_string(&mut all))?;
            match res {
                Ok(nr) => {
                    str_mut(vm, &r, |s| {
                        s.push_str(&all);
                        Ok(())
                    })?;
                    Ok(Value::ok(Value::Int(nr as i64)))
                }
                Err(e) => Ok(Value::err(io_err(&e))),
            }
        }),
        "stdin.lines" => n(|vm, _, _| {
            use std::io::BufRead;
            vm.flush();
            let lines: Vec<_> = vm.off_cpu(|_| std::io::stdin().lock().lines().collect())?;
            let items = lines.into_iter().map(|l| match l {
                Ok(s) => Value::ok(Value::str(s)),
                Err(e) => Value::err(io_err(&e)),
            });
            Ok(seq(items.collect()))
        }),
        "stdin.lock" | "stdout.lock" => n(|_, _, _| Ok(Value::Unit)),
        "stdout.flush" => n(|vm, _, _| {
            vm.flush();
            Ok(Value::ok(Value::Unit))
        }),
        "Arc::new" => lookup("Rc::new"),
        "Arc::clone" => lookup("Rc::clone"),
        "Arc::strong_count" => lookup("Rc::strong_count"),
        "Arc::ptr_eq" => lookup("Rc::ptr_eq"),
        "Arc::try_unwrap" => lookup("Rc::try_unwrap"),
        // ---------------------------------------------------------- threads (fibers), sync, channels
        "thread::spawn" => n(|vm, a, _| {
            let f = vm.raw(a, 0);
            Ok(Value::Int(vm.spawn_fiber(&f, None)? as i64))
        }),
        "scope.spawn" => n(|vm, a, _| {
            let scope = int(&vm.arg(a, 0)?)? as u32;
            let f = vm.raw(a, 1);
            Ok(Value::Int(vm.spawn_fiber(&f, Some(scope))? as i64))
        }),
        "thread::scope" => n(|vm, a, _| {
            vm.events += 1;
            let id = vm.events as u32;
            let f = vm.arg(a, 0)?;
            let r = vm.call_value(&f, &[Value::Int(id as i64)])?;
            vm.wait_in_place(&move |vm| vm.fibers.iter().all(|fb| fb.scope != Some(id) || fb.state != FiberState::Ready))?;
            if vm.fibers.iter().any(|fb| fb.scope == Some(id) && fb.state == FiberState::Panicked) {
                return Err(Trap::panic("a scoped thread panicked"));
            }
            Ok(r)
        }),
        "joinhandle.join" => n(|vm, a, _| {
            let id = fiber_id(vm, a, 0)?;
            if id as usize >= vm.fibers.len() {
                return Err(Trap::internal("bad thread handle"));
            }
            vm.block_on(&move |vm| vm.fibers[id as usize].state != FiberState::Ready)?;
            match std::mem::replace(&mut vm.fibers[id as usize].state, FiberState::Joined) {
                FiberState::Done(v) => Ok(Value::ok(v)),
                FiberState::Panicked => {
                    vm.fibers[id as usize].state = FiberState::Panicked;
                    Ok(Value::err(Value::Unit))
                }
                _ => Err(Trap::internal("thread joined twice")),
            }
        }),
        "joinhandle.is_finished" => n(|vm, a, _| {
            let id = fiber_id(vm, a, 0)?;
            Ok(Value::Bool(vm.fibers.get(id as usize).map(|f| f.state != FiberState::Ready).unwrap_or(true)))
        }),
        "thread::sleep" => n(|vm, a, _| {
            let d = int(&vm.arg(a, 0)?)? as u64;
            if vm.async_calls.as_ref().is_some_and(|calls| calls.uses_timer()) {
                return crate::async_host::sleep(vm, std::time::Duration::from_nanos(d)).map(|()| Value::Unit);
            }
            let cur = vm.current as usize;
            if !vm.fibers[cur].sleeping {
                vm.fibers[cur].sleeping = true;
                vm.fibers[cur].wake_at = vm.clock.saturating_add(d);
            }
            let wake = vm.fibers[cur].wake_at;
            vm.block_on(&move |vm| vm.clock >= wake)?;
            vm.fibers[cur].sleeping = false;
            Ok(Value::Unit)
        }),
        "thread::yield_now" => n(|vm, _, _| {
            let cur = vm.current as usize;
            if !vm.fibers[cur].sleeping {
                vm.fibers[cur].sleeping = true;
                vm.fibers[cur].wake_at = vm.clock;
                if vm.native_depth == 0 {
                    return Err(Trap { kind: TrapKind::Block, pos: None });
                }
                vm.run_others()?;
            }
            vm.fibers[cur].sleeping = false;
            Ok(Value::Unit)
        }),
        "mpsc::channel" => n(|_, _, _| {
            let c = HCell::new(Value::tuple(vec![Value::vec(vec![]), Value::Int(1)]));
            let tx = Value::Enum(SENDER_TAG, Rc::new(HVec::new(vec![Value::Cell(c.clone())])));
            let rx = Value::Enum(RECEIVER_TAG, Rc::new(HVec::new(vec![Value::Cell(c)])));
            Ok(Value::tuple(vec![tx, rx]))
        }),
        "sender.send" => n(|vm, a, _| {
            let c = chan_of(vm, a, 0)?;
            let v = vm.unref(&vm.raw(a, 1))?;
            if let Value::Tuple(t) = &mut *c.v.borrow_mut() {
                if let Value::Vec(q) = &mut Rc::make_mut(t).v[0] {
                    let qh = Rc::make_mut(q);
                    qh.v.push(v);
                    qh.recharge();
                }
            }
            vm.events += 1;
            Ok(Value::ok(Value::Unit))
        }),
        "sender.clone" => n(|vm, a, _| {
            let v = vm.arg(a, 0)?;
            Ok(deep_clone(&v))
        }),
        "receiver.recv" => n(|vm, a, _| {
            let c = chan_of(vm, a, 0)?;
            Ok(match chan_recv(vm, &c)? {
                Some(v) => Value::ok(v),
                None => Value::err(Value::Unit),
            })
        }),
        "receiver.try_recv" => n(|vm, a, _| {
            let c = chan_of(vm, a, 0)?;
            let (_, senders) = chan_state(&c);
            Ok(match chan_pop(&c) {
                Some(v) => {
                    vm.events += 1;
                    Value::ok(v)
                }
                None => Value::err(Value::Variant(if senders <= 0 { 1 } else { 0 })),
            })
        }),
        "receiver.iter" | "receiver.into_iter" => n(|vm, a, _| {
            let c = chan_of(vm, a, 0)?;
            Ok(iter_value(IterObj::Recv(c)))
        }),
        "receiver.try_iter" => n(|vm, a, _| {
            let c = chan_of(vm, a, 0)?;
            let mut items = vec![];
            while let Some(v) = chan_pop(&c) {
                items.push(v);
            }
            Ok(seq(items))
        }),
        "Mutex::new" | "RwLock::new" | "AtomicUsize::new" | "AtomicIsize::new" | "AtomicU64::new" | "AtomicI64::new" | "AtomicU32::new"
        | "AtomicI32::new" | "AtomicBool::new" => lookup("RefCell::new"),
        "mutex.lock" | "mutex.try_lock" | "mutex.get_mut" | "rwlock.write" => {
            n(|vm, a, _| Ok(Value::ok(Value::Ref(Rc::new(Place::of_cell(cell_handle(vm, a, 0)?))))))
        }
        "rwlock.read" | "mutex.into_inner" | "rwlock.into_inner" => n(|vm, a, _| {
            let c = cell_handle(vm, a, 0)?;
            let v = c.v.borrow().clone();
            Ok(Value::ok(v))
        }),
        "mutex.is_poisoned" => n(|_, _, _| Ok(Value::Bool(false))),
        "atomic.load" | "atomic.into_inner" => lookup("refcell.borrow"),
        "atomic.store" => n(|vm, a, _| {
            let c = cell_handle(vm, a, 0)?;
            *c.v.borrow_mut() = vm.arg(a, 1)?;
            vm.events += 1;
            Ok(Value::Unit)
        }),
        "atomic.swap" => n(|vm, a, _| {
            let c = cell_handle(vm, a, 0)?;
            let nv = vm.arg(a, 1)?;
            vm.events += 1;
            let old = std::mem::replace(&mut *c.v.borrow_mut(), nv);
            Ok(old)
        }),
        "atomic.fetch_add" | "atomic.fetch_sub" | "atomic.fetch_max" | "atomic.fetch_min" => {
            fn f(vm: &mut Vm, a: Args, x: u32, op: u8) -> VResult<Value> {
                let c = cell_handle(vm, a, 0)?;
                let d = int(&vm.arg(a, 1)?)?;
                let t = match vm.ty(x) {
                    Ty::App(Con::Atomic, args) => match args[0] {
                        Ty::Int(t) => t,
                        _ => IntTy::I64,
                    },
                    _ => IntTy::I64,
                };
                let old = int(&c.v.borrow())?;
                let new = match op {
                    0 => crate::vm::int_wrap(IntOp::Add, t, old, d),
                    1 => crate::vm::int_wrap(IntOp::Sub, t, old, d),
                    2 => {
                        if widen(t, d) > widen(t, old) {
                            d
                        } else {
                            old
                        }
                    }
                    _ => {
                        if widen(t, d) < widen(t, old) {
                            d
                        } else {
                            old
                        }
                    }
                };
                *c.v.borrow_mut() = Value::Int(new);
                vm.events += 1;
                Ok(Value::Int(old))
            }
            match key {
                "atomic.fetch_add" => n(|vm, a, x| f(vm, a, x, 0)),
                "atomic.fetch_sub" => n(|vm, a, x| f(vm, a, x, 1)),
                "atomic.fetch_max" => n(|vm, a, x| f(vm, a, x, 2)),
                _ => n(|vm, a, x| f(vm, a, x, 3)),
            }
        }
        "atomic.compare_exchange" => n(|vm, a, _| {
            let c = cell_handle(vm, a, 0)?;
            let cur = vm.arg(a, 1)?;
            let new = vm.arg(a, 2)?;
            let old = c.v.borrow().clone();
            if old == cur {
                *c.v.borrow_mut() = new;
                vm.events += 1;
                Ok(Value::ok(old))
            } else {
                Ok(Value::err(old))
            }
        }),
        "Duration::from_secs" => n(|vm, a, _| Ok(Value::Int((int(&vm.arg(a, 0)?)? as u64).saturating_mul(1_000_000_000) as i64))),
        "Duration::from_millis" => n(|vm, a, _| Ok(Value::Int((int(&vm.arg(a, 0)?)? as u64).saturating_mul(1_000_000) as i64))),
        "Duration::from_micros" => n(|vm, a, _| Ok(Value::Int((int(&vm.arg(a, 0)?)? as u64).saturating_mul(1_000) as i64))),
        "Duration::from_nanos" => n(|vm, a, _| Ok(Value::Int(int(&vm.arg(a, 0)?)?))),
        "Duration::from_secs_f64" => n(|vm, a, _| Ok(Value::Int((flt(&vm.arg(a, 0)?)? * 1e9) as u64 as i64))),
        "Duration::new" => n(|vm, a, _| {
            let s = int(&vm.arg(a, 0)?)? as u64;
            let ns = int(&vm.arg(a, 1)?)? as u64;
            Ok(Value::Int(s.saturating_mul(1_000_000_000).saturating_add(ns) as i64))
        }),
        "duration.as_secs" => n(|vm, a, _| Ok(Value::Int(((int(&vm.arg(a, 0)?)? as u64) / 1_000_000_000) as i64))),
        "duration.as_millis" => n(|vm, a, _| Ok(Value::Int(((int(&vm.arg(a, 0)?)? as u64) / 1_000_000) as i64))),
        "duration.as_micros" => n(|vm, a, _| Ok(Value::Int(((int(&vm.arg(a, 0)?)? as u64) / 1_000) as i64))),
        "duration.as_nanos" => n(|vm, a, _| Ok(Value::Int(int(&vm.arg(a, 0)?)?))),
        "duration.as_secs_f64" => n(|vm, a, _| Ok(Value::Float((int(&vm.arg(a, 0)?)? as u64) as f64 / 1e9))),
        "duration.as_secs_f32" => n(|vm, a, _| Ok(Value::Float(((int(&vm.arg(a, 0)?)? as u64) as f64 / 1e9) as f32 as f64))),
        "duration.subsec_millis" => n(|vm, a, _| Ok(Value::Int((((int(&vm.arg(a, 0)?)? as u64) % 1_000_000_000) / 1_000_000) as i64))),
        "duration.subsec_micros" => n(|vm, a, _| Ok(Value::Int((((int(&vm.arg(a, 0)?)? as u64) % 1_000_000_000) / 1_000) as i64))),
        "duration.subsec_nanos" => n(|vm, a, _| Ok(Value::Int(((int(&vm.arg(a, 0)?)? as u64) % 1_000_000_000) as i64))),
        "duration.is_zero" => n(|vm, a, _| Ok(Value::Bool(int(&vm.arg(a, 0)?)? == 0))),
        "duration.checked_sub" => n(|vm, a, _| {
            let x = int(&vm.arg(a, 0)?)? as u64;
            let y = int(&vm.arg(a, 1)?)? as u64;
            Ok(Value::opt(x.checked_sub(y).map(|v| Value::Int(v as i64))))
        }),
        "duration.saturating_sub" => n(|vm, a, _| {
            let x = int(&vm.arg(a, 0)?)? as u64;
            let y = int(&vm.arg(a, 1)?)? as u64;
            Ok(Value::Int(x.saturating_sub(y) as i64))
        }),
        "weak.upgrade" => n(|vm, a, _| match vm.unref(&vm.raw(a, 0))? {
            Value::Weak(Some(h)) if h.strong.get() > 0 => {
                h.strong.set(h.strong.get() + 1);
                Ok(Value::some(Value::Rc(h)))
            }
            Value::Weak(_) => Ok(Value::none()),
            v => Err(type_err("Weak", &v)),
        }),
        "weak.clone" => n(|vm, a, _| match vm.unref(&vm.raw(a, 0))? {
            Value::Weak(Some(h)) => {
                h.weak.set(h.weak.get() + 1);
                Ok(Value::Weak(Some(h)))
            }
            v => Ok(v),
        }),
        "weak.strong_count" => n(|vm, a, _| match vm.unref(&vm.raw(a, 0))? {
            Value::Weak(Some(h)) => Ok(Value::Int(h.strong.get() as i64)),
            _ => Ok(Value::Int(0)),
        }),
        "RefCell::new" | "Cell::new" => n(|vm, a, _| Ok(Value::Cell(HCell::new(vm.unref(&vm.raw(a, 0))?)))),
        "refcell.borrow" | "cell.get" => n(|vm, a, _| {
            let c = cell_handle(vm, a, 0)?;
            let v = c.v.try_borrow().map_err(|_| Trap::panic("already mutably borrowed: BorrowError"))?.clone();
            Ok(v)
        }),
        "refcell.borrow_mut" => n(|vm, a, _| Ok(Value::Ref(Rc::new(Place::of_cell(cell_handle(vm, a, 0)?))))),
        "refcell.replace" | "cell.replace" => n(|vm, a, _| {
            let c = cell_handle(vm, a, 0)?;
            let x = vm.unref(&vm.raw(a, 1))?;
            let old = std::mem::replace(&mut *c.v.try_borrow_mut().map_err(|_| Trap::panic("already borrowed: BorrowMutError"))?, x);
            Ok(old)
        }),
        "cell.set" => n(|vm, a, _| {
            let c = cell_handle(vm, a, 0)?;
            let x = vm.unref(&vm.raw(a, 1))?;
            let old = std::mem::replace(&mut *c.v.try_borrow_mut().map_err(|_| Trap::panic("already borrowed: BorrowMutError"))?, x);
            vm.release(old);
            Ok(Value::Unit)
        }),
        "refcell.into_inner" | "cell.into_inner" => n(|vm, a, _| {
            let c = cell_handle(vm, a, 0)?;
            let v = c.v.borrow().clone();
            Ok(v)
        }),
        "refcell.swap" => n(|vm, a, _| {
            let x = cell_handle(vm, a, 0)?;
            let y = cell_handle(vm, a, 1)?;
            if !Rc::ptr_eq(&x, &y) {
                std::mem::swap(&mut *x.v.borrow_mut(), &mut *y.v.borrow_mut());
            }
            Ok(Value::Unit)
        }),
        "default" => n(|vm, _, x| {
            let t = vm.ty(x);
            vm.default_value(t)
        }),
        "enum.disc" => n(|vm, a, x| {
            let v = vm.arg(a, 0)?;
            let tag = v.tag().ok_or_else(|| type_err("enum", &v))?;
            Ok(Value::Int(vm.prog.adts[x as usize].variants[tag as usize].disc))
        }),
        "mem.swap" => n(|vm, a, _| {
            let ra = vm.raw(a, 0);
            let rb = vm.raw(a, 1);
            let va = vm.deref(&ra)?;
            let vb = vm.deref(&rb)?;
            vm.with_mut(&ra, |s| {
                *s = vb;
                Ok(())
            })?;
            vm.with_mut(&rb, |s| {
                *s = va;
                Ok(())
            })?;
            Ok(Value::Unit)
        }),
        "mem.replace" => n(|vm, a, _| {
            let ra = vm.raw(a, 0);
            let nv = vm.arg(a, 1)?;
            vm.with_mut(&ra, |s| Ok(std::mem::replace(s, nv)))
        }),
        "mem.take" => n(|vm, a, x| {
            let ra = vm.raw(a, 0);
            let t = vm.ty(x);
            let d = vm.default_value(t)?;
            vm.with_mut(&ra, |s| Ok(std::mem::replace(s, d)))
        }),
        "panic.assert_eq" | "panic.assert_ne" => {
            if key == "panic.assert_eq" {
                n(|vm, a, x| assert_fail(vm, a, x, "=="))
            } else {
                n(|vm, a, x| assert_fail(vm, a, x, "!="))
            }
        }
        "fmt.write_str" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            let s = sv(&vm.arg(a, 1)?)?;
            str_mut(vm, &r, |t| {
                t.push_str(&s.s);
                Ok(())
            })?;
            Ok(Value::ok(Value::Unit))
        }),
        "fmt.alternate" => n(|_, _, _| Ok(Value::Bool(false))),
        "collect" => n(|vm, a, x| {
            let v = vm.raw(a, 0);
            let v = if let Value::Ref(_) = v { vm.deref(&v)? } else { v };
            let t = vm.ty(x);
            vm.collect_into(v, t)
        }),
        "String::from" => n(|vm, a, _| vm.arg(a, 0)),
        "String::from_char" => n(|vm, a, _| Ok(Value::str(chr(&vm.arg(a, 0)?)?.to_string()))),
        "String::from_utf8" => n(|vm, a, _| {
            let v = vv(&vm.arg(a, 0)?)?;
            let bytes: Vec<u8> = v.v.iter().map(|b| int(b).unwrap_or(0) as u8).collect();
            Ok(match String::from_utf8(bytes) {
                Ok(s) => Value::ok(Value::str(s)),
                Err(e) => Value::err(Value::tuple(vec![Value::str(e.to_string()), Value::str(format!("{:?}", e))])),
            })
        }),
        "String::from_utf8_lossy" => n(|vm, a, _| {
            let v = vv(&vm.arg(a, 0)?)?;
            let bytes: Vec<u8> = v.v.iter().map(|b| int(b).unwrap_or(0) as u8).collect();
            Ok(Value::str(String::from_utf8_lossy(&bytes).into_owned()))
        }),
        "Vec::from_str" => n(|vm, a, _| {
            let s = sv(&vm.arg(a, 0)?)?;
            Ok(Value::vec(s.s.bytes().map(|b| Value::Int(b as i64)).collect()))
        }),
        "cast.u8_char" => n(|vm, a, _| Ok(Value::Char(int(&vm.arg(a, 0)?)? as u8 as char))),
        "cast.char_int" => n(|vm, a, _| Ok(Value::Int(chr(&vm.arg(a, 0)?)? as i64))),
        "cast.bool_int" => n(|vm, a, _| Ok(Value::Int(boo(&vm.arg(a, 0)?)? as i64))),
        "int.from_str_radix" => n(|vm, a, x| {
            let s = sv(&vm.arg(a, 0)?)?;
            let r = int(&vm.arg(a, 1)?)? as u32;
            if !(2..=36).contains(&r) {
                return Err(Trap::panic(format!("from_str_radix_int: must lie in the range `[2, 36]` - found {}", r)));
            }
            Ok(match int_radix(&s.s, r, ity(x)) {
                Ok(v) => Value::ok(Value::Int(v)),
                Err(k) => Value::err(Value::Variant(k)),
            })
        }),
        "Vec::new" | "VecDeque::new" => n(|_, _, _| Ok(Value::vec(vec![]))),
        "Vec::with_capacity" | "VecDeque::with_capacity" => n(|vm, a, _| {
            let c = usz(&vm.arg(a, 0)?)?;
            charge_mem((c as u64).saturating_mul(SLOT as u64))?;
            Ok(Value::vec(Vec::with_capacity(c)))
        }),
        "String::new" => n(|_, _, _| Ok(Value::str(String::new()))),
        "String::with_capacity" => n(|vm, a, _| {
            let c = usz(&vm.arg(a, 0)?)?;
            charge_mem(c as u64)?;
            Ok(Value::str(String::with_capacity(c)))
        }),
        "HashMap::new" | "HashMap::with_capacity" => n(|_, _, _| Ok(Value::Map(Rc::new(HMap::new(false))))),
        "HashSet::new" | "HashSet::with_capacity" => n(|_, _, _| Ok(Value::Map(Rc::new(HMap::new(true))))),
        "BTreeMap::new" => n(|_, _, _| Ok(Value::BMap(Rc::new(HBMap::new(false))))),
        "BTreeSet::new" => n(|_, _, _| Ok(Value::BMap(Rc::new(HBMap::new(true))))),
        "char::from_u32" => n(|vm, a, _| Ok(Value::opt(char::from_u32(int(&vm.arg(a, 0)?)? as u32).map(Value::Char)))),
        "char::from_digit" => n(|vm, a, _| {
            let d = int(&vm.arg(a, 0)?)? as u32;
            let r = int(&vm.arg(a, 1)?)? as u32;
            if r > 36 {
                return Err(Trap::panic("from_digit: radix is too high (maximum 36)"));
            }
            Ok(Value::opt(char::from_digit(d, r).map(Value::Char)))
        }),
        "iter.repeat" => n(|vm, a, _| Ok(iter_value(IterObj::Repeat(vm.arg(a, 0)?)))),
        "iter.once" => n(|vm, a, _| Ok(iter_value(IterObj::Once(Some(vm.arg(a, 0)?))))),
        "iter.successors" => n(|vm, a, _| {
            let first = some_inner(&vm.arg(a, 0)?);
            Ok(iter_value(IterObj::Successors { next: first, f: vm.arg(a, 1)? }))
        }),
        "iter.from_fn" => n(|vm, a, _| Ok(iter_value(IterObj::FromFn(vm.arg(a, 0)?)))),

        // ---------------------------------------------------------- any
        "any.clone" | "any.to_owned" => n(|vm, a, _| {
            let v = vm.arg(a, 0)?;
            Ok(deep_clone(&v))
        }),
        "any.to_string" => n(|vm, a, x| {
            let v = vm.arg(a, 0)?;
            let t = vm.ty(x);
            let s = vm.display_string(&v, t)?;
            Ok(Value::str(s))
        }),
        "any.eq" => n(|vm, a, _| Ok(Value::Bool(vm.arg(a, 0)? == vm.arg(a, 1)?))),
        "any.ne" => n(|vm, a, _| Ok(Value::Bool(vm.arg(a, 0)? != vm.arg(a, 1)?))),
        "any.lt" => n(|vm, a, x| Ok(Value::Bool(pcmp_typed(vm, x, a)? == Some(Ordering::Less)))),
        "any.le" => n(|vm, a, x| Ok(Value::Bool(matches!(pcmp_typed(vm, x, a)?, Some(Ordering::Less | Ordering::Equal))))),
        "any.gt" => n(|vm, a, x| Ok(Value::Bool(pcmp_typed(vm, x, a)? == Some(Ordering::Greater)))),
        "any.ge" => n(|vm, a, x| Ok(Value::Bool(matches!(pcmp_typed(vm, x, a)?, Some(Ordering::Greater | Ordering::Equal))))),
        "any.cmp" => n(|vm, a, x| {
            let (p, q) = (vm.arg(a, 0)?, vm.arg(a, 1)?);
            Ok(ordv(cmp_typed(vm, x, &p, &q)))
        }),
        "any.partial_cmp" => n(|vm, a, x| Ok(Value::opt(pcmp_typed(vm, x, a)?.map(ordv)))),
        "any.max" => n(|vm, a, x| {
            let (p, q) = (vm.arg(a, 0)?, vm.arg(a, 1)?);
            Ok(if cmp_typed(vm, x, &p, &q) == Ordering::Greater { p } else { q })
        }),
        "any.min" => n(|vm, a, x| {
            let (p, q) = (vm.arg(a, 0)?, vm.arg(a, 1)?);
            Ok(if cmp_typed(vm, x, &p, &q) == Ordering::Greater { q } else { p })
        }),
        "any.clamp" => n(|vm, a, x| {
            let (v, lo, hi) = (vm.arg(a, 0)?, vm.arg(a, 1)?, vm.arg(a, 2)?);
            if cmp_typed(vm, x, &lo, &hi) == Ordering::Greater {
                return Err(Trap::panic("assertion failed: min <= max"));
            }
            Ok(if cmp_typed(vm, x, &v, &lo) == Ordering::Less {
                lo
            } else if cmp_typed(vm, x, &v, &hi) == Ordering::Greater {
                hi
            } else {
                v
            })
        }),

        // ---------------------------------------------------------- int
        "int.abs" => n(|vm, a, x| {
            let t = ity(x);
            let v = widen(t, int(&vm.arg(a, 0)?)?);
            narrow(t, v.abs()).map(Value::Int).ok_or_else(|| Trap::panic("attempt to negate with overflow"))
        }),
        "int.pow" => n(|vm, a, x| {
            let t = ity(x);
            let b = int(&vm.arg(a, 0)?)?;
            let e = int(&vm.arg(a, 1)?)? as u32;
            vm.charge(e as u64 / 8)?;
            ipow(t, b, e).map(Value::Int).ok_or_else(|| Trap::panic("attempt to multiply with overflow"))
        }),
        "int.checked_add" | "int.checked_sub" | "int.checked_mul" | "int.checked_div" | "int.checked_rem" => {
            fn f(vm: &mut Vm, a: Args, x: u32, op: IntOp) -> VResult<Value> {
                let t = ity(x);
                let p = int(&vm.arg(a, 0)?)?;
                let q = int(&vm.arg(a, 1)?)?;
                Ok(Value::opt(int_bin(op, t, p, q).ok().map(Value::Int)))
            }
            match key {
                "int.checked_add" => n(|vm, a, x| f(vm, a, x, IntOp::Add)),
                "int.checked_sub" => n(|vm, a, x| f(vm, a, x, IntOp::Sub)),
                "int.checked_mul" => n(|vm, a, x| f(vm, a, x, IntOp::Mul)),
                "int.checked_div" => n(|vm, a, x| f(vm, a, x, IntOp::Div)),
                _ => n(|vm, a, x| f(vm, a, x, IntOp::Rem)),
            }
        }
        "int.checked_pow" => n(|vm, a, x| {
            let t = ity(x);
            let b = int(&vm.arg(a, 0)?)?;
            let e = int(&vm.arg(a, 1)?)? as u32;
            Ok(Value::opt(ipow(t, b, e).map(Value::Int)))
        }),
        "int.checked_neg" => n(|vm, a, x| {
            let t = ity(x);
            Ok(opt_int(t, Some(-widen(t, int(&vm.arg(a, 0)?)?))))
        }),
        "int.checked_abs" => n(|vm, a, x| {
            let t = ity(x);
            Ok(opt_int(t, Some(widen(t, int(&vm.arg(a, 0)?)?).abs())))
        }),
        "int.wrapping_add" => n(|vm, a, x| {
            let t = ity(x);
            Ok(Value::Int(wrap(t, widen(t, int(&vm.arg(a, 0)?)?) + widen(t, int(&vm.arg(a, 1)?)?))))
        }),
        "int.wrapping_sub" => n(|vm, a, x| {
            let t = ity(x);
            Ok(Value::Int(wrap(t, widen(t, int(&vm.arg(a, 0)?)?) - widen(t, int(&vm.arg(a, 1)?)?))))
        }),
        "int.wrapping_mul" => n(|vm, a, x| {
            let t = ity(x);
            Ok(Value::Int(wrap(t, widen(t, int(&vm.arg(a, 0)?)?).wrapping_mul(widen(t, int(&vm.arg(a, 1)?)?)))))
        }),
        "int.wrapping_neg" => n(|vm, a, x| {
            let t = ity(x);
            Ok(Value::Int(wrap(t, -widen(t, int(&vm.arg(a, 0)?)?))))
        }),
        "int.wrapping_pow" => n(|vm, a, x| {
            let t = ity(x);
            let b = widen(t, int(&vm.arg(a, 0)?)?);
            let e = int(&vm.arg(a, 1)?)? as u32;
            let mut acc: i128 = 1;
            for _ in 0..e {
                acc = wrap(t, acc.wrapping_mul(b)) as i128;
                acc = widen(t, acc as i64);
            }
            Ok(Value::Int(wrap(t, acc)))
        }),
        "int.saturating_add" => n(|vm, a, x| {
            let t = ity(x);
            Ok(Value::Int(sat(t, widen(t, int(&vm.arg(a, 0)?)?) + widen(t, int(&vm.arg(a, 1)?)?))))
        }),
        "int.saturating_sub" => n(|vm, a, x| {
            let t = ity(x);
            Ok(Value::Int(sat(t, widen(t, int(&vm.arg(a, 0)?)?) - widen(t, int(&vm.arg(a, 1)?)?))))
        }),
        "int.saturating_mul" => n(|vm, a, x| {
            let t = ity(x);
            let r = widen(t, int(&vm.arg(a, 0)?)?).saturating_mul(widen(t, int(&vm.arg(a, 1)?)?));
            Ok(Value::Int(sat(t, r)))
        }),
        "int.saturating_pow" => n(|vm, a, x| {
            let t = ity(x);
            let b = int(&vm.arg(a, 0)?)?;
            let e = int(&vm.arg(a, 1)?)? as u32;
            Ok(Value::Int(match ipow(t, b, e) {
                Some(v) => v,
                None => {
                    if widen(t, b) < 0 && e % 2 == 1 {
                        narrow(t, t.min()).unwrap()
                    } else {
                        narrow(t, t.max()).unwrap()
                    }
                }
            }))
        }),
        "int.overflowing_add" | "int.overflowing_sub" | "int.overflowing_mul" => {
            fn f(vm: &mut Vm, a: Args, x: u32, op: u8) -> VResult<Value> {
                let t = ity(x);
                let p = widen(t, int(&vm.arg(a, 0)?)?);
                let q = widen(t, int(&vm.arg(a, 1)?)?);
                let r = match op {
                    0 => p + q,
                    1 => p - q,
                    _ => p.wrapping_mul(q),
                };
                let w = wrap(t, r);
                Ok(Value::tuple(vec![Value::Int(w), Value::Bool(widen(t, w) != r)]))
            }
            match key {
                "int.overflowing_add" => n(|vm, a, x| f(vm, a, x, 0)),
                "int.overflowing_sub" => n(|vm, a, x| f(vm, a, x, 1)),
                _ => n(|vm, a, x| f(vm, a, x, 2)),
            }
        }
        "int.rem_euclid" => n(|vm, a, x| {
            let t = ity(x);
            let p = widen(t, int(&vm.arg(a, 0)?)?);
            let q = widen(t, int(&vm.arg(a, 1)?)?);
            if q == 0 {
                return Err(Trap::panic("attempt to calculate the remainder with a divisor of zero"));
            }
            Ok(Value::Int(narrow(t, p.rem_euclid(q)).ok_or_else(|| Trap::panic("attempt to calculate the remainder with overflow"))?))
        }),
        "int.div_euclid" => n(|vm, a, x| {
            let t = ity(x);
            let p = widen(t, int(&vm.arg(a, 0)?)?);
            let q = widen(t, int(&vm.arg(a, 1)?)?);
            if q == 0 {
                return Err(Trap::panic("attempt to divide by zero"));
            }
            Ok(Value::Int(narrow(t, p.div_euclid(q)).ok_or_else(|| Trap::panic("attempt to divide with overflow"))?))
        }),
        "int.signum" => n(|vm, a, x| Ok(Value::Int(widen(ity(x), int(&vm.arg(a, 0)?)?).signum() as i64))),
        "int.is_positive" => n(|vm, a, x| Ok(Value::Bool(widen(ity(x), int(&vm.arg(a, 0)?)?) > 0))),
        "int.is_negative" => n(|vm, a, x| Ok(Value::Bool(widen(ity(x), int(&vm.arg(a, 0)?)?) < 0))),
        "int.count_ones" | "int.count_zeros" | "int.leading_zeros" | "int.trailing_zeros" => {
            fn bits_of(t: IntTy, v: i64) -> u64 {
                if t.bits() == 64 {
                    v as u64
                } else {
                    (v as u64) & ((1u64 << t.bits()) - 1)
                }
            }
            match key {
                "int.count_ones" => n(|vm, a, x| Ok(Value::Int(bits_of(ity(x), int(&vm.arg(a, 0)?)?).count_ones() as i64))),
                "int.count_zeros" => n(|vm, a, x| {
                    let t = ity(x);
                    Ok(Value::Int((t.bits() - bits_of(t, int(&vm.arg(a, 0)?)?).count_ones()) as i64))
                }),
                "int.leading_zeros" => n(|vm, a, x| {
                    let t = ity(x);
                    Ok(Value::Int((bits_of(t, int(&vm.arg(a, 0)?)?).leading_zeros() - (64 - t.bits())) as i64))
                }),
                _ => n(|vm, a, x| {
                    let t = ity(x);
                    let b = bits_of(t, int(&vm.arg(a, 0)?)?);
                    Ok(Value::Int(if b == 0 { t.bits() as i64 } else { b.trailing_zeros() as i64 }))
                }),
            }
        }
        "int.is_power_of_two" => n(|vm, a, x| Ok(Value::Bool((widen(ity(x), int(&vm.arg(a, 0)?)?) as u128).is_power_of_two()))),
        "int.next_power_of_two" => n(|vm, a, x| {
            let t = ity(x);
            let v = (widen(t, int(&vm.arg(a, 0)?)?) as u128).next_power_of_two();
            narrow(t, v as i128).map(Value::Int).ok_or_else(|| Trap::panic("attempt to add with overflow"))
        }),
        "int.abs_diff" => n(|vm, a, x| {
            let t = ity(x);
            let d = (widen(t, int(&vm.arg(a, 0)?)?) - widen(t, int(&vm.arg(a, 1)?)?)).abs();
            Ok(Value::Int(wrap(t.unsigned(), d)))
        }),
        "int.unsigned_abs" => n(|vm, a, x| {
            let t = ity(x);
            Ok(Value::Int(wrap(t.unsigned(), widen(t, int(&vm.arg(a, 0)?)?).abs())))
        }),
        "int.isqrt" => n(|vm, a, x| {
            let t = ity(x);
            let v = widen(t, int(&vm.arg(a, 0)?)?);
            if v < 0 {
                return Err(Trap::panic("argument of integer square root cannot be negative"));
            }
            let mut r = (v as f64).sqrt() as i128;
            while r * r > v {
                r -= 1;
            }
            while (r + 1) * (r + 1) <= v {
                r += 1;
            }
            Ok(Value::Int(r as i64))
        }),
        "int.ilog2" | "int.ilog10" => {
            fn f(vm: &mut Vm, a: Args, x: u32, base: i128) -> VResult<Value> {
                let t = ity(x);
                let mut v = widen(t, int(&vm.arg(a, 0)?)?);
                if v <= 0 {
                    return Err(Trap::panic("argument of integer logarithm must be positive"));
                }
                let mut k = 0;
                while v >= base {
                    v /= base;
                    k += 1;
                }
                Ok(Value::Int(k))
            }
            if key == "int.ilog2" {
                n(|vm, a, x| f(vm, a, x, 2))
            } else {
                n(|vm, a, x| f(vm, a, x, 10))
            }
        }
        "int.swap_bytes" => n(|vm, a, x| {
            let t = ity(x);
            let v = int(&vm.arg(a, 0)?)? as u64;
            let s = v.swap_bytes() >> (64 - t.bits());
            Ok(Value::Int(wrap(t, s as i128)))
        }),
        "int.reverse_bits" => n(|vm, a, x| {
            let t = ity(x);
            let v = int(&vm.arg(a, 0)?)? as u64;
            let s = v.reverse_bits() >> (64 - t.bits());
            Ok(Value::Int(wrap(t, s as i128)))
        }),
        "int.rotate_left" | "int.rotate_right" => {
            fn f(vm: &mut Vm, a: Args, x: u32, left: bool) -> VResult<Value> {
                let t = ity(x);
                let bits = t.bits();
                let mask: u64 = if bits == 64 { u64::MAX } else { (1u64 << bits) - 1 };
                let v = (int(&vm.arg(a, 0)?)? as u64) & mask;
                let k = (int(&vm.arg(a, 1)?)? as u32) % bits;
                let k = if left { k } else { (bits - k) % bits };
                let r = if k == 0 { v } else { ((v << k) | (v >> (bits - k))) & mask };
                Ok(Value::Int(wrap(t, r as i128)))
            }
            if key == "int.rotate_left" {
                n(|vm, a, x| f(vm, a, x, true))
            } else {
                n(|vm, a, x| f(vm, a, x, false))
            }
        }

        // ---------------------------------------------------------- float
        k if k.starts_with("float.") => float_native(&k[6..]),

        // ---------------------------------------------------------- char
        k if k.starts_with("char.") => char_native(&k[5..]),
        k if k.starts_with("u8.") => u8_native(&k[3..]),
        "bool.then_some" => n(|vm, a, _| Ok(if boo(&vm.arg(a, 0)?)? { Value::some(vm.arg(a, 1)?) } else { Value::none() })),
        "bool.then" => n(|vm, a, _| {
            if boo(&vm.arg(a, 0)?)? {
                let f = vm.arg(a, 1)?;
                Ok(Value::some(vm.call_value(&f, &[])?))
            } else {
                Ok(Value::none())
            }
        }),

        // ---------------------------------------------------------- paths, files
        k if fsio::native(k).is_some() => fsio::native(k),
        // ---------------------------------------------------------- str / String
        k if k.starts_with("str.") => str_native(&k[4..]),
        k if k.starts_with("string.") => string_native(&k[7..]),

        // ---------------------------------------------------------- slices, vec, deque
        k if k.starts_with("slice.") => slice_native(&k[6..]),
        k if k.starts_with("vec.") || k.starts_with("deque.") => vec_native(k.split_once('.').unwrap().1),
        "coll.extend" => n(|vm, a, x| {
            let ord = vm.key_ord(x);
            let target = vm.raw(a, 0);
            let src = vm.arg(a, 1)?;
            let items = vm.collect_items(src)?;
            let mut vals = Vec::with_capacity(items.len());
            for i in items {
                vals.push(vm.deref(&i)?);
            }
            vm.charge(vals.len() as u64)?;
            charge_mem((vals.len() * SLOT) as u64)?;
            vm.with_mut(&target, |slot| {
                match slot {
                    Value::Vec(h) => {
                        let hh = Rc::make_mut(h);
                        hh.v.extend(vals);
                        hh.recharge();
                    }
                    Value::Str(h) => {
                        let hh = Rc::make_mut(h);
                        for v in vals {
                            match v {
                                Value::Char(c) => hh.s.push(c),
                                Value::Str(s) => hh.s.push_str(&s.s),
                                _ => {}
                            }
                        }
                        hh.recharge();
                    }
                    Value::Map(h) => {
                        let hh = Rc::make_mut(h);
                        for v in vals {
                            if hh.set {
                                if hh.get(&v).is_none() {
                                    hh.insert(v, Value::Unit);
                                }
                            } else if let Some(f) = v.fields() {
                                hh.insert(f[0].clone(), f[1].clone());
                            }
                        }
                    }
                    Value::BMap(h) => {
                        let hh = Rc::make_mut(h);
                        hh.set_ord(ord);
                        for v in vals {
                            if hh.set {
                                hh.insert_new(v, Value::Unit);
                            } else if let Some(f) = v.fields() {
                                hh.insert(f[0].clone(), f[1].clone());
                            }
                        }
                        hh.recharge();
                    }
                    v => return Err(type_err("collection", v)),
                }
                Ok(())
            })?;
            Ok(Value::Unit)
        }),

        // ---------------------------------------------------------- maps & sets
        // `*m.entry(k).or_insert(d) op= x` on an integer HashMap value, fused
        // by the compiler: args [map (moved in), k, d, x], aux = op << 8 | int type
        // `v.push(x)` on an owned local Vec, fused by the compiler: the Vec is
        // moved into argument 0 (no reference to the local)
        "owned.vec_push" => n(|vm, a, _| {
            let x = std::mem::take(&mut vm.stack[a.base + 1]);
            match &mut vm.stack[a.base] {
                Value::Vec(h) => {
                    let hh = Rc::make_mut(h);
                    if hh.v.len() == hh.v.capacity() && !mem_fits(((hh.v.len().max(4)) * SLOT) as u64) {
                        return Err(Trap { kind: TrapKind::Memory, pos: None });
                    }
                    hh.v.push(x);
                    hh.recharge();
                    Ok(Value::Unit)
                }
                v => Err(type_err("Vec", v)),
            }
        }),
        "hmap.entry_op" => n(|vm, a, x| {
            let k = vm.arg(a, 1)?;
            let d = vm.arg(a, 2)?;
            let rhs = int(&vm.arg(a, 3)?)?;
            let t = IntTy::from_code(x & 0xff);
            let op = match x >> 8 {
                0 => IntOp::Add,
                1 => IntOp::Sub,
                _ => IntOp::Mul,
            };
            match &mut vm.stack[a.base] {
                Value::Map(m) => {
                    let m = Rc::make_mut(m);
                    if m.get(&k).is_none() {
                        m.insert(k.clone(), d);
                    }
                    match m.get_mut(&k) {
                        Some(slot) => {
                            let old = int(slot)?;
                            *slot = Value::Int(int_bin(op, t, old, rhs)?);
                            Ok(Value::Unit)
                        }
                        None => Err(Trap::internal("entry vanished")),
                    }
                }
                v => Err(type_err("map", v)),
            }
        }),
        k if k.starts_with("map.") || k.starts_with("bmap.") => map_native(k.split_once('.').unwrap().1),
        k if k.starts_with("set.") || k.starts_with("bset.") => set_native(k.split_once('.').unwrap().1),
        k if k.starts_with("entry.") => entry_native(&k[6..]),

        // ---------------------------------------------------------- Option / Result
        k if k.starts_with("opt.") => opt_native(&k[4..]),
        k if k.starts_with("res.") => res_native(&k[4..]),

        // ---------------------------------------------------------- iterators
        k if k.starts_with("iter.") => iter_native(&k[5..]),
        "range.contains" => n(|vm, a, _| {
            let r = vm.arg(a, 0)?;
            let x = vm.arg(a, 1)?;
            let f = r.fields().ok_or_else(|| type_err("range", &r))?;
            let lo_ok = f[0] == Value::Unit || value_cmp(&f[0], &x) != Ordering::Greater;
            let hi_ok = f[1] == Value::Unit
                || if f[2] == Value::Bool(true) {
                    value_cmp(&x, &f[1]) != Ordering::Greater
                } else {
                    value_cmp(&x, &f[1]) == Ordering::Less
                };
            Ok(Value::Bool(lo_ok && hi_ok))
        }),
        "range.is_empty" => n(|vm, a, _| {
            let r = vm.arg(a, 0)?;
            let f = r.fields().ok_or_else(|| type_err("range", &r))?;
            let incl = f[2] == Value::Bool(true);
            Ok(Value::Bool(if incl { value_cmp(&f[0], &f[1]) == Ordering::Greater } else { value_cmp(&f[0], &f[1]) != Ordering::Less }))
        }),
        "ordering.reverse" => n(|vm, a, _| Ok(ordv(ord_of(&vm.arg(a, 0)?)?.reverse()))),
        "ordering.then" => n(|vm, a, _| Ok(ordv(ord_of(&vm.arg(a, 0)?)?.then(ord_of(&vm.arg(a, 1)?)?)))),
        "ordering.then_with" => n(|vm, a, _| {
            let o = ord_of(&vm.arg(a, 0)?)?;
            if o != Ordering::Equal {
                return Ok(ordv(o));
            }
            let f = vm.arg(a, 1)?;
            vm.call_value(&f, &[])
        }),
        "ordering.is_lt" => n(|vm, a, _| Ok(Value::Bool(ord_of(&vm.arg(a, 0)?)?.is_lt()))),
        "ordering.is_le" => n(|vm, a, _| Ok(Value::Bool(ord_of(&vm.arg(a, 0)?)?.is_le()))),
        "ordering.is_gt" => n(|vm, a, _| Ok(Value::Bool(ord_of(&vm.arg(a, 0)?)?.is_gt()))),
        "ordering.is_ge" => n(|vm, a, _| Ok(Value::Bool(ord_of(&vm.arg(a, 0)?)?.is_ge()))),
        "ordering.is_eq" => n(|vm, a, _| Ok(Value::Bool(ord_of(&vm.arg(a, 0)?)?.is_eq()))),
        "ordering.is_ne" => n(|vm, a, _| Ok(Value::Bool(ord_of(&vm.arg(a, 0)?)?.is_ne()))),
        "index.slice" => n(|vm, a, _| {
            let b = vm.arg(a, 0)?;
            let r = vm.arg(a, 1)?;
            match &b {
                Value::Vec(h) => {
                    let (lo, hi) = range_bounds(&r, h.v.len())?;
                    check_slice_range(lo, hi, h.v.len())?;
                    vm.charge((hi - lo) as u64 / 8)?;
                    Ok(Value::vec(h.v[lo..hi].to_vec()))
                }
                Value::Str(h) => {
                    let (lo, hi) = range_bounds(&r, h.s.len())?;
                    check_str_range(&h.s, lo, hi)?;
                    Ok(Value::str(h.s[lo..hi].to_string()))
                }
                v => Err(type_err("slice", v)),
            }
        }),
        "index.slice_mut" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            let place = place_of(&r)?;
            let len = vm.vec_len(&place)?;
            let (lo, hi) = range_bounds(&vm.arg(a, 1)?, len)?;
            check_slice_range(lo, hi, len)?;
            Ok(sub_ref(&place, PathElem::Slice(lo, hi)))
        }),
        "index.map" => n(|vm, a, _| {
            let m = vm.arg(a, 0)?;
            let k = vm.arg(a, 1)?;
            map_get(&m, &k)?.ok_or_else(|| Trap::panic("no entry found for key"))
        }),
        "index.deque" => n(|vm, a, _| {
            let v = vv(&vm.arg(a, 0)?)?;
            let i = usz(&vm.arg(a, 1)?)?;
            v.v.get(i).cloned().ok_or_else(|| Trap::panic("Out of bounds access"))
        }),
        _ => None,
    }
}

/// Order of two values of type `x` (`u64` above `i64::MAX` included).
fn cmp_typed(vm: &mut Vm, x: u32, a: &Value, b: &Value) -> Ordering {
    let d = vm.ord_of(x);
    cmp_total(d.as_deref(), a, b)
}
fn pcmp_typed(vm: &mut Vm, x: u32, a: Args) -> VResult<Option<Ordering>> {
    let (p, q) = (vm.arg(a, 0)?, vm.arg(a, 1)?);
    let d = vm.ord_of(x);
    Ok(cmp_d(d.as_deref(), &p, &q))
}

fn assert_fail(vm: &mut Vm, a: Args, x: u32, op: &str) -> VResult<Value> {
    let l = vm.arg(a, 0)?;
    let r = vm.arg(a, 1)?;
    let t = vm.ty(x);
    let ls = vm.debug_string(&l, t)?;
    let rs = vm.debug_string(&r, t)?;
    let custom = if a.n > 2 {
        match vm.arg(a, 2)? {
            Value::Str(s) => format!(": {}", s.s),
            _ => String::new(),
        }
    } else {
        String::new()
    };
    Err(Trap::panic(format!("assertion `left {} right` failed{}\n  left: {}\n right: {}", op, custom, ls, rs)))
}

fn float_native(m: &str) -> Option<NativeFn> {
    macro_rules! f1 {
        ($e:expr) => {
            n(|vm, a, x| {
                let v = flt(&vm.arg(a, 0)?)?;
                let g: fn(f64) -> f64 = $e;
                Ok(Value::Float(round_f(fty(x), g(v))))
            })
        };
    }
    macro_rules! f2 {
        ($e:expr) => {
            n(|vm, a, x| {
                let v = flt(&vm.arg(a, 0)?)?;
                let w = flt(&vm.arg(a, 1)?)?;
                let g: fn(f64, f64) -> f64 = $e;
                Ok(Value::Float(round_f(fty(x), g(v, w))))
            })
        };
    }
    macro_rules! fb {
        ($e:expr) => {
            n(|vm, a, _| {
                let v = flt(&vm.arg(a, 0)?)?;
                let g: fn(f64) -> bool = $e;
                Ok(Value::Bool(g(v)))
            })
        };
    }
    match m {
        "sqrt" => n(|vm, a, x| {
            let v = flt(&vm.arg(a, 0)?)?;
            Ok(Value::Float(if fty(x) == FloatTy::F32 { (v as f32).sqrt() as f64 } else { v.sqrt() }))
        }),
        "cbrt" => f1!(|v| v.cbrt()),
        "abs" => f1!(|v| v.abs()),
        "powi" => n(|vm, a, x| {
            let v = flt(&vm.arg(a, 0)?)?;
            let e = int(&vm.arg(a, 1)?)? as i32;
            Ok(Value::Float(if fty(x) == FloatTy::F32 { (v as f32).powi(e) as f64 } else { v.powi(e) }))
        }),
        "powf" => n(|vm, a, x| {
            let v = flt(&vm.arg(a, 0)?)?;
            let e = flt(&vm.arg(a, 1)?)?;
            Ok(Value::Float(if fty(x) == FloatTy::F32 { (v as f32).powf(e as f32) as f64 } else { v.powf(e) }))
        }),
        "floor" => f1!(|v| v.floor()),
        "ceil" => f1!(|v| v.ceil()),
        "round" => f1!(|v| v.round()),
        "trunc" => f1!(|v| v.trunc()),
        "fract" => f1!(|v| v.fract()),
        "exp" => f1!(|v| v.exp()),
        "exp2" => f1!(|v| v.exp2()),
        "ln" => f1!(|v| v.ln()),
        "log10" => f1!(|v| v.log10()),
        "log2" => f1!(|v| v.log2()),
        "log" => f2!(|v, b| v.log(b)),
        "sin" => f1!(|v| v.sin()),
        "cos" => f1!(|v| v.cos()),
        "tan" => f1!(|v| v.tan()),
        "asin" => f1!(|v| v.asin()),
        "acos" => f1!(|v| v.acos()),
        "atan" => f1!(|v| v.atan()),
        "atan2" => f2!(|v, o| v.atan2(o)),
        "sinh" => f1!(|v| v.sinh()),
        "cosh" => f1!(|v| v.cosh()),
        "tanh" => f1!(|v| v.tanh()),
        "hypot" => f2!(|v, o| v.hypot(o)),
        "max" => f2!(|v, o| v.max(o)),
        "min" => f2!(|v, o| v.min(o)),
        "rem_euclid" => f2!(|v, o| v.rem_euclid(o)),
        "div_euclid" => f2!(|v, o| v.div_euclid(o)),
        "recip" => f1!(|v| v.recip()),
        "signum" => f1!(|v| v.signum()),
        "to_degrees" => f1!(|v| v.to_degrees()),
        "to_radians" => f1!(|v| v.to_radians()),
        "clamp" => n(|vm, a, x| {
            let v = flt(&vm.arg(a, 0)?)?;
            let lo = flt(&vm.arg(a, 1)?)?;
            let hi = flt(&vm.arg(a, 2)?)?;
            if lo.partial_cmp(&hi).is_none_or(|o| o == Ordering::Greater) {
                return Err(Trap::panic(format!("min > max, or either was NaN. min = {:?}, max = {:?}", lo, hi)));
            }
            Ok(Value::Float(round_f(fty(x), v.clamp(lo, hi))))
        }),
        "mul_add" => n(|vm, a, x| {
            let v = flt(&vm.arg(a, 0)?)?;
            let p = flt(&vm.arg(a, 1)?)?;
            let q = flt(&vm.arg(a, 2)?)?;
            Ok(Value::Float(round_f(fty(x), v.mul_add(p, q))))
        }),
        "is_nan" => fb!(|v| v.is_nan()),
        "is_infinite" => fb!(|v| v.is_infinite()),
        "is_finite" => fb!(|v| v.is_finite()),
        "is_sign_negative" => fb!(|v| v.is_sign_negative()),
        "is_sign_positive" => fb!(|v| v.is_sign_positive()),
        "total_cmp" => n(|vm, a, _| Ok(ordv(flt(&vm.arg(a, 0)?)?.total_cmp(&flt(&vm.arg(a, 1)?)?)))),
        "to_bits" => n(|vm, a, x| {
            let v = flt(&vm.arg(a, 0)?)?;
            Ok(Value::Int(if fty(x) == FloatTy::F32 { (v as f32).to_bits() as i64 } else { v.to_bits() as i64 }))
        }),
        _ => None,
    }
}

/// `u8` ASCII methods (`b.is_ascii_digit()`, ...).
fn u8_native(m: &str) -> Option<NativeFn> {
    macro_rules! pred {
        ($f:ident) => {
            n(|vm, a, _| Ok(Value::Bool((int(&vm.arg(a, 0)?)? as u8).$f())))
        };
    }
    match m {
        "is_ascii" => pred!(is_ascii),
        "is_ascii_digit" => pred!(is_ascii_digit),
        "is_ascii_hexdigit" => pred!(is_ascii_hexdigit),
        "is_ascii_alphabetic" => pred!(is_ascii_alphabetic),
        "is_ascii_alphanumeric" => pred!(is_ascii_alphanumeric),
        "is_ascii_uppercase" => pred!(is_ascii_uppercase),
        "is_ascii_lowercase" => pred!(is_ascii_lowercase),
        "is_ascii_punctuation" => pred!(is_ascii_punctuation),
        "is_ascii_whitespace" => pred!(is_ascii_whitespace),
        "is_ascii_graphic" => pred!(is_ascii_graphic),
        "is_ascii_control" => pred!(is_ascii_control),
        "to_ascii_uppercase" => n(|vm, a, _| Ok(Value::Int((int(&vm.arg(a, 0)?)? as u8).to_ascii_uppercase() as i64))),
        "to_ascii_lowercase" => n(|vm, a, _| Ok(Value::Int((int(&vm.arg(a, 0)?)? as u8).to_ascii_lowercase() as i64))),
        "eq_ignore_ascii_case" => n(|vm, a, _| {
            let (x, y) = (int(&vm.arg(a, 0)?)? as u8, int(&vm.arg(a, 1)?)? as u8);
            Ok(Value::Bool(x.eq_ignore_ascii_case(&y)))
        }),
        _ => None,
    }
}

fn char_native(m: &str) -> Option<NativeFn> {
    macro_rules! cb {
        ($e:expr) => {
            n(|vm, a, _| {
                let c = chr(&vm.arg(a, 0)?)?;
                let g: fn(char) -> bool = $e;
                Ok(Value::Bool(g(c)))
            })
        };
    }
    match m {
        "is_alphabetic" => cb!(|c| c.is_alphabetic()),
        "is_numeric" => cb!(|c| c.is_numeric()),
        "is_alphanumeric" => cb!(|c| c.is_alphanumeric()),
        "is_whitespace" => cb!(|c| c.is_whitespace()),
        "is_uppercase" => cb!(|c| c.is_uppercase()),
        "is_lowercase" => cb!(|c| c.is_lowercase()),
        "is_control" => cb!(|c| c.is_control()),
        "is_ascii" => cb!(|c| c.is_ascii()),
        "is_ascii_digit" => cb!(|c| c.is_ascii_digit()),
        "is_ascii_hexdigit" => cb!(|c| c.is_ascii_hexdigit()),
        "is_ascii_alphabetic" => cb!(|c| c.is_ascii_alphabetic()),
        "is_ascii_alphanumeric" => cb!(|c| c.is_ascii_alphanumeric()),
        "is_ascii_uppercase" => cb!(|c| c.is_ascii_uppercase()),
        "is_ascii_lowercase" => cb!(|c| c.is_ascii_lowercase()),
        "is_ascii_punctuation" => cb!(|c| c.is_ascii_punctuation()),
        "is_ascii_whitespace" => cb!(|c| c.is_ascii_whitespace()),
        "is_ascii_graphic" => cb!(|c| c.is_ascii_graphic()),
        "is_ascii_control" => cb!(|c| c.is_ascii_control()),
        "is_digit" => n(|vm, a, _| {
            let c = chr(&vm.arg(a, 0)?)?;
            let r = int(&vm.arg(a, 1)?)? as u32;
            if r > 36 {
                return Err(Trap::panic("to_digit: radix is too high (maximum 36)"));
            }
            Ok(Value::Bool(c.is_digit(r)))
        }),
        "to_digit" => n(|vm, a, _| {
            let c = chr(&vm.arg(a, 0)?)?;
            let r = int(&vm.arg(a, 1)?)? as u32;
            if r > 36 {
                return Err(Trap::panic("to_digit: radix is too high (maximum 36)"));
            }
            Ok(Value::opt(c.to_digit(r).map(|d| Value::Int(d as i64))))
        }),
        "to_ascii_uppercase" => n(|vm, a, _| Ok(Value::Char(chr(&vm.arg(a, 0)?)?.to_ascii_uppercase()))),
        "to_ascii_lowercase" => n(|vm, a, _| Ok(Value::Char(chr(&vm.arg(a, 0)?)?.to_ascii_lowercase()))),
        "to_uppercase" => n(|vm, a, _| Ok(seq(chr(&vm.arg(a, 0)?)?.to_uppercase().map(Value::Char).collect()))),
        "to_lowercase" => n(|vm, a, _| Ok(seq(chr(&vm.arg(a, 0)?)?.to_lowercase().map(Value::Char).collect()))),
        "len_utf8" => n(|vm, a, _| Ok(Value::Int(chr(&vm.arg(a, 0)?)?.len_utf8() as i64))),
        "eq_ignore_ascii_case" => n(|vm, a, _| Ok(Value::Bool(chr(&vm.arg(a, 0)?)?.eq_ignore_ascii_case(&chr(&vm.arg(a, 1)?)?)))),
        _ => None,
    }
}

fn str_native(m: &str) -> Option<NativeFn> {
    match m {
        "len" => n(|vm, a, _| Ok(Value::Int(sv(&vm.arg(a, 0)?)?.s.len() as i64))),
        "is_empty" => n(|vm, a, _| Ok(Value::Bool(sv(&vm.arg(a, 0)?)?.s.is_empty()))),
        "char_count" => n(|vm, a, _| Ok(Value::Int(sv(&vm.arg(a, 0)?)?.s.chars().count() as i64))),
        "chars" => n(|vm, a, _| {
            let s = sv(&vm.arg(a, 0)?)?;
            let l = s.s.len();
            Ok(iter_value(IterObj::Chars { s, front: 0, back: l }))
        }),
        "char_indices" => n(|vm, a, _| {
            let s = sv(&vm.arg(a, 0)?)?;
            let l = s.s.len();
            Ok(iter_value(IterObj::CharIndices { s, front: 0, back: l }))
        }),
        "bytes" => n(|vm, a, _| {
            let s = sv(&vm.arg(a, 0)?)?;
            let l = s.s.len();
            Ok(iter_value(IterObj::Bytes { s, front: 0, back: l }))
        }),
        "as_bytes" => n(|vm, a, _| Ok(Value::vec(sv(&vm.arg(a, 0)?)?.s.bytes().map(|b| Value::Int(b as i64)).collect()))),
        "lines" => n(|vm, a, _| {
            let s = sv(&vm.arg(a, 0)?)?;
            vm.charge(s.s.len() as u64 / 8)?;
            Ok(seq(s.s.lines().map(Value::str).collect()))
        }),
        "split_whitespace" => n(|vm, a, _| {
            let s = sv(&vm.arg(a, 0)?)?;
            vm.charge(s.s.len() as u64 / 8)?;
            Ok(seq(s.s.split_whitespace().map(Value::str).collect()))
        }),
        "split_ascii_whitespace" => n(|vm, a, _| {
            let s = sv(&vm.arg(a, 0)?)?;
            Ok(seq(s.s.split_ascii_whitespace().map(Value::str).collect()))
        }),
        "split" | "rsplit" | "split_terminator" => {
            fn f(vm: &mut Vm, a: Args, mode: u8) -> VResult<Value> {
                let s = sv(&vm.arg(a, 0)?)?;
                let p = pat_of(&vm.arg(a, 1)?)?;
                let mut parts = split_by(vm, &s.s, &p, usize::MAX)?;
                if mode == 2 && parts.last().map(|x| x.is_empty()).unwrap_or(false) {
                    parts.pop();
                }
                if mode == 1 {
                    parts.reverse();
                }
                Ok(seq(strs(parts)))
            }
            match m {
                "split" => n(|vm, a, _| f(vm, a, 0)),
                "rsplit" => n(|vm, a, _| f(vm, a, 1)),
                _ => n(|vm, a, _| f(vm, a, 2)),
            }
        }
        "split_inclusive" => n(|vm, a, _| {
            let s = sv(&vm.arg(a, 0)?)?;
            let p = pat_of(&vm.arg(a, 1)?)?;
            let ms = find_all(vm, &s.s, &p, usize::MAX)?;
            let mut out = Vec::new();
            let mut last = 0;
            for (st, l) in ms {
                out.push(s.s[last..st + l].to_string());
                last = st + l;
            }
            if last < s.s.len() {
                out.push(s.s[last..].to_string());
            }
            Ok(seq(strs(out)))
        }),
        "splitn" => n(|vm, a, _| {
            let s = sv(&vm.arg(a, 0)?)?;
            let k = usz(&vm.arg(a, 1)?)?;
            let p = pat_of(&vm.arg(a, 2)?)?;
            if k == 0 {
                return Ok(seq(vec![]));
            }
            let parts = split_by(vm, &s.s, &p, k)?;
            Ok(seq(strs(parts)))
        }),
        "rsplitn" => n(|vm, a, _| {
            let s = sv(&vm.arg(a, 0)?)?;
            let k = usz(&vm.arg(a, 1)?)?;
            let p = pat_of(&vm.arg(a, 2)?)?;
            if k == 0 {
                return Ok(seq(vec![]));
            }
            let ms = find_all(vm, &s.s, &p, usize::MAX)?;
            let mut out = Vec::new();
            let mut end = s.s.len();
            for (st, l) in ms.iter().rev() {
                if out.len() + 1 >= k {
                    break;
                }
                out.push(s.s[st + l..end].to_string());
                end = *st;
            }
            out.push(s.s[..end].to_string());
            Ok(seq(strs(out)))
        }),
        "split_once" | "rsplit_once" => {
            fn f(vm: &mut Vm, a: Args, rev: bool) -> VResult<Value> {
                let s = sv(&vm.arg(a, 0)?)?;
                let p = pat_of(&vm.arg(a, 1)?)?;
                let ms = find_all(vm, &s.s, &p, if rev { usize::MAX } else { 1 })?;
                let m = if rev { ms.last() } else { ms.first() };
                Ok(match m {
                    Some((st, l)) => Value::some(Value::tuple(vec![Value::str(&s.s[..*st]), Value::str(&s.s[st + l..])])),
                    None => Value::none(),
                })
            }
            if m == "split_once" {
                n(|vm, a, _| f(vm, a, false))
            } else {
                n(|vm, a, _| f(vm, a, true))
            }
        }
        "split_at" => n(|vm, a, _| {
            let s = sv(&vm.arg(a, 0)?)?;
            let i = usz(&vm.arg(a, 1)?)?;
            if i > s.s.len() || !s.s.is_char_boundary(i) {
                return Err(Trap::panic("failed to slice string"));
            }
            Ok(Value::tuple(vec![Value::str(&s.s[..i]), Value::str(&s.s[i..])]))
        }),
        "matches" => n(|vm, a, _| {
            let s = sv(&vm.arg(a, 0)?)?;
            let p = pat_of(&vm.arg(a, 1)?)?;
            let ms = find_all(vm, &s.s, &p, usize::MAX)?;
            Ok(seq(ms.into_iter().map(|(st, l)| Value::str(&s.s[st..st + l])).collect()))
        }),
        "trim" => n(|vm, a, _| Ok(Value::str(sv(&vm.arg(a, 0)?)?.s.trim()))),
        "trim_start" => n(|vm, a, _| Ok(Value::str(sv(&vm.arg(a, 0)?)?.s.trim_start()))),
        "trim_end" => n(|vm, a, _| Ok(Value::str(sv(&vm.arg(a, 0)?)?.s.trim_end()))),
        "trim_matches" | "trim_start_matches" | "trim_end_matches" => {
            fn f(vm: &mut Vm, a: Args, start: bool, end: bool) -> VResult<Value> {
                let s = sv(&vm.arg(a, 0)?)?;
                let p = pat_of(&vm.arg(a, 1)?)?;
                let st = &s.s;
                let mut lo = 0;
                let mut hi = st.len();
                if start {
                    while lo < hi {
                        match match_at(vm, &st[..hi], lo, &p)? {
                            Some(l) if l > 0 => lo += l,
                            _ => break,
                        }
                    }
                }
                if end {
                    loop {
                        if hi <= lo {
                            break;
                        }
                        let found = match &p {
                            Pat::Str(t) if !t.is_empty() => {
                                if st[lo..hi].ends_with(t.as_str()) {
                                    Some(t.len())
                                } else {
                                    None
                                }
                            }
                            Pat::Str(_) => None,
                            _ => {
                                let c = st[lo..hi].chars().next_back().unwrap();
                                let k = hi - c.len_utf8();
                                match_at(vm, &st[..hi], k, &p)?
                            }
                        };
                        match found {
                            Some(l) if l > 0 => hi -= l,
                            _ => break,
                        }
                    }
                }
                Ok(Value::str(&st[lo..hi]))
            }
            match m {
                "trim_matches" => n(|vm, a, _| f(vm, a, true, true)),
                "trim_start_matches" => n(|vm, a, _| f(vm, a, true, false)),
                _ => n(|vm, a, _| f(vm, a, false, true)),
            }
        }
        "strip_prefix" => n(|vm, a, _| {
            let s = sv(&vm.arg(a, 0)?)?;
            let p = pat_of(&vm.arg(a, 1)?)?;
            Ok(match match_at(vm, &s.s, 0, &p)? {
                Some(l) => Value::some(Value::str(&s.s[l..])),
                None => Value::none(),
            })
        }),
        "strip_suffix" => n(|vm, a, _| {
            let s = sv(&vm.arg(a, 0)?)?;
            let p = pat_of(&vm.arg(a, 1)?)?;
            let r = match &p {
                Pat::Str(t) => s.s.strip_suffix(t.as_str()).map(|x| x.to_string()),
                _ => match s.s.chars().next_back() {
                    Some(c) => {
                        let k = s.s.len() - c.len_utf8();
                        if match_at(vm, &s.s, k, &p)?.is_some() {
                            Some(s.s[..k].to_string())
                        } else {
                            None
                        }
                    }
                    None => None,
                },
            };
            Ok(Value::opt(r.map(Value::str)))
        }),
        "starts_with" => n(|vm, a, _| {
            let s = sv(&vm.arg(a, 0)?)?;
            let p = pat_of(&vm.arg(a, 1)?)?;
            Ok(Value::Bool(match_at(vm, &s.s, 0, &p)?.is_some()))
        }),
        "ends_with" => n(|vm, a, _| {
            let s = sv(&vm.arg(a, 0)?)?;
            let p = pat_of(&vm.arg(a, 1)?)?;
            Ok(Value::Bool(match &p {
                Pat::Str(t) => s.s.ends_with(t.as_str()),
                _ => match s.s.chars().next_back() {
                    Some(c) => match_at(vm, &s.s, s.s.len() - c.len_utf8(), &p)?.is_some(),
                    None => false,
                },
            }))
        }),
        "contains" => n(|vm, a, _| {
            let s = sv(&vm.arg(a, 0)?)?;
            let p = pat_of(&vm.arg(a, 1)?)?;
            Ok(Value::Bool(!find_all(vm, &s.s, &p, 1)?.is_empty()))
        }),
        "find" => n(|vm, a, _| {
            let s = sv(&vm.arg(a, 0)?)?;
            let p = pat_of(&vm.arg(a, 1)?)?;
            Ok(Value::opt(find_all(vm, &s.s, &p, 1)?.first().map(|m| Value::Int(m.0 as i64))))
        }),
        "rfind" => n(|vm, a, _| {
            let s = sv(&vm.arg(a, 0)?)?;
            let p = pat_of(&vm.arg(a, 1)?)?;
            let r = match &p {
                Pat::Str(t) => s.s.rfind(t.as_str()),
                _ => find_all(vm, &s.s, &p, usize::MAX)?.last().map(|m| m.0),
            };
            Ok(Value::opt(r.map(|i| Value::Int(i as i64))))
        }),
        "replace" | "replacen" => {
            fn f(vm: &mut Vm, a: Args, limited: bool) -> VResult<Value> {
                let s = sv(&vm.arg(a, 0)?)?;
                let p = pat_of(&vm.arg(a, 1)?)?;
                let to = sv(&vm.arg(a, 2)?)?;
                let lim = if limited { usz(&vm.arg(a, 3)?)? } else { usize::MAX };
                let ms = find_all(vm, &s.s, &p, lim)?;
                let mut out = String::new();
                let mut last = 0;
                for (st, l) in ms {
                    out.push_str(&s.s[last..st]);
                    out.push_str(&to.s);
                    last = st + l;
                    if out.len() > 1 << 20 {
                        charge_mem(out.len() as u64)?;
                    }
                }
                out.push_str(&s.s[last..]);
                Ok(Value::str(out))
            }
            if m == "replace" {
                n(|vm, a, _| f(vm, a, false))
            } else {
                n(|vm, a, _| f(vm, a, true))
            }
        }
        "to_uppercase" => n(|vm, a, _| Ok(Value::str(sv(&vm.arg(a, 0)?)?.s.to_uppercase()))),
        "to_lowercase" => n(|vm, a, _| Ok(Value::str(sv(&vm.arg(a, 0)?)?.s.to_lowercase()))),
        "to_ascii_uppercase" => n(|vm, a, _| Ok(Value::str(sv(&vm.arg(a, 0)?)?.s.to_ascii_uppercase()))),
        "to_ascii_lowercase" => n(|vm, a, _| Ok(Value::str(sv(&vm.arg(a, 0)?)?.s.to_ascii_lowercase()))),
        "repeat" => n(|vm, a, _| {
            let s = sv(&vm.arg(a, 0)?)?;
            let k = usz(&vm.arg(a, 1)?)?;
            let total = (s.s.len() as u64).saturating_mul(k as u64);
            charge_mem(total)?;
            vm.charge(total / 16)?;
            Ok(Value::str(s.s.repeat(k)))
        }),
        "is_char_boundary" => n(|vm, a, _| Ok(Value::Bool(sv(&vm.arg(a, 0)?)?.s.is_char_boundary(usz(&vm.arg(a, 1)?)?)))),
        "eq_ignore_ascii_case" => n(|vm, a, _| Ok(Value::Bool(sv(&vm.arg(a, 0)?)?.s.eq_ignore_ascii_case(&sv(&vm.arg(a, 1)?)?.s)))),
        "get" => n(|vm, a, _| {
            let s = sv(&vm.arg(a, 0)?)?;
            let (lo, hi) = range_bounds(&vm.arg(a, 1)?, s.s.len())?;
            Ok(Value::opt(s.s.get(lo..hi).map(Value::str)))
        }),
        "parse" => n(|vm, a, x| {
            let s = sv(&vm.arg(a, 0)?)?;
            Ok(match vm.ty(x) {
                Ty::Int(t) => match int_parse(&s.s, *t) {
                    Ok(v) => Value::ok(Value::Int(v)),
                    Err(k) => Value::err(Value::Variant(k)),
                },
                Ty::Float(ft) => {
                    let r = if *ft == FloatTy::F32 { s.s.parse::<f32>().map(|v| v as f64) } else { s.s.parse::<f64>() };
                    match r {
                        Ok(v) => Value::ok(Value::Float(v)),
                        Err(_) => Value::err(Value::Variant(if s.s.is_empty() { 0 } else { 1 })),
                    }
                }
                _ => return Err(Trap::internal("unsupported parse target")),
            })
        }),
        _ => None,
    }
}

fn string_native(m: &str) -> Option<NativeFn> {
    match m {
        "push" => n(|vm, a, _| {
            let c = chr(&vm.arg(a, 1)?)?;
            // `s.push(c)` on a local String of this fiber: in place
            let local = match &vm.stack[a.base] {
                Value::Ref(p) if p.cell.is_none() && p.path.is_empty() && p.fiber == vm.current => Some(p.root),
                _ => None,
            };
            if let Some(root) = local {
                if let Some(Value::Str(h)) = vm.stack.get_mut(root) {
                    let hh = Rc::make_mut(h);
                    hh.s.push(c);
                    hh.recharge();
                    return Ok(Value::Unit);
                }
            }
            let r = vm.raw(a, 0);
            str_mut(vm, &r, |s| {
                s.push(c);
                Ok(())
            })?;
            Ok(Value::Unit)
        }),
        "push_str" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            let t = sv(&vm.arg(a, 1)?)?;
            vm.charge(t.s.len() as u64 / 16)?;
            charge_mem(t.s.len() as u64)?;
            str_mut(vm, &r, |s| {
                s.push_str(&t.s);
                Ok(())
            })?;
            Ok(Value::Unit)
        }),
        "pop" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            Ok(Value::opt(str_mut(vm, &r, |s| Ok(s.pop()))?.map(Value::Char)))
        }),
        "insert" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            let i = usz(&vm.arg(a, 1)?)?;
            let c = chr(&vm.arg(a, 2)?)?;
            str_mut(vm, &r, |s| {
                if !s.is_char_boundary(i) {
                    return Err(Trap::panic("assertion failed: self.is_char_boundary(idx)"));
                }
                s.insert(i, c);
                Ok(())
            })?;
            Ok(Value::Unit)
        }),
        "insert_str" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            let i = usz(&vm.arg(a, 1)?)?;
            let t = sv(&vm.arg(a, 2)?)?;
            str_mut(vm, &r, |s| {
                if !s.is_char_boundary(i) {
                    return Err(Trap::panic("assertion failed: self.is_char_boundary(idx)"));
                }
                s.insert_str(i, &t.s);
                Ok(())
            })?;
            Ok(Value::Unit)
        }),
        "remove" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            let i = usz(&vm.arg(a, 1)?)?;
            let c = str_mut(vm, &r, |s| {
                if i >= s.len() || !s.is_char_boundary(i) {
                    return Err(Trap::panic("cannot remove a char from the end of a string"));
                }
                Ok(s.remove(i))
            })?;
            Ok(Value::Char(c))
        }),
        "clear" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            str_mut(vm, &r, |s| {
                s.clear();
                Ok(())
            })?;
            Ok(Value::Unit)
        }),
        "truncate" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            let k = usz(&vm.arg(a, 1)?)?;
            str_mut(vm, &r, |s| {
                if k < s.len() {
                    if !s.is_char_boundary(k) {
                        return Err(Trap::panic("assertion failed: self.is_char_boundary(new_len)"));
                    }
                    s.truncate(k);
                }
                Ok(())
            })?;
            Ok(Value::Unit)
        }),
        "as_str" => n(|vm, a, _| vm.arg(a, 0)),
        "capacity" => n(|vm, a, _| Ok(Value::Int(sv(&vm.arg(a, 0)?)?.s.capacity() as i64))),
        "reserve" | "shrink_to_fit" => n(|_, _, _| Ok(Value::Unit)),
        "retain" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            let s = sv(&vm.arg(a, 0)?)?;
            let f = vm.arg(a, 1)?;
            let mut out = String::new();
            for c in s.s.chars() {
                let keep = vm.call_value(&f, &[Value::Char(c)])?;
                if vm.truthy(&keep)? {
                    out.push(c);
                }
            }
            str_mut(vm, &r, |s| {
                *s = out;
                Ok(())
            })?;
            Ok(Value::Unit)
        }),
        "into_bytes" => n(|vm, a, _| Ok(Value::vec(sv(&vm.arg(a, 0)?)?.s.bytes().map(|b| Value::Int(b as i64)).collect()))),
        "split_off" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            let i = usz(&vm.arg(a, 1)?)?;
            let t = str_mut(vm, &r, |s| {
                if i > s.len() || !s.is_char_boundary(i) {
                    return Err(Trap::panic("assertion failed: self.is_char_boundary(at)"));
                }
                Ok(s.split_off(i))
            })?;
            Ok(Value::str(t))
        }),
        "drain" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            let rng = vm.arg(a, 1)?;
            let s = sv(&vm.arg(a, 0)?)?;
            let (lo, hi) = range_bounds(&rng, s.s.len())?;
            check_str_range(&s.s, lo, hi)?;
            let removed: String = s.s[lo..hi].to_string();
            str_mut(vm, &r, |s| {
                s.replace_range(lo..hi, "");
                Ok(())
            })?;
            Ok(seq(removed.chars().map(Value::Char).collect()))
        }),
        _ => None,
    }
}

fn slice_native(m: &str) -> Option<NativeFn> {
    match m {
        "len" => n(|vm, a, _| Ok(Value::Int(vv(&vm.arg(a, 0)?)?.v.len() as i64))),
        "is_empty" => n(|vm, a, _| Ok(Value::Bool(vv(&vm.arg(a, 0)?)?.v.is_empty()))),
        "iter" | "into_iter" => n(|vm, a, _| {
            let v = vv(&vm.arg(a, 0)?)?;
            let l = v.v.len();
            Ok(iter_value(IterObj::Seq { items: v, front: 0, back: l }))
        }),
        "iter_mut" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            let p = place_of(&r)?;
            let l = vv(&vm.deref(&r)?)?.v.len();
            Ok(iter_value(IterObj::SeqMut { place: p, front: 0, back: l }))
        }),
        "first" => n(|vm, a, _| Ok(Value::opt(vv(&vm.arg(a, 0)?)?.v.first().cloned()))),
        "last" => n(|vm, a, _| Ok(Value::opt(vv(&vm.arg(a, 0)?)?.v.last().cloned()))),
        "get" => n(|vm, a, _| {
            let v = vv(&vm.arg(a, 0)?)?;
            match vm.arg(a, 1)? {
                Value::Int(i) => Ok(Value::opt(v.v.get(i as u64 as usize).cloned())),
                r => {
                    let (lo, hi) = range_bounds(&r, v.v.len())?;
                    if lo <= hi && hi <= v.v.len() {
                        Ok(Value::some(Value::vec(v.v[lo..hi].to_vec())))
                    } else {
                        Ok(Value::none())
                    }
                }
            }
        }),
        "first_mut" | "last_mut" | "get_mut" => {
            fn f(vm: &mut Vm, a: Args, which: u8) -> VResult<Value> {
                let r = vm.raw(a, 0);
                let p = place_of(&r)?;
                let l = vv(&vm.deref(&r)?)?.v.len();
                let idx = match which {
                    0 => 0,
                    1 => l.wrapping_sub(1),
                    _ => usz(&vm.arg(a, 1)?)?,
                };
                if idx >= l {
                    return Ok(Value::none());
                }
                Ok(Value::some(sub_ref(&p, PathElem::Index(idx))))
            }
            match m {
                "first_mut" => n(|vm, a, _| f(vm, a, 0)),
                "last_mut" => n(|vm, a, _| f(vm, a, 1)),
                _ => n(|vm, a, _| f(vm, a, 2)),
            }
        }
        "contains" => n(|vm, a, _| {
            let v = vv(&vm.arg(a, 0)?)?;
            let x = vm.arg(a, 1)?;
            vm.charge(v.v.len() as u64 / 4)?;
            Ok(Value::Bool(v.v.contains(&x)))
        }),
        "starts_with" => n(|vm, a, _| {
            let v = vv(&vm.arg(a, 0)?)?;
            let w = vv(&vm.arg(a, 1)?)?;
            Ok(Value::Bool(v.v.starts_with(&w.v)))
        }),
        "ends_with" => n(|vm, a, _| {
            let v = vv(&vm.arg(a, 0)?)?;
            let w = vv(&vm.arg(a, 1)?)?;
            Ok(Value::Bool(v.v.ends_with(&w.v)))
        }),
        "sort" | "sort_unstable" => n(|vm, a, x| {
            let r = vm.raw(a, 0);
            let mut items = vv(&vm.deref(&r)?)?.v.clone();
            let ord = vm.elem_ord(x);
            let unsigned = matches!(ord.as_deref(), Some(crate::ord::OrdDesc::Unsigned));
            let ints: Option<Vec<i64>> = items
                .iter()
                .map(|v| match v {
                    Value::Int(i) => Some(*i),
                    _ => None,
                })
                .collect();
            let sorted = if let Some(mut ks) = ints.filter(|_| ord.is_none() || unsigned) {
                // integers: sort the numbers themselves (equal ones are identical);
                // u64/usize are stored as their bits, so compare them unsigned
                let n = ks.len() as u64;
                vm.charge(n * (64 - n.leading_zeros() as u64 + 1))?;
                if unsigned {
                    ks.sort_unstable_by_key(|k| *k as u64);
                } else {
                    ks.sort_unstable();
                }
                ks.into_iter().map(Value::Int).collect()
            } else if ord.is_none() && items.iter().all(|v| matches!(v, Value::Int(_) | Value::Str(_) | Value::Char(_) | Value::Bool(_))) {
                // total order on these: the host's stable sort is safe and fast
                let n = items.len() as u64;
                vm.charge(n * (64 - n.leading_zeros() as u64 + 1))?;
                items.sort();
                items
            } else {
                merge_sort(vm, items, &mut |_, x, y| Ok(cmp_total(ord.as_deref(), x, y)))?
            };
            vec_mut(vm, &r, |v| {
                *v = sorted;
                Ok(())
            })?;
            Ok(Value::Unit)
        }),
        "sort_by" | "sort_unstable_by" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            let f = vm.arg(a, 1)?;
            let items = vv(&vm.deref(&r)?)?.v.clone();
            let sorted = merge_sort(vm, items, &mut |vm, x, y| {
                let o = vm.call_value(&f, &[x.clone(), y.clone()])?;
                ord_of(&vm.deref(&o)?)
            })?;
            vec_mut(vm, &r, |v| {
                *v = sorted;
                Ok(())
            })?;
            Ok(Value::Unit)
        }),
        "sort_by_key" | "sort_unstable_by_key" | "sort_by_cached_key" => n(|vm, a, x| {
            let r = vm.raw(a, 0);
            let f = vm.arg(a, 1)?;
            let items = vv(&vm.deref(&r)?)?.v.clone();
            let mut keyed: Vec<(Value, Value)> = Vec::with_capacity(items.len());
            for it in items {
                let k = vm.call_value(&f, std::slice::from_ref(&it))?;
                keyed.push((vm.deref(&k)?, it));
            }
            let ord = vm.ord_of(x);
            let unsigned = matches!(ord.as_deref(), Some(crate::ord::OrdDesc::Unsigned));
            let simple = (ord.is_none() || unsigned)
                && keyed.iter().all(|t| matches!(t.0, Value::Int(_) | Value::Str(_) | Value::Char(_) | Value::Bool(_)));
            let out: Vec<Value> = if simple {
                let n = keyed.len() as u64;
                vm.charge(n * (64 - n.leading_zeros() as u64 + 1))?;
                if unsigned {
                    keyed.sort_by(|x, y| cmp_total(ord.as_deref(), &x.0, &y.0));
                } else {
                    keyed.sort_by(|x, y| x.0.cmp(&y.0));
                }
                keyed.into_iter().map(|t| t.1).collect()
            } else {
                let keyed: Vec<Value> = keyed.into_iter().map(|(k, v)| Value::tuple(vec![k, v])).collect();
                let sorted =
                    merge_sort(vm, keyed, &mut |_, x, y| Ok(cmp_total(ord.as_deref(), &x.fields().unwrap()[0], &y.fields().unwrap()[0])))?;
                sorted.into_iter().map(|t| t.fields().unwrap()[1].clone()).collect()
            };
            vec_mut(vm, &r, |v| {
                *v = out;
                Ok(())
            })?;
            Ok(Value::Unit)
        }),
        "is_sorted" => n(|vm, a, x| {
            let v = vv(&vm.arg(a, 0)?)?;
            let ord = vm.elem_ord(x);
            Ok(Value::Bool(v.v.windows(2).all(|w| cmp_total(ord.as_deref(), &w[0], &w[1]) != Ordering::Greater)))
        }),
        "reverse" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            vec_mut(vm, &r, |v| {
                v.reverse();
                Ok(())
            })?;
            Ok(Value::Unit)
        }),
        "swap" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            let i = usz(&vm.arg(a, 1)?)?;
            let j = usz(&vm.arg(a, 2)?)?;
            vec_mut(vm, &r, |v| {
                let l = v.len();
                for k in [i, j] {
                    if k >= l {
                        return Err(Trap::panic(format!("index out of bounds: the len is {} but the index is {}", l, k)));
                    }
                }
                v.swap(i, j);
                Ok(())
            })?;
            Ok(Value::Unit)
        }),
        "fill" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            let x = vm.arg(a, 1)?;
            vec_mut(vm, &r, |v| {
                for e in v.iter_mut() {
                    *e = x.clone();
                }
                Ok(())
            })?;
            Ok(Value::Unit)
        }),
        "rotate_left" | "rotate_right" => {
            fn f(vm: &mut Vm, a: Args, left: bool) -> VResult<Value> {
                let r = vm.raw(a, 0);
                let k = usz(&vm.arg(a, 1)?)?;
                vec_mut(vm, &r, |v| {
                    if k > v.len() {
                        return Err(Trap::panic("assertion failed: mid <= self.len()"));
                    }
                    if left {
                        v.rotate_left(k)
                    } else {
                        v.rotate_right(k)
                    }
                    Ok(())
                })?;
                Ok(Value::Unit)
            }
            if m == "rotate_left" {
                n(|vm, a, _| f(vm, a, true))
            } else {
                n(|vm, a, _| f(vm, a, false))
            }
        }
        "binary_search" => n(|vm, a, t| {
            let v = vv(&vm.arg(a, 0)?)?;
            let x = vm.arg(a, 1)?;
            let ord = vm.elem_ord(t);
            Ok(match v.v.binary_search_by(|e| cmp_total(ord.as_deref(), e, &x)) {
                Ok(i) => Value::ok(Value::Int(i as i64)),
                Err(i) => Value::err(Value::Int(i as i64)),
            })
        }),
        "to_vec" | "into_vec" => n(|vm, a, _| vm.arg(a, 0)),
        "windows" | "chunks" | "chunks_exact" => {
            fn f(vm: &mut Vm, a: Args, mode: u8) -> VResult<Value> {
                let v = vv(&vm.arg(a, 0)?)?;
                let k = usz(&vm.arg(a, 1)?)?;
                if k == 0 {
                    return Err(Trap::panic(if mode == 0 { "window size must be non-zero" } else { "chunk size must be non-zero" }));
                }
                vm.charge(v.v.len() as u64)?;
                let parts: Vec<Value> = match mode {
                    0 => v.v.windows(k).map(|w| Value::vec(w.to_vec())).collect(),
                    1 => v.v.chunks(k).map(|w| Value::vec(w.to_vec())).collect(),
                    _ => v.v.chunks_exact(k).map(|w| Value::vec(w.to_vec())).collect(),
                };
                Ok(seq(parts))
            }
            match m {
                "windows" => n(|vm, a, _| f(vm, a, 0)),
                "chunks" => n(|vm, a, _| f(vm, a, 1)),
                _ => n(|vm, a, _| f(vm, a, 2)),
            }
        }
        "split_at" => n(|vm, a, _| {
            let v = vv(&vm.arg(a, 0)?)?;
            let i = usz(&vm.arg(a, 1)?)?;
            if i > v.v.len() {
                return Err(Trap::panic("mid > len"));
            }
            Ok(Value::tuple(vec![Value::vec(v.v[..i].to_vec()), Value::vec(v.v[i..].to_vec())]))
        }),
        "split_first" => n(|vm, a, _| {
            let v = vv(&vm.arg(a, 0)?)?;
            Ok(match v.v.split_first() {
                Some((x, rest)) => Value::some(Value::tuple(vec![x.clone(), Value::vec(rest.to_vec())])),
                None => Value::none(),
            })
        }),
        "split_last" => n(|vm, a, _| {
            let v = vv(&vm.arg(a, 0)?)?;
            Ok(match v.v.split_last() {
                Some((x, rest)) => Value::some(Value::tuple(vec![x.clone(), Value::vec(rest.to_vec())])),
                None => Value::none(),
            })
        }),
        "repeat" => n(|vm, a, _| {
            let v = vv(&vm.arg(a, 0)?)?;
            let k = usz(&vm.arg(a, 1)?)?;
            charge_mem((v.v.len() as u64).saturating_mul(k as u64).saturating_mul(SLOT as u64))?;
            let mut out = Vec::with_capacity(v.v.len() * k);
            for _ in 0..k {
                out.extend(v.v.iter().cloned());
            }
            Ok(Value::vec(out))
        }),
        "copy_from_slice" | "clone_from_slice" => {
            fn f(vm: &mut Vm, a: Args, mismatch: fn(usize, usize) -> String) -> VResult<Value> {
                let r = vm.raw(a, 0);
                let src = vv(&vm.arg(a, 1)?)?;
                vm.charge(src.v.len() as u64 / 8)?;
                vec_mut(vm, &r, |v| {
                    if v.len() != src.v.len() {
                        return Err(Trap::panic(mismatch(src.v.len(), v.len())));
                    }
                    v.clone_from_slice(&src.v);
                    Ok(())
                })?;
                Ok(Value::Unit)
            }
            if m == "copy_from_slice" {
                n(|vm, a, _| {
                    f(vm, a, |src, dst| {
                        format!("copy_from_slice: source slice length ({src}) does not match destination slice length ({dst})")
                    })
                })
            } else {
                n(|vm, a, _| f(vm, a, |_, _| "destination and source slices have different lengths".to_string()))
            }
        }
        "copy_within" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            let range = vm.arg(a, 1)?;
            let dest = usz(&vm.arg(a, 2)?)?;
            let len = vm.vec_len(&place_of(&r)?)?;
            let (lo, hi) = range_bounds(&range, len)?;
            check_slice_range(lo, hi, len)?;
            if dest > len - (hi - lo) {
                return Err(Trap::panic("dest is out of bounds"));
            }
            vm.charge((hi - lo) as u64 / 8)?;
            vec_mut(vm, &r, |v| {
                let moved = v[lo..hi].to_vec();
                v[dest..dest + moved.len()].clone_from_slice(&moved);
                Ok(())
            })?;
            Ok(Value::Unit)
        }),
        "swap_with_slice" => n(|vm, a, _| {
            let (r, other) = (vm.raw(a, 0), vm.raw(a, 1));
            let theirs = vv(&vm.deref(&other)?)?;
            vm.charge(theirs.v.len() as u64 / 4)?;
            let ours = vec_mut(vm, &r, |v| {
                if v.len() != theirs.v.len() {
                    return Err(Trap::panic("destination and source slices have different lengths"));
                }
                Ok(std::mem::replace(v, theirs.v.clone()))
            })?;
            vec_mut(vm, &other, |v| {
                *v = ours;
                Ok(())
            })?;
            Ok(Value::Unit)
        }),
        "as_mut_slice" => n(|vm, a, _| Ok(vm.raw(a, 0))),
        "split_at_mut" => n(|vm, a, _| {
            let place = place_of(&vm.raw(a, 0))?;
            let mid = usz(&vm.arg(a, 1)?)?;
            let len = vm.vec_len(&place)?;
            if mid > len {
                return Err(Trap::panic("mid > len"));
            }
            Ok(Value::tuple(vec![sub_ref(&place, PathElem::Slice(0, mid)), sub_ref(&place, PathElem::Slice(mid, len))]))
        }),
        "split_first_mut" | "split_last_mut" => {
            fn f(vm: &mut Vm, a: Args, last: bool) -> VResult<Value> {
                let place = place_of(&vm.raw(a, 0))?;
                let len = vm.vec_len(&place)?;
                if len == 0 {
                    return Ok(Value::none());
                }
                let (one, rest) = if last { (len - 1, (0, len - 1)) } else { (0, (1, len)) };
                Ok(Value::some(Value::tuple(vec![sub_ref(&place, PathElem::Index(one)), sub_ref(&place, PathElem::Slice(rest.0, rest.1))])))
            }
            if m == "split_last_mut" {
                n(|vm, a, _| f(vm, a, true))
            } else {
                n(|vm, a, _| f(vm, a, false))
            }
        }
        "chunks_mut" | "chunks_exact_mut" => {
            fn f(vm: &mut Vm, a: Args, exact: bool) -> VResult<Value> {
                let place = place_of(&vm.raw(a, 0))?;
                let size = usz(&vm.arg(a, 1)?)?;
                if size == 0 {
                    return Err(Trap::panic("chunk size must be non-zero"));
                }
                let len = vm.vec_len(&place)?;
                let count = if exact { len / size } else { len.div_ceil(size) };
                vm.charge(count as u64)?;
                charge_mem((count as u64).saturating_mul(4 * SLOT as u64))?;
                let chunk = |i: usize| sub_ref(&place, PathElem::Slice(i * size, len.min((i + 1) * size)));
                Ok(seq((0..count).map(chunk).collect()))
            }
            if m == "chunks_exact_mut" {
                n(|vm, a, _| f(vm, a, true))
            } else {
                n(|vm, a, _| f(vm, a, false))
            }
        }
        "join" => n(|vm, a, _| {
            let v = vv(&vm.arg(a, 0)?)?;
            let sep = sv(&vm.arg(a, 1)?)?;
            let mut out = String::new();
            for (i, x) in v.v.iter().enumerate() {
                if i > 0 {
                    out.push_str(&sep.s);
                }
                out.push_str(&sv(&vm.deref(x)?)?.s);
            }
            vm.charge(out.len() as u64 / 16)?;
            Ok(Value::str(out))
        }),
        "concat" => n(|vm, a, _| {
            let v = vv(&vm.arg(a, 0)?)?;
            let mut out = String::new();
            for x in v.v.iter() {
                out.push_str(&sv(&vm.deref(x)?)?.s);
            }
            Ok(Value::str(out))
        }),
        "join_vec" | "concat_vec" => n(|vm, a, _| {
            let v = vv(&vm.arg(a, 0)?)?;
            let sep = if a.n > 1 { Some(vm.arg(a, 1)?) } else { None };
            let mut out = Vec::new();
            for (i, x) in v.v.iter().enumerate() {
                if i > 0 {
                    match &sep {
                        Some(Value::Vec(s)) => out.extend(s.v.iter().cloned()),
                        Some(s) => out.push(s.clone()),
                        None => {}
                    }
                }
                out.extend(vv(&vm.deref(x)?)?.v.iter().cloned());
            }
            Ok(Value::vec(out))
        }),
        _ => None,
    }
}

fn vec_native(m: &str) -> Option<NativeFn> {
    match m {
        "push" | "push_back" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            let x = vm.arg(a, 1)?;
            vec_mut(vm, &r, |v| {
                if v.len() == v.capacity() && !mem_fits(((v.len().max(4)) * SLOT) as u64) {
                    return Err(Trap { kind: TrapKind::Memory, pos: None });
                }
                v.push(x);
                Ok(())
            })?;
            Ok(Value::Unit)
        }),
        "push_front" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            let x = vm.arg(a, 1)?;
            vec_mut(vm, &r, |v| {
                v.insert(0, x);
                Ok(())
            })?;
            Ok(Value::Unit)
        }),
        "pop" | "pop_back" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            Ok(Value::opt(vec_mut(vm, &r, |v| Ok(v.pop()))?))
        }),
        "pop_front" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            Ok(Value::opt(vec_mut(vm, &r, |v| Ok(if v.is_empty() { None } else { Some(v.remove(0)) }))?))
        }),
        "front" => n(|vm, a, _| Ok(Value::opt(vv(&vm.arg(a, 0)?)?.v.first().cloned()))),
        "back" => n(|vm, a, _| Ok(Value::opt(vv(&vm.arg(a, 0)?)?.v.last().cloned()))),
        "front_mut" | "back_mut" => {
            fn f(vm: &mut Vm, a: Args, back: bool) -> VResult<Value> {
                let r = vm.raw(a, 0);
                let p = place_of(&r)?;
                let l = vv(&vm.deref(&r)?)?.v.len();
                if l == 0 {
                    return Ok(Value::none());
                }
                Ok(Value::some(sub_ref(&p, PathElem::Index(if back { l - 1 } else { 0 }))))
            }
            if m == "front_mut" {
                n(|vm, a, _| f(vm, a, false))
            } else {
                n(|vm, a, _| f(vm, a, true))
            }
        }
        "insert" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            let i = usz(&vm.arg(a, 1)?)?;
            let x = vm.arg(a, 2)?;
            vec_mut(vm, &r, |v| {
                if i > v.len() {
                    return Err(Trap::panic(format!("insertion index (is {}) should be <= len (is {})", i, v.len())));
                }
                v.insert(i, x);
                Ok(())
            })?;
            Ok(Value::Unit)
        }),
        "remove" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            let i = usz(&vm.arg(a, 1)?)?;
            let is_deque = false;
            let _ = is_deque;
            vec_mut(vm, &r, |v| {
                if i >= v.len() {
                    return Err(Trap::panic(format!("removal index (is {}) should be < len (is {})", i, v.len())));
                }
                Ok(v.remove(i))
            })
        }),
        "swap_remove" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            let i = usz(&vm.arg(a, 1)?)?;
            vec_mut(vm, &r, |v| {
                if i >= v.len() {
                    return Err(Trap::panic(format!("swap_remove index (is {}) should be < len (is {})", i, v.len())));
                }
                Ok(v.swap_remove(i))
            })
        }),
        "clear" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            vec_mut(vm, &r, |v| {
                v.clear();
                Ok(())
            })?;
            Ok(Value::Unit)
        }),
        "truncate" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            let k = usz(&vm.arg(a, 1)?)?;
            vec_mut(vm, &r, |v| {
                v.truncate(k);
                Ok(())
            })?;
            Ok(Value::Unit)
        }),
        "extend_from_slice" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            let s = vv(&vm.arg(a, 1)?)?;
            charge_mem((s.v.len() * SLOT) as u64)?;
            vec_mut(vm, &r, |v| {
                v.extend(s.v.iter().cloned());
                Ok(())
            })?;
            Ok(Value::Unit)
        }),
        "append" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            let o = vm.raw(a, 1);
            let items = vec_mut(vm, &o, |v| Ok(std::mem::take(v)))?;
            vec_mut(vm, &r, |v| {
                v.extend(items);
                Ok(())
            })?;
            Ok(Value::Unit)
        }),
        "dedup" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            vec_mut(vm, &r, |v| {
                v.dedup();
                Ok(())
            })?;
            Ok(Value::Unit)
        }),
        "dedup_by_key" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            let f = vm.arg(a, 1)?;
            let items = vv(&vm.deref(&r)?)?.v.clone();
            let mut out: Vec<Value> = Vec::new();
            let mut last_key: Option<Value> = None;
            for it in items {
                let k = vm.call_value(&f, std::slice::from_ref(&it))?;
                let k = vm.deref(&k)?;
                if last_key.as_ref() != Some(&k) {
                    out.push(it);
                }
                last_key = Some(k);
            }
            vec_mut(vm, &r, |v| {
                *v = out;
                Ok(())
            })?;
            Ok(Value::Unit)
        }),
        "retain" | "retain_mut" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            let f = vm.arg(a, 1)?;
            let p = place_of(&r)?;
            let len = vv(&vm.deref(&r)?)?.v.len();
            let mut keep = Vec::with_capacity(len);
            for i in 0..len {
                let er = sub_ref(&p, PathElem::Index(i));
                let k = vm.call_value(&f, &[er])?;
                keep.push(vm.truthy(&k)?);
            }
            vec_mut(vm, &r, |v| {
                let mut i = 0;
                v.retain(|_| {
                    let k = keep.get(i).cloned().unwrap_or(true);
                    i += 1;
                    k
                });
                Ok(())
            })?;
            Ok(Value::Unit)
        }),
        "resize" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            let k = usz(&vm.arg(a, 1)?)?;
            let x = vm.arg(a, 2)?;
            charge_mem((k as u64).saturating_mul(SLOT as u64))?;
            vm.charge(k as u64 / 8)?;
            vec_mut(vm, &r, |v| {
                v.resize(k, x);
                Ok(())
            })?;
            Ok(Value::Unit)
        }),
        "capacity" => n(|vm, a, _| Ok(Value::Int(vv(&vm.arg(a, 0)?)?.v.capacity() as i64))),
        "reserve" | "shrink_to_fit" => n(|_, _, _| Ok(Value::Unit)),
        "split_off" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            let i = usz(&vm.arg(a, 1)?)?;
            let t = vec_mut(vm, &r, |v| {
                if i > v.len() {
                    return Err(Trap::panic(format!("`at` split index (is {}) should be <= len (is {})", i, v.len())));
                }
                Ok(v.split_off(i))
            })?;
            Ok(Value::vec(t))
        }),
        "drain" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            let rng = vm.arg(a, 1)?;
            let len = vv(&vm.deref(&r)?)?.v.len();
            let (lo, hi) = range_bounds(&rng, len)?;
            check_slice_range(lo, hi, len)?;
            let removed = vec_mut(vm, &r, |v| Ok(v.drain(lo..hi).collect::<Vec<_>>()))?;
            Ok(seq(removed))
        }),
        "make_contiguous" => n(|vm, a, _| Ok(vm.raw(a, 0))),
        "from_elem" => n(|vm, a, _| {
            let x = vm.arg(a, 0)?;
            let k = usz(&vm.arg(a, 1)?)?;
            charge_mem((k as u64).saturating_mul(SLOT as u64))?;
            vm.charge(k as u64 / 8)?;
            Ok(Value::vec(vec![x; k]))
        }),
        _ => None,
    }
}

fn map_native(m: &str) -> Option<NativeFn> {
    match m {
        "insert" => n(|vm, a, x| {
            let r = vm.raw(a, 0);
            let k = vm.arg(a, 1)?;
            let v = vm.arg(a, 2)?;
            let old = map_mut(vm, &r, x, |m| Ok(m.insert(k, v)))?;
            Ok(Value::opt(old))
        }),
        "get" => n(|vm, a, _| {
            let m = vm.arg(a, 0)?;
            let k = vm.arg(a, 1)?;
            Ok(Value::opt(map_get(&m, &k)?))
        }),
        "get_key_value" => n(|vm, a, _| {
            let m = vm.arg(a, 0)?;
            let k = vm.arg(a, 1)?;
            Ok(Value::opt(map_get(&m, &k)?.map(|v| Value::tuple(vec![k.clone(), v]))))
        }),
        "get_mut" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            let k = vm.arg(a, 1)?;
            let m = vm.deref(&r)?;
            let el = match &m {
                Value::Map(h) => match h.index.get(&k) {
                    Some(&i) => PathElem::Index(i),
                    None => return Ok(Value::none()),
                },
                _ => {
                    if map_get(&m, &k)?.is_none() {
                        return Ok(Value::none());
                    }
                    PathElem::Key(k)
                }
            };
            Ok(Value::some(sub_ref(&place_of(&r)?, el)))
        }),
        "contains_key" => n(|vm, a, _| {
            let m = vm.arg(a, 0)?;
            let k = vm.arg(a, 1)?;
            Ok(Value::Bool(map_get(&m, &k)?.is_some()))
        }),
        "remove" => n(|vm, a, x| {
            let r = vm.raw(a, 0);
            let k = vm.arg(a, 1)?;
            Ok(Value::opt(map_mut(vm, &r, x, |m| Ok(m.remove(&k)))?.map(|e| e.1)))
        }),
        "remove_entry" => n(|vm, a, x| {
            let r = vm.raw(a, 0);
            let k = vm.arg(a, 1)?;
            Ok(Value::opt(map_mut(vm, &r, x, |m| Ok(m.remove(&k)))?.map(|e| Value::tuple(vec![e.0, e.1]))))
        }),
        "entry" => n(|vm, a, x| {
            let r = vm.raw(a, 0);
            let k = vm.arg(a, 1)?;
            if let (Value::BMap(b), Some(_)) = (vm.deref(&r)?, vm.key_ord(x)) {
                if b.ord.is_none() {
                    // the entry inserts later without the map's type: set the key order now
                    map_mut(vm, &r, x, |_| Ok(()))?;
                }
            }
            Ok(Value::tuple(vec![r, k]))
        }),
        "len" => n(|vm, a, _| Ok(Value::Int(map_len(&vm.arg(a, 0)?)? as i64))),
        "is_empty" => n(|vm, a, _| Ok(Value::Bool(map_len(&vm.arg(a, 0)?)? == 0))),
        "capacity" => n(|vm, a, _| Ok(Value::Int(map_len(&vm.arg(a, 0)?)? as i64))),
        "reserve" => n(|_, _, _| Ok(Value::Unit)),
        "keys" | "into_keys" => n(|vm, a, _| {
            let p = map_pairs(&vm.arg(a, 0)?)?;
            vm.charge(p.len() as u64)?;
            Ok(seq(p.into_iter().map(|e| e.0).collect()))
        }),
        "values" | "into_values" => n(|vm, a, _| {
            let p = map_pairs(&vm.arg(a, 0)?)?;
            vm.charge(p.len() as u64)?;
            Ok(seq(p.into_iter().map(|e| e.1).collect()))
        }),
        "iter" | "into_iter" => n(|vm, a, _| {
            let p = map_pairs(&vm.arg(a, 0)?)?;
            vm.charge(p.len() as u64)?;
            Ok(seq(p.into_iter().map(|e| Value::tuple(vec![e.0, e.1])).collect()))
        }),
        "values_mut" | "iter_mut" => {
            fn f(vm: &mut Vm, a: Args, pairs: bool) -> VResult<Value> {
                let r = vm.raw(a, 0);
                let p = place_of(&r)?;
                let keys: Vec<Value> = map_pairs(&vm.deref(&r)?)?.into_iter().map(|e| e.0).collect();
                let l = keys.len();
                Ok(iter_value(IterObj::MapMut { place: p, keys, front: 0, back: l, pairs }))
            }
            if m == "values_mut" {
                n(|vm, a, _| f(vm, a, false))
            } else {
                n(|vm, a, _| f(vm, a, true))
            }
        }
        "clear" => n(|vm, a, x| {
            let r = vm.raw(a, 0);
            map_mut(vm, &r, x, |m| {
                m.clear();
                Ok(())
            })?;
            Ok(Value::Unit)
        }),
        "retain" => n(|vm, a, x| {
            let r = vm.raw(a, 0);
            let f = vm.arg(a, 1)?;
            let p = place_of(&r)?;
            let keys: Vec<Value> = map_pairs(&vm.deref(&r)?)?.into_iter().map(|e| e.0).collect();
            let mut drop_keys = Vec::new();
            for k in keys {
                let vr = sub_ref(&p, PathElem::Key(k.clone()));
                let keep = vm.call_value(&f, &[k.clone(), vr])?;
                if !vm.truthy(&keep)? {
                    drop_keys.push(k);
                }
            }
            map_mut(vm, &r, x, |m| {
                for k in &drop_keys {
                    m.remove(k);
                }
                Ok(())
            })?;
            Ok(Value::Unit)
        }),
        "first_key_value" | "last_key_value" | "pop_first" | "pop_last" => {
            fn f(vm: &mut Vm, a: Args, last: bool, pop: bool) -> VResult<Value> {
                let r = vm.raw(a, 0);
                let m = vm.deref(&r)?;
                let e = match &m {
                    Value::BMap(b) => {
                        if last {
                            b.iter().next_back()
                        } else {
                            b.iter().next()
                        }
                    }
                    .map(|(k, v)| (k.clone(), v.clone())),
                    v => return Err(type_err("BTreeMap", v)),
                };
                if pop {
                    if let Some((k, _)) = &e {
                        let k = k.clone();
                        map_mut(vm, &r, u32::MAX, |m| Ok(m.remove(&k)))?;
                    }
                }
                Ok(Value::opt(e.map(|(k, v)| Value::tuple(vec![k, v]))))
            }
            match m {
                "first_key_value" => n(|vm, a, _| f(vm, a, false, false)),
                "last_key_value" => n(|vm, a, _| f(vm, a, true, false)),
                "pop_first" => n(|vm, a, _| f(vm, a, false, true)),
                _ => n(|vm, a, _| f(vm, a, true, true)),
            }
        }
        "range" => n(|vm, a, _| {
            let m = vm.arg(a, 0)?;
            let r = vm.arg(a, 1)?;
            let f = r.fields().ok_or_else(|| type_err("range", &r))?.to_vec();
            let incl = f[2] == Value::Bool(true);
            let set = is_set(&m);
            let mut out = Vec::new();
            if let Value::BMap(b) = &m {
                let d = b.ord.as_deref();
                for (k, v) in b.iter() {
                    let lo_ok = f[0] == Value::Unit || cmp_total(d, k, &f[0]) != Ordering::Less;
                    let hi_ok = f[1] == Value::Unit
                        || if incl { cmp_total(d, k, &f[1]) != Ordering::Greater } else { cmp_total(d, k, &f[1]) == Ordering::Less };
                    if lo_ok && hi_ok {
                        out.push(if set { k.clone() } else { Value::tuple(vec![k.clone(), v.clone()]) });
                    }
                }
            }
            Ok(seq(out))
        }),
        _ => None,
    }
}

fn set_keys(v: &Value) -> VResult<Vec<Value>> {
    Ok(map_pairs(v)?.into_iter().map(|e| e.0).collect())
}

fn set_native(m: &str) -> Option<NativeFn> {
    match m {
        "insert" => n(|vm, a, x| {
            let r = vm.raw(a, 0);
            let k = vm.arg(a, 1)?;
            let added = map_mut(vm, &r, x, |m| {
                if m.contains(&k) {
                    Ok(false)
                } else {
                    m.insert(k, Value::Unit);
                    Ok(true)
                }
            })?;
            Ok(Value::Bool(added))
        }),
        "contains" => n(|vm, a, _| {
            let m = vm.arg(a, 0)?;
            let k = vm.arg(a, 1)?;
            Ok(Value::Bool(map_get(&m, &k)?.is_some()))
        }),
        "get" => n(|vm, a, _| {
            let m = vm.arg(a, 0)?;
            let k = vm.arg(a, 1)?;
            Ok(Value::opt(map_get(&m, &k)?.map(|_| k)))
        }),
        "remove" => n(|vm, a, x| {
            let r = vm.raw(a, 0);
            let k = vm.arg(a, 1)?;
            Ok(Value::Bool(map_mut(vm, &r, x, |m| Ok(m.remove(&k)))?.is_some()))
        }),
        "take" => n(|vm, a, x| {
            let r = vm.raw(a, 0);
            let k = vm.arg(a, 1)?;
            Ok(Value::opt(map_mut(vm, &r, x, |m| Ok(m.remove(&k)))?.map(|e| e.0)))
        }),
        "len" | "capacity" => n(|vm, a, _| Ok(Value::Int(map_len(&vm.arg(a, 0)?)? as i64))),
        "is_empty" => n(|vm, a, _| Ok(Value::Bool(map_len(&vm.arg(a, 0)?)? == 0))),
        "reserve" => n(|_, _, _| Ok(Value::Unit)),
        "iter" | "into_iter" => n(|vm, a, _| {
            let k = set_keys(&vm.arg(a, 0)?)?;
            vm.charge(k.len() as u64)?;
            Ok(seq(k))
        }),
        "clear" => n(|vm, a, x| {
            let r = vm.raw(a, 0);
            map_mut(vm, &r, x, |m| {
                m.clear();
                Ok(())
            })?;
            Ok(Value::Unit)
        }),
        "retain" => n(|vm, a, x| {
            let r = vm.raw(a, 0);
            let f = vm.arg(a, 1)?;
            let keys = set_keys(&vm.deref(&r)?)?;
            let mut drop_keys = Vec::new();
            for k in keys {
                let keep = vm.call_value(&f, std::slice::from_ref(&k))?;
                if !vm.truthy(&keep)? {
                    drop_keys.push(k);
                }
            }
            map_mut(vm, &r, x, |m| {
                for k in &drop_keys {
                    m.remove(k);
                }
                Ok(())
            })?;
            Ok(Value::Unit)
        }),
        "union" | "intersection" | "difference" | "symmetric_difference" => {
            fn f(vm: &mut Vm, a: Args, op: u8) -> VResult<Value> {
                let x = vm.arg(a, 0)?;
                let y = vm.arg(a, 1)?;
                let xs = set_keys(&x)?;
                let ys = set_keys(&y)?;
                vm.charge((xs.len() + ys.len()) as u64)?;
                let in_y = |k: &Value| map_get(&y, k).map(|o| o.is_some()).unwrap_or(false);
                let in_x = |k: &Value| map_get(&x, k).map(|o| o.is_some()).unwrap_or(false);
                let mut out: Vec<Value> = match op {
                    0 => {
                        let mut v = xs.clone();
                        v.extend(ys.iter().filter(|k| !in_x(k)).cloned());
                        v
                    }
                    1 => xs.iter().filter(|k| in_y(k)).cloned().collect(),
                    2 => xs.iter().filter(|k| !in_y(k)).cloned().collect(),
                    _ => {
                        let mut v: Vec<Value> = xs.iter().filter(|k| !in_y(k)).cloned().collect();
                        v.extend(ys.iter().filter(|k| !in_x(k)).cloned());
                        v
                    }
                };
                if let Value::BMap(_) = x {
                    out.sort();
                }
                Ok(seq(out))
            }
            match m {
                "union" => n(|vm, a, _| f(vm, a, 0)),
                "intersection" => n(|vm, a, _| f(vm, a, 1)),
                "difference" => n(|vm, a, _| f(vm, a, 2)),
                _ => n(|vm, a, _| f(vm, a, 3)),
            }
        }
        "is_subset" | "is_superset" | "is_disjoint" => {
            fn f(vm: &mut Vm, a: Args, op: u8) -> VResult<Value> {
                let x = vm.arg(a, 0)?;
                let y = vm.arg(a, 1)?;
                let (small, big) = if op == 1 { (&y, &x) } else { (&x, &y) };
                let ks = set_keys(small)?;
                let mut all = true;
                let mut none = true;
                for k in ks {
                    if map_get(big, &k)?.is_some() {
                        none = false;
                    } else {
                        all = false;
                    }
                }
                Ok(Value::Bool(if op == 2 { none } else { all }))
            }
            match m {
                "is_subset" => n(|vm, a, _| f(vm, a, 0)),
                "is_superset" => n(|vm, a, _| f(vm, a, 1)),
                _ => n(|vm, a, _| f(vm, a, 2)),
            }
        }
        "first" | "last" | "pop_first" | "pop_last" => {
            fn f(vm: &mut Vm, a: Args, last: bool, pop: bool) -> VResult<Value> {
                let r = vm.raw(a, 0);
                let m = vm.deref(&r)?;
                let k = match &m {
                    Value::BMap(b) => {
                        if last {
                            b.iter().next_back().map(|e| e.0.clone())
                        } else {
                            b.iter().next().map(|e| e.0.clone())
                        }
                    }
                    v => return Err(type_err("BTreeSet", v)),
                };
                if pop {
                    if let Some(k) = &k {
                        let k = k.clone();
                        map_mut(vm, &r, u32::MAX, |m| Ok(m.remove(&k)))?;
                    }
                }
                Ok(Value::opt(k))
            }
            match m {
                "first" => n(|vm, a, _| f(vm, a, false, false)),
                "last" => n(|vm, a, _| f(vm, a, true, false)),
                "pop_first" => n(|vm, a, _| f(vm, a, false, true)),
                _ => n(|vm, a, _| f(vm, a, true, true)),
            }
        }
        "range" => map_native("range"),
        _ => None,
    }
}

fn entry_native(m: &str) -> Option<NativeFn> {
    fn parts(vm: &Vm, a: Args) -> VResult<(Value, Value)> {
        let e = vm.arg(a, 0)?;
        let f = e.fields().ok_or_else(|| type_err("entry", &e))?;
        Ok((f[0].clone(), f[1].clone()))
    }
    fn present(vm: &Vm, r: &Value, k: &Value) -> VResult<bool> {
        Ok(map_get(&vm.deref(r)?, k)?.is_some())
    }
    match m {
        "or_insert" => n(|vm, a, _| {
            let (r, k) = parts(vm, a)?;
            let v = vm.arg(a, 1)?;
            let el = map_mut(vm, &r, u32::MAX, |m| {
                if !m.contains(&k) {
                    m.insert(k.clone(), v);
                }
                Ok(m.slot(k))
            })?;
            Ok(sub_ref(&place_of(&r)?, el))
        }),
        "or_insert_with" | "or_default" => {
            fn f(vm: &mut Vm, a: Args, x: u32, with: bool) -> VResult<Value> {
                let (r, k) = parts(vm, a)?;
                let v = if !present(vm, &r, &k)? {
                    Some(if with {
                        let f = vm.arg(a, 1)?;
                        vm.call_value(&f, &[])?
                    } else {
                        let t = vm.ty(x);
                        vm.default_value(t)?
                    })
                } else {
                    None
                };
                let el = map_mut(vm, &r, u32::MAX, |m| {
                    if let Some(v) = v {
                        m.insert(k.clone(), v);
                    }
                    Ok(m.slot(k))
                })?;
                Ok(sub_ref(&place_of(&r)?, el))
            }
            if m == "or_insert_with" {
                n(|vm, a, x| f(vm, a, x, true))
            } else {
                n(|vm, a, x| f(vm, a, x, false))
            }
        }
        "and_modify" => n(|vm, a, _| {
            let (r, k) = parts(vm, a)?;
            if present(vm, &r, &k)? {
                let f = vm.arg(a, 1)?;
                let vr = sub_ref(&place_of(&r)?, PathElem::Key(k.clone()));
                vm.call_value(&f, &[vr])?;
            }
            Ok(Value::tuple(vec![r, k]))
        }),
        "key" => n(|vm, a, _| Ok(parts(vm, a)?.1)),
        _ => None,
    }
}

fn opt_native(m: &str) -> Option<NativeFn> {
    match m {
        "is_some" => n(|vm, a, _| Ok(Value::Bool(matches!(vm.arg(a, 0)?, Value::Enum(1, _))))),
        "is_none" => n(|vm, a, _| Ok(Value::Bool(!matches!(vm.arg(a, 0)?, Value::Enum(1, _))))),
        "is_some_and" | "is_none_or" => {
            fn f(vm: &mut Vm, a: Args, none_val: bool) -> VResult<Value> {
                match some_inner(&vm.arg(a, 0)?) {
                    Some(v) => {
                        let f = vm.arg(a, 1)?;
                        let r = vm.call_value(&f, &[v])?;
                        Ok(Value::Bool(vm.truthy(&r)?))
                    }
                    None => Ok(Value::Bool(none_val)),
                }
            }
            if m == "is_some_and" {
                n(|vm, a, _| f(vm, a, false))
            } else {
                n(|vm, a, _| f(vm, a, true))
            }
        }
        "unwrap" | "unwrap_unchecked" => {
            n(|vm, a, _| some_inner(&vm.arg(a, 0)?).ok_or_else(|| Trap::panic("called `Option::unwrap()` on a `None` value")))
        }
        "expect" => n(|vm, a, _| match some_inner(&vm.arg(a, 0)?) {
            Some(v) => Ok(v),
            None => Err(Trap::panic(sv(&vm.arg(a, 1)?)?.s.clone())),
        }),
        "unwrap_or" => n(|vm, a, _| some_inner(&vm.arg(a, 0)?).map(Ok).unwrap_or_else(|| vm.arg(a, 1))),
        "unwrap_or_else" => n(|vm, a, _| match some_inner(&vm.arg(a, 0)?) {
            Some(v) => Ok(v),
            None => {
                let f = vm.arg(a, 1)?;
                vm.call_value(&f, &[])
            }
        }),
        "unwrap_or_default" => n(|vm, a, x| match some_inner(&vm.arg(a, 0)?) {
            Some(v) => Ok(v),
            None => {
                let t = vm.ty(x);
                vm.default_value(t)
            }
        }),
        "map" => n(|vm, a, _| match some_inner(&vm.arg(a, 0)?) {
            Some(v) => {
                let f = vm.arg(a, 1)?;
                Ok(Value::some(vm.call_value(&f, &[v])?))
            }
            None => Ok(Value::none()),
        }),
        "inspect" => n(|vm, a, _| {
            let o = vm.arg(a, 0)?;
            if let Some(v) = some_inner(&o) {
                let f = vm.arg(a, 1)?;
                vm.call_value(&f, &[v])?;
            }
            Ok(o)
        }),
        "map_or" => n(|vm, a, _| match some_inner(&vm.arg(a, 0)?) {
            Some(v) => {
                let f = vm.arg(a, 2)?;
                vm.call_value(&f, &[v])
            }
            None => vm.arg(a, 1),
        }),
        "map_or_else" => n(|vm, a, _| match some_inner(&vm.arg(a, 0)?) {
            Some(v) => {
                let f = vm.arg(a, 2)?;
                vm.call_value(&f, &[v])
            }
            None => {
                let f = vm.arg(a, 1)?;
                vm.call_value(&f, &[])
            }
        }),
        "and_then" => n(|vm, a, _| match some_inner(&vm.arg(a, 0)?) {
            Some(v) => {
                let f = vm.arg(a, 1)?;
                vm.call_value(&f, &[v])
            }
            None => Ok(Value::none()),
        }),
        "and" => n(|vm, a, _| match some_inner(&vm.arg(a, 0)?) {
            Some(_) => vm.arg(a, 1),
            None => Ok(Value::none()),
        }),
        "or" => n(|vm, a, _| {
            let o = vm.arg(a, 0)?;
            if some_inner(&o).is_some() {
                Ok(o)
            } else {
                vm.arg(a, 1)
            }
        }),
        "or_else" => n(|vm, a, _| {
            let o = vm.arg(a, 0)?;
            if some_inner(&o).is_some() {
                Ok(o)
            } else {
                let f = vm.arg(a, 1)?;
                vm.call_value(&f, &[])
            }
        }),
        "xor" => n(|vm, a, _| {
            let x = vm.arg(a, 0)?;
            let y = vm.arg(a, 1)?;
            Ok(match (some_inner(&x).is_some(), some_inner(&y).is_some()) {
                (true, false) => x,
                (false, true) => y,
                _ => Value::none(),
            })
        }),
        "filter" => n(|vm, a, _| {
            let o = vm.arg(a, 0)?;
            match some_inner(&o) {
                Some(v) => {
                    let f = vm.arg(a, 1)?;
                    let k = vm.call_value(&f, &[v])?;
                    Ok(if vm.truthy(&k)? { o } else { Value::none() })
                }
                None => Ok(Value::none()),
            }
        }),
        "ok_or" => n(|vm, a, _| match some_inner(&vm.arg(a, 0)?) {
            Some(v) => Ok(Value::ok(v)),
            None => Ok(Value::err(vm.arg(a, 1)?)),
        }),
        "ok_or_else" => n(|vm, a, _| match some_inner(&vm.arg(a, 0)?) {
            Some(v) => Ok(Value::ok(v)),
            None => {
                let f = vm.arg(a, 1)?;
                Ok(Value::err(vm.call_value(&f, &[])?))
            }
        }),
        "take" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            vm.with_mut(&r, |s| Ok(std::mem::replace(s, Value::none())))
        }),
        "replace" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            let x = vm.arg(a, 1)?;
            vm.with_mut(&r, |s| Ok(std::mem::replace(s, Value::some(x))))
        }),
        "insert" | "get_or_insert" | "get_or_insert_with" => {
            fn f(vm: &mut Vm, a: Args, mode: u8) -> VResult<Value> {
                let r = vm.raw(a, 0);
                let cur = vm.deref(&r)?;
                let need = mode == 0 || some_inner(&cur).is_none();
                if need {
                    let x = if mode == 2 {
                        let f = vm.arg(a, 1)?;
                        vm.call_value(&f, &[])?
                    } else {
                        vm.arg(a, 1)?
                    };
                    vm.with_mut(&r, |s| {
                        *s = Value::some(x);
                        Ok(())
                    })?;
                }
                Ok(sub_ref(&place_of(&r)?, PathElem::Field(0)))
            }
            match m {
                "insert" => n(|vm, a, _| f(vm, a, 0)),
                "get_or_insert" => n(|vm, a, _| f(vm, a, 1)),
                _ => n(|vm, a, _| f(vm, a, 2)),
            }
        }
        "as_mut" | "as_deref_mut" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            match vm.deref(&r)? {
                Value::Enum(1, _) => Ok(Value::some(sub_ref(&place_of(&r)?, PathElem::Field(0)))),
                _ => Ok(Value::none()),
            }
        }),
        "iter" | "into_iter" => n(|vm, a, _| Ok(iter_value(IterObj::Once(some_inner(&vm.arg(a, 0)?))))),
        "zip" => n(|vm, a, _| match (some_inner(&vm.arg(a, 0)?), some_inner(&vm.arg(a, 1)?)) {
            (Some(x), Some(y)) => Ok(Value::some(Value::tuple(vec![x, y]))),
            _ => Ok(Value::none()),
        }),
        "flatten" => n(|vm, a, _| Ok(some_inner(&vm.arg(a, 0)?).unwrap_or(Value::none()))),
        _ => None,
    }
}

fn res_parts(v: &Value) -> VResult<(bool, Value)> {
    match v {
        Value::Enum(t, h) => Ok((*t == 0, h.v[0].clone())),
        v => Err(type_err("Result", v)),
    }
}

fn res_tys<'v>(vm: &'v Vm, x: u32) -> (&'v Ty, &'v Ty) {
    let t: &Ty = vm.ty(x);
    match t {
        Ty::App(Con::Result, a) => {
            let p: *const Ty = &a[0];
            let _ = p;
            (&a[0], &a[1])
        }
        _ => (t, t),
    }
}

fn res_native(m: &str) -> Option<NativeFn> {
    match m {
        "is_ok" => n(|vm, a, _| Ok(Value::Bool(res_parts(&vm.arg(a, 0)?)?.0))),
        "is_err" => n(|vm, a, _| Ok(Value::Bool(!res_parts(&vm.arg(a, 0)?)?.0))),
        "is_ok_and" | "is_err_and" => {
            fn f(vm: &mut Vm, a: Args, want_ok: bool) -> VResult<Value> {
                let (ok, v) = res_parts(&vm.arg(a, 0)?)?;
                if ok != want_ok {
                    return Ok(Value::Bool(false));
                }
                let f = vm.arg(a, 1)?;
                let r = vm.call_value(&f, &[v])?;
                Ok(Value::Bool(vm.truthy(&r)?))
            }
            if m == "is_ok_and" {
                n(|vm, a, _| f(vm, a, true))
            } else {
                n(|vm, a, _| f(vm, a, false))
            }
        }
        "ok" => n(|vm, a, _| {
            let (ok, v) = res_parts(&vm.arg(a, 0)?)?;
            Ok(if ok { Value::some(v) } else { Value::none() })
        }),
        "err" => n(|vm, a, _| {
            let (ok, v) = res_parts(&vm.arg(a, 0)?)?;
            Ok(if ok { Value::none() } else { Value::some(v) })
        }),
        "unwrap" | "expect" => {
            fn f(vm: &mut Vm, a: Args, x: u32, expect: bool) -> VResult<Value> {
                let (ok, v) = res_parts(&vm.arg(a, 0)?)?;
                if ok {
                    return Ok(v);
                }
                let (_, et) = res_tys(vm, x);
                let et = et.clone();
                let d = vm.debug_string(&v, &et)?;
                if expect {
                    let msg = sv(&vm.arg(a, 1)?)?;
                    Err(Trap::panic(format!("{}: {}", msg.s, d)))
                } else {
                    Err(Trap::panic(format!("called `Result::unwrap()` on an `Err` value: {}", d)))
                }
            }
            if m == "unwrap" {
                n(|vm, a, x| f(vm, a, x, false))
            } else {
                n(|vm, a, x| f(vm, a, x, true))
            }
        }
        "unwrap_err" | "expect_err" => {
            fn f(vm: &mut Vm, a: Args, x: u32, expect: bool) -> VResult<Value> {
                let (ok, v) = res_parts(&vm.arg(a, 0)?)?;
                if !ok {
                    return Ok(v);
                }
                let (tt, _) = res_tys(vm, x);
                let tt = tt.clone();
                let d = vm.debug_string(&v, &tt)?;
                if expect {
                    let msg = sv(&vm.arg(a, 1)?)?;
                    Err(Trap::panic(format!("{}: {}", msg.s, d)))
                } else {
                    Err(Trap::panic(format!("called `Result::unwrap_err()` on an `Ok` value: {}", d)))
                }
            }
            if m == "unwrap_err" {
                n(|vm, a, x| f(vm, a, x, false))
            } else {
                n(|vm, a, x| f(vm, a, x, true))
            }
        }
        "unwrap_or" => n(|vm, a, _| {
            let (ok, v) = res_parts(&vm.arg(a, 0)?)?;
            if ok {
                Ok(v)
            } else {
                vm.arg(a, 1)
            }
        }),
        "unwrap_or_else" => n(|vm, a, _| {
            let (ok, v) = res_parts(&vm.arg(a, 0)?)?;
            if ok {
                Ok(v)
            } else {
                let f = vm.arg(a, 1)?;
                vm.call_value(&f, &[v])
            }
        }),
        "unwrap_or_default" => n(|vm, a, x| {
            let (ok, v) = res_parts(&vm.arg(a, 0)?)?;
            if ok {
                Ok(v)
            } else {
                let t = vm.ty(x);
                vm.default_value(t)
            }
        }),
        "map" | "map_err" => {
            fn f(vm: &mut Vm, a: Args, on_ok: bool) -> VResult<Value> {
                let r = vm.arg(a, 0)?;
                let (ok, v) = res_parts(&r)?;
                if ok != on_ok {
                    return Ok(r);
                }
                let f = vm.arg(a, 1)?;
                let nv = vm.call_value(&f, &[v])?;
                Ok(if ok { Value::ok(nv) } else { Value::err(nv) })
            }
            if m == "map" {
                n(|vm, a, _| f(vm, a, true))
            } else {
                n(|vm, a, _| f(vm, a, false))
            }
        }
        "map_or" => n(|vm, a, _| {
            let (ok, v) = res_parts(&vm.arg(a, 0)?)?;
            if ok {
                let f = vm.arg(a, 2)?;
                vm.call_value(&f, &[v])
            } else {
                vm.arg(a, 1)
            }
        }),
        "and_then" | "or_else" => {
            fn f(vm: &mut Vm, a: Args, on_ok: bool) -> VResult<Value> {
                let r = vm.arg(a, 0)?;
                let (ok, v) = res_parts(&r)?;
                if ok != on_ok {
                    return Ok(r);
                }
                let f = vm.arg(a, 1)?;
                vm.call_value(&f, &[v])
            }
            if m == "and_then" {
                n(|vm, a, _| f(vm, a, true))
            } else {
                n(|vm, a, _| f(vm, a, false))
            }
        }
        "as_mut" => n(|vm, a, _| {
            let r = vm.raw(a, 0);
            let (ok, _) = res_parts(&vm.deref(&r)?)?;
            let sub = sub_ref(&place_of(&r)?, PathElem::Field(0));
            Ok(if ok { Value::ok(sub) } else { Value::err(sub) })
        }),
        "iter" => n(|vm, a, _| {
            let (ok, v) = res_parts(&vm.arg(a, 0)?)?;
            Ok(iter_value(IterObj::Once(if ok { Some(v) } else { None })))
        }),
        "inspect" | "inspect_err" => {
            fn f(vm: &mut Vm, a: Args, on_ok: bool) -> VResult<Value> {
                let r = vm.arg(a, 0)?;
                let (ok, v) = res_parts(&r)?;
                if ok == on_ok {
                    let f = vm.arg(a, 1)?;
                    vm.call_value(&f, &[v])?;
                }
                Ok(r)
            }
            if m == "inspect" {
                n(|vm, a, _| f(vm, a, true))
            } else {
                n(|vm, a, _| f(vm, a, false))
            }
        }
        _ => None,
    }
}

fn iter_native(m: &str) -> Option<NativeFn> {
    match m {
        "next" => n(|vm, a, _| {
            let it = vm.iter_of(a, 0)?;
            Ok(Value::opt(vm.iter_next_value(&it)?))
        }),
        "next_back" => n(|vm, a, _| {
            let it = vm.iter_of(a, 0)?;
            let rev = iter_value(IterObj::Rev { inner: it });
            Ok(Value::opt(vm.iter_next_value(&rev)?))
        }),
        "map" => n(|vm, a, _| {
            let f = vm.arg(a, 1)?;
            adapter(vm, a, |inner| IterObj::Map { inner, f })
        }),
        "filter" => n(|vm, a, _| {
            let f = vm.arg(a, 1)?;
            adapter(vm, a, |inner| IterObj::Filter { inner, f })
        }),
        "filter_map" => n(|vm, a, _| {
            let f = vm.arg(a, 1)?;
            adapter(vm, a, |inner| IterObj::FilterMap { inner, f })
        }),
        "map_while" => n(|vm, a, _| {
            let f = vm.arg(a, 1)?;
            adapter(vm, a, |inner| IterObj::MapWhile { inner, f, done: false })
        }),
        "enumerate" => n(|vm, a, _| adapter(vm, a, |inner| IterObj::Enumerate { inner, i: 0 })),
        "rev" => n(|vm, a, _| adapter(vm, a, |inner| IterObj::Rev { inner })),
        "take" => n(|vm, a, _| {
            let k = usz(&vm.arg(a, 1)?)?;
            adapter(vm, a, |inner| IterObj::Take { inner, n: k })
        }),
        "skip" => n(|vm, a, _| {
            let k = usz(&vm.arg(a, 1)?)?;
            adapter(vm, a, |inner| IterObj::Skip { inner, n: k })
        }),
        "step_by" => n(|vm, a, _| {
            let k = usz(&vm.arg(a, 1)?)?;
            if k == 0 {
                return Err(Trap::panic("assertion failed: step != 0"));
            }
            adapter(vm, a, |inner| IterObj::StepBy { inner, step: k, first: true })
        }),
        "take_while" => n(|vm, a, _| {
            let f = vm.arg(a, 1)?;
            adapter(vm, a, |inner| IterObj::TakeWhile { inner, f, done: false })
        }),
        "skip_while" => n(|vm, a, _| {
            let f = vm.arg(a, 1)?;
            adapter(vm, a, |inner| IterObj::SkipWhile { inner, f, done: false })
        }),
        "peekable" => n(|vm, a, _| adapter(vm, a, |inner| IterObj::Peekable { inner, peeked: None })),
        "fuse" => n(|vm, a, _| adapter(vm, a, |inner| IterObj::Fuse { inner, done: false })),
        "inspect" => n(|vm, a, _| {
            let f = vm.arg(a, 1)?;
            adapter(vm, a, |inner| IterObj::Inspect { inner, f })
        }),
        "scan" => n(|vm, a, _| {
            let s = vm.arg(a, 1)?;
            let f = vm.arg(a, 2)?;
            adapter(vm, a, |inner| IterObj::Scan { inner, f, state: s, done: false })
        }),
        "flat_map" => n(|vm, a, _| {
            let f = vm.arg(a, 1)?;
            adapter(vm, a, |inner| IterObj::FlatMap { inner, f: Some(f), cur: None })
        }),
        "flatten" => n(|vm, a, _| adapter(vm, a, |inner| IterObj::FlatMap { inner, f: None, cur: None })),
        "zip" => n(|vm, a, _| {
            let other = vm.arg(a, 1)?;
            let b = vm.into_iter(other, 0)?;
            adapter(vm, a, |inner| IterObj::Zip { a: inner, b })
        }),
        "chain" => n(|vm, a, _| {
            let other = vm.arg(a, 1)?;
            let b = vm.into_iter(other, 0)?;
            adapter(vm, a, |inner| IterObj::Chain { a: inner, b, a_done: false })
        }),
        "peek" | "next_if" => {
            fn f(vm: &mut Vm, a: Args, cond: bool) -> VResult<Value> {
                let it = vm.iter_of(a, 0)?;
                let rc = match &it {
                    Value::Iter(rc) => rc.clone(),
                    v => return Err(type_err("iterator", v)),
                };
                let mut obj =
                    std::mem::replace(&mut *rc.try_borrow_mut().map_err(|_| Trap::internal("iterator is already in use"))?, IterObj::Busy);
                let res = (|| -> VResult<Option<Value>> {
                    match &mut obj {
                        IterObj::Peekable { inner, peeked } => {
                            if peeked.is_none() {
                                let inner = inner.clone();
                                *peeked = Some(vm.iter_next_value(&inner)?);
                            }
                            Ok(peeked.clone().unwrap())
                        }
                        _ => Err(Trap::internal("peek() needs a peekable iterator")),
                    }
                })();
                *rc.borrow_mut() = obj;
                let peeked = res?;
                if !cond {
                    return Ok(Value::opt(peeked));
                }
                match peeked {
                    Some(v) => {
                        let f = vm.arg(a, 1)?;
                        let k = vm.call_value(&f, &[v])?;
                        if vm.truthy(&k)? {
                            Ok(Value::opt(vm.iter_next_value(&it)?))
                        } else {
                            Ok(Value::none())
                        }
                    }
                    None => Ok(Value::none()),
                }
            }
            if m == "peek" {
                n(|vm, a, _| f(vm, a, false))
            } else {
                n(|vm, a, _| f(vm, a, true))
            }
        }
        "count" => n(|vm, a, _| {
            let it = vm.iter_of(a, 0)?;
            let mut k = 0i64;
            while vm.iter_next_value(&it)?.is_some() {
                k += 1;
            }
            Ok(Value::Int(k))
        }),
        "last" => n(|vm, a, _| {
            let it = vm.iter_of(a, 0)?;
            let mut last = None;
            while let Some(v) = vm.iter_next_value(&it)? {
                last = Some(v);
            }
            Ok(Value::opt(last))
        }),
        "nth" => n(|vm, a, _| {
            let it = vm.iter_of(a, 0)?;
            let k = usz(&vm.arg(a, 1)?)?;
            for _ in 0..k {
                if vm.iter_next_value(&it)?.is_none() {
                    return Ok(Value::none());
                }
            }
            Ok(Value::opt(vm.iter_next_value(&it)?))
        }),
        "min" | "max" => {
            fn f(vm: &mut Vm, a: Args, x: u32, max: bool) -> VResult<Value> {
                let ord = vm.elem_ord(x);
                let it = vm.iter_of(a, 0)?;
                let mut best: Option<(Value, Value)> = None;
                while let Some(v) = vm.iter_next_value(&it)? {
                    let d = vm.deref(&v)?;
                    best = Some(match best {
                        None => (d, v),
                        Some((bd, bv)) => {
                            let o = cmp_total(ord.as_deref(), &d, &bd);
                            if (max && o != Ordering::Less) || (!max && o == Ordering::Less) {
                                (d, v)
                            } else {
                                (bd, bv)
                            }
                        }
                    });
                }
                Ok(Value::opt(best.map(|b| b.1)))
            }
            if m == "max" {
                n(|vm, a, x| f(vm, a, x, true))
            } else {
                n(|vm, a, x| f(vm, a, x, false))
            }
        }
        "min_by_key" | "max_by_key" | "min_by" | "max_by" => {
            fn f(vm: &mut Vm, a: Args, x: u32, max: bool, by_key: bool) -> VResult<Value> {
                let ord = if by_key { vm.ord_of(x) } else { None };
                let it = vm.iter_of(a, 0)?;
                let g = vm.arg(a, 1)?;
                let mut best: Option<(Value, Value)> = None;
                while let Some(v) = vm.iter_next_value(&it)? {
                    let key = if by_key {
                        let k = vm.call_value(&g, std::slice::from_ref(&v))?;
                        vm.deref(&k)?
                    } else {
                        Value::Unit
                    };
                    best = Some(match best {
                        None => (key, v),
                        Some((bk, bv)) => {
                            let o = if by_key {
                                cmp_total(ord.as_deref(), &key, &bk)
                            } else {
                                let r = vm.call_value(&g, &[v.clone(), bv.clone()])?;
                                ord_of(&vm.deref(&r)?)?
                            };
                            if (max && o != Ordering::Less) || (!max && o == Ordering::Less) {
                                (key, v)
                            } else {
                                (bk, bv)
                            }
                        }
                    });
                }
                Ok(Value::opt(best.map(|b| b.1)))
            }
            match m {
                "min_by_key" => n(|vm, a, x| f(vm, a, x, false, true)),
                "max_by_key" => n(|vm, a, x| f(vm, a, x, true, true)),
                "min_by" => n(|vm, a, x| f(vm, a, x, false, false)),
                _ => n(|vm, a, x| f(vm, a, x, true, false)),
            }
        }
        "fold" => n(|vm, a, _| {
            let it = vm.iter_of(a, 0)?;
            let mut acc = vm.arg(a, 1)?;
            let f = vm.arg(a, 2)?;
            while let Some(v) = vm.iter_next_value(&it)? {
                acc = vm.call_value(&f, &[acc, v])?;
            }
            Ok(acc)
        }),
        "reduce" => n(|vm, a, _| {
            let it = vm.iter_of(a, 0)?;
            let f = vm.arg(a, 1)?;
            let mut acc = match vm.iter_next_value(&it)? {
                Some(v) => v,
                None => return Ok(Value::none()),
            };
            while let Some(v) = vm.iter_next_value(&it)? {
                acc = vm.call_value(&f, &[acc, v])?;
            }
            Ok(Value::some(acc))
        }),
        "any" | "all" => {
            fn f(vm: &mut Vm, a: Args, any: bool) -> VResult<Value> {
                let it = vm.iter_of(a, 0)?;
                let g = vm.arg(a, 1)?;
                while let Some(v) = vm.iter_next_value(&it)? {
                    let r = vm.call_value(&g, &[v])?;
                    if vm.truthy(&r)? == any {
                        return Ok(Value::Bool(any));
                    }
                }
                Ok(Value::Bool(!any))
            }
            if m == "any" {
                n(|vm, a, _| f(vm, a, true))
            } else {
                n(|vm, a, _| f(vm, a, false))
            }
        }
        "find" => n(|vm, a, _| {
            let it = vm.iter_of(a, 0)?;
            let g = vm.arg(a, 1)?;
            while let Some(v) = vm.iter_next_value(&it)? {
                let r = vm.call_value(&g, std::slice::from_ref(&v))?;
                if vm.truthy(&r)? {
                    return Ok(Value::some(v));
                }
            }
            Ok(Value::none())
        }),
        "find_map" => n(|vm, a, _| {
            let it = vm.iter_of(a, 0)?;
            let g = vm.arg(a, 1)?;
            while let Some(v) = vm.iter_next_value(&it)? {
                let r = vm.call_value(&g, &[v])?;
                let r = vm.deref(&r)?;
                if some_inner(&r).is_some() {
                    return Ok(r);
                }
            }
            Ok(Value::none())
        }),
        "position" => n(|vm, a, _| {
            let it = vm.iter_of(a, 0)?;
            let g = vm.arg(a, 1)?;
            let mut i = 0i64;
            while let Some(v) = vm.iter_next_value(&it)? {
                let r = vm.call_value(&g, &[v])?;
                if vm.truthy(&r)? {
                    return Ok(Value::some(Value::Int(i)));
                }
                i += 1;
            }
            Ok(Value::none())
        }),
        "rposition" => n(|vm, a, _| {
            let it = vm.iter_of(a, 0)?;
            let g = vm.arg(a, 1)?;
            let mut items = Vec::new();
            while let Some(v) = vm.iter_next_value(&it)? {
                items.push(v);
            }
            for i in (0..items.len()).rev() {
                let r = vm.call_value(&g, &[items[i].clone()])?;
                if vm.truthy(&r)? {
                    return Ok(Value::some(Value::Int(i as i64)));
                }
            }
            Ok(Value::none())
        }),
        "for_each" => n(|vm, a, _| {
            let it = vm.iter_of(a, 0)?;
            let g = vm.arg(a, 1)?;
            while let Some(v) = vm.iter_next_value(&it)? {
                vm.call_value(&g, &[v])?;
            }
            Ok(Value::Unit)
        }),
        "len" => n(|vm, a, _| {
            let it = vm.iter_of(a, 0)?;
            match vm.iter_len(&it)? {
                Some(l) => Ok(Value::Int(l as i64)),
                None => Err(Trap::internal("len() of an iterator of unknown length")),
            }
        }),
        "is_sorted" => n(|vm, a, x| {
            let ord = vm.elem_ord(x);
            let it = vm.iter_of(a, 0)?;
            let mut prev: Option<Value> = None;
            while let Some(v) = vm.iter_next_value(&it)? {
                let d = vm.deref(&v)?;
                if let Some(p) = &prev {
                    if cmp_total(ord.as_deref(), p, &d) == Ordering::Greater {
                        return Ok(Value::Bool(false));
                    }
                }
                prev = Some(d);
            }
            Ok(Value::Bool(true))
        }),
        "partition" => n(|vm, a, _| {
            let it = vm.iter_of(a, 0)?;
            let g = vm.arg(a, 1)?;
            let (mut yes, mut no) = (Vec::new(), Vec::new());
            while let Some(v) = vm.iter_next_value(&it)? {
                let r = vm.call_value(&g, std::slice::from_ref(&v))?;
                if vm.truthy(&r)? {
                    yes.push(v)
                } else {
                    no.push(v)
                }
            }
            Ok(Value::tuple(vec![Value::vec(yes), Value::vec(no)]))
        }),
        "unzip" => n(|vm, a, _| {
            let it = vm.iter_of(a, 0)?;
            let (mut xs, mut ys) = (Vec::new(), Vec::new());
            while let Some(v) = vm.iter_next_value(&it)? {
                let v = vm.deref(&v)?;
                let f = v.fields().ok_or_else(|| type_err("pair", &v))?;
                xs.push(f[0].clone());
                ys.push(f[1].clone());
            }
            Ok(Value::tuple(vec![Value::vec(xs), Value::vec(ys)]))
        }),
        "as_str" => n(|vm, a, _| {
            let it = vm.iter_of(a, 0)?;
            if let Value::Iter(rc) = &it {
                if let IterObj::Chars { s, front, back } = &*rc.borrow() {
                    return Ok(Value::str(&s.s[*front..*back]));
                }
            }
            Err(Trap::internal("as_str() needs a Chars iterator"))
        }),
        "sum" | "product" => {
            fn f(vm: &mut Vm, a: Args, x: u32, sum: bool) -> VResult<Value> {
                let it = vm.iter_of(a, 0)?;
                let t = vm.ty(x).clone();
                match t {
                    Ty::Int(it_ty) => {
                        let mut acc: i64 = if sum { 0 } else { 1 };
                        while let Some(v) = vm.iter_next_value(&it)? {
                            let v = int(&vm.deref(&v)?)?;
                            acc = int_bin(if sum { IntOp::Add } else { IntOp::Mul }, it_ty, acc, v)?;
                        }
                        Ok(Value::Int(acc))
                    }
                    Ty::Float(ft) => {
                        let mut acc: f64 = if sum { -0.0 } else { 1.0 };
                        while let Some(v) = vm.iter_next_value(&it)? {
                            let v = flt(&vm.deref(&v)?)?;
                            acc = round_f(ft, if sum { acc + v } else { acc * v });
                        }
                        Ok(Value::Float(acc))
                    }
                    _ => Err(Trap::internal("sum of non-numeric type")),
                }
            }
            if m == "sum" {
                n(|vm, a, x| f(vm, a, x, true))
            } else {
                n(|vm, a, x| f(vm, a, x, false))
            }
        }
        _ => None,
    }
}

#[allow(dead_code)]
fn unused(_: Spec, _: FmtKind, _: fn(IntTy, f64) -> i64) {
    let _ = float_to_int;
}
