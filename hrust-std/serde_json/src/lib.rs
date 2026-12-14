// serde_json battery: a subset of the serde_json crate's API written in the
// hrust subset (so the same program compiles with rustc against the real
// crate). `Value`, `Number`, `Map`, `Error`; `from_str`, `to_string`,
// `to_string_pretty`, `to_value`; indexing and the `as_*` / `is_*` accessors.
// Parsing follows serde_json's `StrRead` deserializer step by step, so values,
// numbers and error positions are the same.

use std::collections::BTreeMap;
use std::fmt;
use std::ops::{Index, IndexMut};

/// `serde_json::Map<String, Value>` (keys sorted, as serde_json without `preserve_order`).
pub type Map<K, V> = BTreeMap<K, V>;

#[derive(Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Number(Number),
    String(String),
    Array(Vec<Value>),
    Object(Map<String, Value>),
}

#[derive(Clone, Copy, PartialEq)]
enum N {
    PosInt(u64),
    NegInt(i64),
    Float(f64),
}

#[derive(Clone, Copy, PartialEq)]
pub struct Number {
    n: N,
}

const NULL: Value = Value::Null;

impl Default for Value {
    fn default() -> Value {
        Value::Null
    }
}

// ------------------------------------------------------------------ Number

impl Number {
    pub fn is_i64(&self) -> bool {
        match self.n {
            N::PosInt(v) => v <= i64::MAX as u64,
            N::NegInt(_) => true,
            N::Float(_) => false,
        }
    }
    pub fn is_u64(&self) -> bool {
        matches!(self.n, N::PosInt(_))
    }
    pub fn is_f64(&self) -> bool {
        matches!(self.n, N::Float(_))
    }
    pub fn as_i64(&self) -> Option<i64> {
        match self.n {
            N::PosInt(n) => {
                if n <= i64::MAX as u64 {
                    Some(n as i64)
                } else {
                    None
                }
            }
            N::NegInt(n) => Some(n),
            N::Float(_) => None,
        }
    }
    pub fn as_u64(&self) -> Option<u64> {
        match self.n {
            N::PosInt(n) => Some(n),
            N::NegInt(_) | N::Float(_) => None,
        }
    }
    pub fn as_f64(&self) -> Option<f64> {
        match self.n {
            N::PosInt(n) => Some(n as f64),
            N::NegInt(n) => Some(n as f64),
            N::Float(n) => Some(n),
        }
    }
    pub fn from_f64(f: f64) -> Option<Number> {
        if f.is_finite() {
            Some(Number { n: N::Float(f) })
        } else {
            None
        }
    }
}

impl From<u64> for Number {
    fn from(u: u64) -> Number {
        Number { n: N::PosInt(u) }
    }
}

impl From<i64> for Number {
    fn from(i: i64) -> Number {
        if i < 0 {
            Number { n: N::NegInt(i) }
        } else {
            Number { n: N::PosInt(i as u64) }
        }
    }
}

impl From<i32> for Number {
    fn from(i: i32) -> Number {
        Number::from(i as i64)
    }
}

impl From<u32> for Number {
    fn from(u: u32) -> Number {
        Number { n: N::PosInt(u as u64) }
    }
}

impl From<usize> for Number {
    fn from(u: usize) -> Number {
        Number { n: N::PosInt(u as u64) }
    }
}

/// Shortest round-trip digits of a finite float, laid out as serde_json does:
/// plain decimal for exponents -5..=15 (`1e15` -> `1000000000000000.0`),
/// otherwise scientific with a signed exponent (`1e+16`, `1e-6`).
fn fmt_f64(f: f64) -> String {
    if f == 0.0 {
        return if f.is_sign_negative() { "-0.0".to_string() } else { "0.0".to_string() };
    }
    let sci = format!("{:e}", f);
    let (mant, exp) = match sci.split_once('e') {
        Some((m, e)) => (m.to_string(), e.parse::<i32>().unwrap_or(0)),
        None => (sci.clone(), 0),
    };
    let neg = mant.starts_with('-');
    let digits: String = mant.chars().filter(|c| c.is_ascii_digit()).collect();
    let len = digits.len() as i32;
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    if (-5..=15).contains(&exp) {
        if exp >= 0 {
            let int_len = exp + 1;
            if len <= int_len {
                out.push_str(&digits);
                for _ in 0..(int_len - len) {
                    out.push('0');
                }
                out.push_str(".0");
            } else {
                out.push_str(&digits[..int_len as usize]);
                out.push('.');
                out.push_str(&digits[int_len as usize..]);
            }
        } else {
            out.push_str("0.");
            for _ in 0..(-exp - 1) {
                out.push('0');
            }
            out.push_str(&digits);
        }
    } else {
        out.push_str(&digits[..1]);
        if len > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        if exp >= 0 {
            out.push('+');
        }
        out.push_str(&exp.to_string());
    }
    out
}

impl fmt::Display for Number {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self.n {
            N::PosInt(n) => write!(f, "{}", n),
            N::NegInt(n) => write!(f, "{}", n),
            N::Float(x) => f.write_str(&fmt_f64(x)),
        }
    }
}

impl fmt::Debug for Number {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Number({})", self)
    }
}

// ------------------------------------------------------------------ Value

/// What can index a `Value` (`usize` for arrays, `&str` / `String` for objects).
pub trait ValueIndex {
    fn index_into<'v>(&self, v: &'v Value) -> Option<&'v Value>;
    fn index_into_mut<'v>(&self, v: &'v mut Value) -> Option<&'v mut Value>;
}

impl ValueIndex for usize {
    fn index_into<'v>(&self, v: &'v Value) -> Option<&'v Value> {
        match v {
            Value::Array(a) => a.get(*self),
            _ => None,
        }
    }
    fn index_into_mut<'v>(&self, v: &'v mut Value) -> Option<&'v mut Value> {
        match v {
            Value::Array(a) => a.get_mut(*self),
            _ => None,
        }
    }
}

impl ValueIndex for &str {
    fn index_into<'v>(&self, v: &'v Value) -> Option<&'v Value> {
        match v {
            Value::Object(m) => m.get(*self),
            _ => None,
        }
    }
    fn index_into_mut<'v>(&self, v: &'v mut Value) -> Option<&'v mut Value> {
        match v {
            Value::Object(m) => m.get_mut(*self),
            _ => None,
        }
    }
}

impl ValueIndex for String {
    fn index_into<'v>(&self, v: &'v Value) -> Option<&'v Value> {
        match v {
            Value::Object(m) => m.get(self.as_str()),
            _ => None,
        }
    }
    fn index_into_mut<'v>(&self, v: &'v mut Value) -> Option<&'v mut Value> {
        match v {
            Value::Object(m) => m.get_mut(self.as_str()),
            _ => None,
        }
    }
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

impl Value {
    pub fn get<I: ValueIndex>(&self, index: I) -> Option<&Value> {
        index.index_into(self)
    }
    pub fn get_mut<I: ValueIndex>(&mut self, index: I) -> Option<&mut Value> {
        index.index_into_mut(self)
    }
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }
    pub fn is_boolean(&self) -> bool {
        matches!(self, Value::Bool(_))
    }
    pub fn is_number(&self) -> bool {
        matches!(self, Value::Number(_))
    }
    pub fn is_string(&self) -> bool {
        matches!(self, Value::String(_))
    }
    pub fn is_array(&self) -> bool {
        matches!(self, Value::Array(_))
    }
    pub fn is_object(&self) -> bool {
        matches!(self, Value::Object(_))
    }
    pub fn is_i64(&self) -> bool {
        match self {
            Value::Number(n) => n.is_i64(),
            _ => false,
        }
    }
    pub fn is_u64(&self) -> bool {
        match self {
            Value::Number(n) => n.is_u64(),
            _ => false,
        }
    }
    pub fn is_f64(&self) -> bool {
        match self {
            Value::Number(n) => n.is_f64(),
            _ => false,
        }
    }
    pub fn as_null(&self) -> Option<()> {
        match self {
            Value::Null => Some(()),
            _ => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Number(n) => n.as_i64(),
            _ => None,
        }
    }
    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Value::Number(n) => n.as_u64(),
            _ => None,
        }
    }
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Number(n) => n.as_f64(),
            _ => None,
        }
    }
    pub fn as_number(&self) -> Option<&Number> {
        match self {
            Value::Number(n) => Some(n),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s.as_str()),
            _ => None,
        }
    }
    pub fn as_array(&self) -> Option<&Vec<Value>> {
        match self {
            Value::Array(a) => Some(a),
            _ => None,
        }
    }
    pub fn as_array_mut(&mut self) -> Option<&mut Vec<Value>> {
        match self {
            Value::Array(a) => Some(a),
            _ => None,
        }
    }
    pub fn as_object(&self) -> Option<&Map<String, Value>> {
        match self {
            Value::Object(m) => Some(m),
            _ => None,
        }
    }
    pub fn as_object_mut(&mut self) -> Option<&mut Map<String, Value>> {
        match self {
            Value::Object(m) => Some(m),
            _ => None,
        }
    }
    /// Replace with `Null` and return the old value.
    pub fn take(&mut self) -> Value {
        std::mem::replace(self, Value::Null)
    }
    /// JSON Pointer (RFC 6901): `""` is the whole value, `"/a/0"` a path.
    pub fn pointer(&self, pointer: &str) -> Option<&Value> {
        if pointer.is_empty() {
            return Some(self);
        }
        if !pointer.starts_with('/') {
            return None;
        }
        let mut target = self;
        for raw in pointer[1..].split('/') {
            let token = raw.replace("~1", "/").replace("~0", "~");
            let next = match target {
                Value::Object(m) => m.get(token.as_str()),
                Value::Array(a) => match parse_index(&token) {
                    Some(i) => a.get(i),
                    None => None,
                },
                _ => None,
            };
            match next {
                Some(v) => target = v,
                None => return None,
            }
        }
        Some(target)
    }
}

fn parse_index(s: &str) -> Option<usize> {
    if s.starts_with('+') || (s.starts_with('0') && s.len() != 1) {
        return None;
    }
    s.parse::<usize>().ok()
}

impl Index<usize> for Value {
    type Output = Value;
    fn index(&self, i: usize) -> &Value {
        match self {
            Value::Array(a) => a.get(i).unwrap_or(&NULL),
            _ => &NULL,
        }
    }
}

impl Index<&str> for Value {
    type Output = Value;
    fn index(&self, k: &str) -> &Value {
        match self {
            Value::Object(m) => m.get(k).unwrap_or(&NULL),
            _ => &NULL,
        }
    }
}

impl IndexMut<usize> for Value {
    fn index_mut(&mut self, i: usize) -> &mut Value {
        match self {
            Value::Array(a) => {
                let len = a.len();
                match a.get_mut(i) {
                    Some(v) => v,
                    None => panic!("cannot access index {} of JSON array of length {}", i, len),
                }
            }
            other => panic!("cannot access index {} of JSON {}", i, type_name(other)),
        }
    }
}

impl IndexMut<&str> for Value {
    fn index_mut(&mut self, k: &str) -> &mut Value {
        if let Value::Null = self {
            *self = Value::Object(Map::new());
        }
        match self {
            Value::Object(m) => m.entry(k.to_string()).or_insert(Value::Null),
            other => panic!("cannot access key {:?} in JSON {}", k, type_name(other)),
        }
    }
}

impl From<bool> for Value {
    fn from(b: bool) -> Value {
        Value::Bool(b)
    }
}
impl From<i32> for Value {
    fn from(n: i32) -> Value {
        Value::Number(Number::from(n as i64))
    }
}
impl From<i64> for Value {
    fn from(n: i64) -> Value {
        Value::Number(Number::from(n))
    }
}
impl From<u32> for Value {
    fn from(n: u32) -> Value {
        Value::Number(Number { n: N::PosInt(n as u64) })
    }
}
impl From<u64> for Value {
    fn from(n: u64) -> Value {
        Value::Number(Number { n: N::PosInt(n) })
    }
}
impl From<usize> for Value {
    fn from(n: usize) -> Value {
        Value::Number(Number { n: N::PosInt(n as u64) })
    }
}
impl From<f64> for Value {
    fn from(f: f64) -> Value {
        match Number::from_f64(f) {
            Some(n) => Value::Number(n),
            None => Value::Null,
        }
    }
}
impl From<&str> for Value {
    fn from(s: &str) -> Value {
        Value::String(s.to_string())
    }
}
impl From<String> for Value {
    fn from(s: String) -> Value {
        Value::String(s)
    }
}
impl From<Vec<Value>> for Value {
    fn from(v: Vec<Value>) -> Value {
        Value::Array(v)
    }
}
impl From<Map<String, Value>> for Value {
    fn from(m: Map<String, Value>) -> Value {
        Value::Object(m)
    }
}
impl From<Number> for Value {
    fn from(n: Number) -> Value {
        Value::Number(n)
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let mut out = String::new();
        write_compact(self, &mut out);
        f.write_str(&out)
    }
}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Value::Null => f.write_str("Null"),
            Value::Bool(b) => write!(f, "Bool({})", b),
            Value::Number(n) => write!(f, "{:?}", n),
            Value::String(s) => write!(f, "String({:?})", s),
            Value::Array(a) => write!(f, "Array {:?}", a),
            Value::Object(m) => write!(f, "Object {:?}", m),
        }
    }
}

// ------------------------------------------------------------------ Error

/// What kind of error (`Error::classify`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    Io,
    Syntax,
    Data,
    Eof,
}

#[derive(Clone, PartialEq)]
pub struct Error {
    msg: String,
    line: usize,
    column: usize,
    category: Category,
}

impl Error {
    pub fn line(&self) -> usize {
        self.line
    }
    pub fn column(&self) -> usize {
        self.column
    }
    pub fn classify(&self) -> Category {
        self.category
    }
    pub fn is_io(&self) -> bool {
        self.category == Category::Io
    }
    pub fn is_syntax(&self) -> bool {
        self.category == Category::Syntax
    }
    pub fn is_data(&self) -> bool {
        self.category == Category::Data
    }
    pub fn is_eof(&self) -> bool {
        self.category == Category::Eof
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        if self.line == 0 {
            f.write_str(&self.msg)
        } else {
            write!(f, "{} at line {} column {}", self.msg, self.line, self.column)
        }
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Error({:?}, line: {}, column: {})", self.msg, self.line, self.column)
    }
}

// ------------------------------------------------------------------ parser

const EOF_VALUE: &str = "EOF while parsing a value";
const EOF_LIST: &str = "EOF while parsing a list";
const EOF_OBJECT: &str = "EOF while parsing an object";
const EOF_STRING: &str = "EOF while parsing a string";

struct Parser<'a> {
    s: &'a str,
    b: &'a [u8],
    i: usize,
    depth: u32,
}

impl<'a> Parser<'a> {
    /// Line and column of byte index `i` (column: bytes since the line start).
    fn position_of(&self, i: usize) -> (usize, usize) {
        let mut line = 1;
        let mut start = 0;
        for k in 0..i {
            if self.b[k] == b'\n' {
                line += 1;
                start = k + 1;
            }
        }
        (line, i - start)
    }
    fn make(&self, at: usize, msg: &str) -> Error {
        let (line, column) = self.position_of(at);
        let category = if msg.starts_with("EOF") { Category::Eof } else { Category::Syntax };
        Error { msg: msg.to_string(), line, column, category }
    }
    /// Error at the current position (after the last consumed byte).
    fn error(&self, msg: &str) -> Error {
        self.make(self.i, msg)
    }
    /// Error at the next byte (the one looked at).
    fn peek_error(&self, msg: &str) -> Error {
        let at = if self.i + 1 < self.b.len() { self.i + 1 } else { self.b.len() };
        self.make(at, msg)
    }
    fn peek(&self) -> Option<u8> {
        if self.i < self.b.len() {
            Some(self.b[self.i])
        } else {
            None
        }
    }
    fn peek_or_null(&self) -> u8 {
        self.peek().unwrap_or(0)
    }
    fn next_char(&mut self) -> Option<u8> {
        let c = self.peek();
        if c.is_some() {
            self.i += 1;
        }
        c
    }
    fn skip_ws(&mut self) -> Option<u8> {
        while self.i < self.b.len() {
            let c = self.b[self.i];
            if c == b' ' || c == b'\n' || c == b'\t' || c == b'\r' {
                self.i += 1;
            } else {
                return Some(c);
            }
        }
        None
    }

    fn value(&mut self) -> Result<Value, Error> {
        let c = match self.skip_ws() {
            Some(c) => c,
            None => return Err(self.peek_error(EOF_VALUE)),
        };
        match c {
            b'n' => {
                self.i += 1;
                self.ident(&[b'u', b'l', b'l'])?;
                Ok(Value::Null)
            }
            b't' => {
                self.i += 1;
                self.ident(&[b'r', b'u', b'e'])?;
                Ok(Value::Bool(true))
            }
            b'f' => {
                self.i += 1;
                self.ident(&[b'a', b'l', b's', b'e'])?;
                Ok(Value::Bool(false))
            }
            b'-' => {
                self.i += 1;
                Ok(Value::Number(self.integer(false)?))
            }
            b'0'..=b'9' => Ok(Value::Number(self.integer(true)?)),
            b'"' => {
                self.i += 1;
                Ok(Value::String(self.string()?))
            }
            b'[' => {
                self.enter()?;
                self.i += 1;
                let v = self.array();
                self.depth += 1;
                Ok(Value::Array(v?))
            }
            b'{' => {
                self.enter()?;
                self.i += 1;
                let v = self.object();
                self.depth += 1;
                Ok(Value::Object(v?))
            }
            _ => Err(self.peek_error("expected value")),
        }
    }

    fn enter(&mut self) -> Result<(), Error> {
        self.depth -= 1;
        if self.depth == 0 {
            return Err(self.peek_error("recursion limit exceeded"));
        }
        Ok(())
    }

    fn ident(&mut self, rest: &[u8]) -> Result<(), Error> {
        for &expected in rest {
            match self.next_char() {
                None => return Err(self.error(EOF_VALUE)),
                Some(c) => {
                    if c != expected {
                        return Err(self.error("expected ident"));
                    }
                }
            }
        }
        Ok(())
    }

    fn array(&mut self) -> Result<Vec<Value>, Error> {
        let mut out = Vec::new();
        let mut first = true;
        loop {
            let peek = match self.skip_ws() {
                Some(b']') => {
                    self.i += 1;
                    return Ok(out);
                }
                Some(b',') if !first => {
                    self.i += 1;
                    self.skip_ws()
                }
                Some(c) => {
                    if first {
                        first = false;
                        Some(c)
                    } else {
                        return Err(self.peek_error("expected `,` or `]`"));
                    }
                }
                None => return Err(self.peek_error(EOF_LIST)),
            };
            match peek {
                Some(b']') => return Err(self.peek_error("trailing comma")),
                Some(_) => {}
                None => return Err(self.peek_error(EOF_VALUE)),
            }
            out.push(self.value()?);
        }
    }

    fn object(&mut self) -> Result<Map<String, Value>, Error> {
        let mut out = Map::new();
        let mut first = true;
        loop {
            let peek = match self.skip_ws() {
                Some(b'}') => {
                    self.i += 1;
                    return Ok(out);
                }
                Some(b',') if !first => {
                    self.i += 1;
                    self.skip_ws()
                }
                Some(c) => {
                    if first {
                        first = false;
                        Some(c)
                    } else {
                        return Err(self.peek_error("expected `,` or `}`"));
                    }
                }
                None => return Err(self.peek_error(EOF_OBJECT)),
            };
            match peek {
                Some(b'"') => {}
                Some(b'}') => return Err(self.peek_error("trailing comma")),
                Some(_) => return Err(self.peek_error("key must be a string")),
                None => return Err(self.peek_error(EOF_VALUE)),
            }
            self.i += 1;
            let key = self.string()?;
            match self.skip_ws() {
                Some(b':') => self.i += 1,
                Some(_) => return Err(self.peek_error("expected `:`")),
                None => return Err(self.peek_error(EOF_OBJECT)),
            }
            let v = self.value()?;
            out.insert(key, v);
        }
    }

    /// The rest of a string after the opening quote.
    fn string(&mut self) -> Result<String, Error> {
        let mut out = String::new();
        let mut start = self.i;
        loop {
            while self.i < self.b.len() {
                let c = self.b[self.i];
                if c == b'"' || c == b'\\' || c < 0x20 {
                    break;
                }
                self.i += 1;
            }
            if self.i == self.b.len() {
                return Err(self.error(EOF_STRING));
            }
            let c = self.b[self.i];
            if c == b'"' {
                out.push_str(&self.s[start..self.i]);
                self.i += 1;
                return Ok(out);
            } else if c == b'\\' {
                out.push_str(&self.s[start..self.i]);
                self.i += 1;
                self.escape(&mut out)?;
                start = self.i;
            } else {
                self.i += 1;
                return Err(self.error("control character (\\u0000-\\u001F) found while parsing a string"));
            }
        }
    }

    fn escape(&mut self, out: &mut String) -> Result<(), Error> {
        let c = match self.next_char() {
            Some(c) => c,
            None => return Err(self.error(EOF_STRING)),
        };
        match c {
            b'"' => out.push('"'),
            b'\\' => out.push('\\'),
            b'/' => out.push('/'),
            b'b' => out.push('\u{8}'),
            b'f' => out.push('\u{c}'),
            b'n' => out.push('\n'),
            b'r' => out.push('\r'),
            b't' => out.push('\t'),
            b'u' => return self.unicode_escape(out),
            _ => return Err(self.error("invalid escape")),
        }
        Ok(())
    }

    fn hex4(&mut self) -> Result<u32, Error> {
        if self.i + 4 > self.b.len() {
            self.i = self.b.len();
            return Err(self.error(EOF_STRING));
        }
        let mut n = 0u32;
        let mut ok = true;
        for k in 0..4 {
            let c = self.b[self.i + k];
            let d = match c {
                b'0'..=b'9' => (c - b'0') as u32,
                b'a'..=b'f' => (c - b'a' + 10) as u32,
                b'A'..=b'F' => (c - b'A' + 10) as u32,
                _ => {
                    ok = false;
                    0
                }
            };
            n = n * 16 + d;
        }
        self.i += 4;
        if !ok {
            return Err(self.error("invalid escape"));
        }
        Ok(n)
    }

    fn unicode_escape(&mut self, out: &mut String) -> Result<(), Error> {
        let n = self.hex4()?;
        if (0xDC00..=0xDFFF).contains(&n) {
            return Err(self.error("lone leading surrogate in hex escape"));
        }
        if !(0xD800..=0xDBFF).contains(&n) {
            out.push(char::from_u32(n).unwrap_or('\u{fffd}'));
            return Ok(());
        }
        match self.peek() {
            Some(b'\\') => self.i += 1,
            Some(_) => {
                self.i += 1;
                return Err(self.error("unexpected end of hex escape"));
            }
            None => return Err(self.error(EOF_STRING)),
        }
        match self.peek() {
            Some(b'u') => self.i += 1,
            Some(_) => {
                self.i += 1;
                return Err(self.error("unexpected end of hex escape"));
            }
            None => return Err(self.error(EOF_STRING)),
        }
        let n2 = self.hex4()?;
        if !(0xDC00..=0xDFFF).contains(&n2) {
            return Err(self.error("lone leading surrogate in hex escape"));
        }
        let c = (((n - 0xD800) << 10) | (n2 - 0xDC00)) + 0x10000;
        out.push(char::from_u32(c).unwrap_or('\u{fffd}'));
        Ok(())
    }

    // numbers, as serde_json's `parse_integer` & co.

    fn integer(&mut self, positive: bool) -> Result<Number, Error> {
        let c = match self.next_char() {
            Some(c) => c,
            None => return Err(self.error(EOF_VALUE)),
        };
        if c == b'0' {
            if self.peek_or_null().is_ascii_digit() {
                return Err(self.peek_error("invalid number"));
            }
            return self.number(positive, 0);
        }
        if !c.is_ascii_digit() {
            return Err(self.error("invalid number"));
        }
        let mut significand = (c - b'0') as u64;
        loop {
            let c = self.peek_or_null();
            if !c.is_ascii_digit() {
                return self.number(positive, significand);
            }
            let digit = (c - b'0') as u64;
            if overflows(significand, digit) {
                let f = self.long_integer(positive, significand)?;
                return Ok(Number { n: N::Float(f) });
            }
            self.i += 1;
            significand = significand * 10 + digit;
        }
    }

    fn number(&mut self, positive: bool, significand: u64) -> Result<Number, Error> {
        let c = self.peek_or_null();
        if c == b'.' {
            return Ok(Number { n: N::Float(self.decimal(positive, significand, 0)?) });
        }
        if c == b'e' || c == b'E' {
            return Ok(Number { n: N::Float(self.exponent(positive, significand, 0)?) });
        }
        if positive {
            return Ok(Number { n: N::PosInt(significand) });
        }
        let neg = (significand as i64).wrapping_neg();
        if neg >= 0 {
            Ok(Number { n: N::Float(-(significand as f64)) })
        } else {
            Ok(Number { n: N::NegInt(neg) })
        }
    }

    fn long_integer(&mut self, positive: bool, significand: u64) -> Result<f64, Error> {
        let mut exponent = 0i32;
        loop {
            let c = self.peek_or_null();
            if c.is_ascii_digit() {
                self.i += 1;
                exponent += 1;
            } else if c == b'.' {
                return self.decimal(positive, significand, exponent);
            } else if c == b'e' || c == b'E' {
                return self.exponent(positive, significand, exponent);
            } else {
                return self.from_parts(positive, significand, exponent);
            }
        }
    }

    fn decimal(&mut self, positive: bool, significand: u64, exp_before: i32) -> Result<f64, Error> {
        self.i += 1;
        let mut significand = significand;
        let mut exp_after = 0i32;
        loop {
            let c = self.peek_or_null();
            if !c.is_ascii_digit() {
                break;
            }
            let digit = (c - b'0') as u64;
            if overflows(significand, digit) {
                // ignore the digits that do not fit
                while self.peek_or_null().is_ascii_digit() {
                    self.i += 1;
                }
                let e = exp_before + exp_after;
                let c = self.peek_or_null();
                if c == b'e' || c == b'E' {
                    return self.exponent(positive, significand, e);
                }
                return self.from_parts(positive, significand, e);
            }
            self.i += 1;
            significand = significand * 10 + digit;
            exp_after -= 1;
        }
        if exp_after == 0 {
            return match self.peek() {
                Some(_) => Err(self.peek_error("invalid number")),
                None => Err(self.peek_error(EOF_VALUE)),
            };
        }
        let e = exp_before + exp_after;
        let c = self.peek_or_null();
        if c == b'e' || c == b'E' {
            return self.exponent(positive, significand, e);
        }
        self.from_parts(positive, significand, e)
    }

    fn exponent(&mut self, positive: bool, significand: u64, starting: i32) -> Result<f64, Error> {
        self.i += 1;
        let mut positive_exp = true;
        match self.peek_or_null() {
            b'+' => self.i += 1,
            b'-' => {
                self.i += 1;
                positive_exp = false;
            }
            _ => {}
        }
        let c = match self.next_char() {
            Some(c) => c,
            None => return Err(self.error(EOF_VALUE)),
        };
        if !c.is_ascii_digit() {
            return Err(self.error("invalid number"));
        }
        let mut exp = (c - b'0') as i32;
        loop {
            let c = self.peek_or_null();
            if !c.is_ascii_digit() {
                break;
            }
            self.i += 1;
            let digit = (c - b'0') as i32;
            if exp >= i32::MAX / 10 && (exp > i32::MAX / 10 || digit > i32::MAX % 10) {
                if significand != 0 && positive_exp {
                    return Err(self.error("number out of range"));
                }
                while self.peek_or_null().is_ascii_digit() {
                    self.i += 1;
                }
                return Ok(if positive { 0.0 } else { -0.0 });
            }
            exp = exp * 10 + digit;
        }
        let e = if positive_exp { starting.saturating_add(exp) } else { starting.saturating_sub(exp) };
        self.from_parts(positive, significand, e)
    }

    fn from_parts(&mut self, positive: bool, significand: u64, exponent: i32) -> Result<f64, Error> {
        let mut f = significand as f64;
        let mut exponent = exponent;
        loop {
            let a = exponent.unsigned_abs();
            if a <= 308 {
                let pow = pow10(a as i32);
                if exponent >= 0 {
                    f *= pow;
                    if f.is_infinite() {
                        return Err(self.error("number out of range"));
                    }
                } else {
                    f /= pow;
                }
                break;
            }
            if f == 0.0 {
                break;
            }
            if exponent >= 0 {
                return Err(self.error("number out of range"));
            }
            f /= 1e308;
            exponent += 308;
        }
        Ok(if positive { f } else { -f })
    }
}

/// `significand * 10 + digit` would not fit in a `u64`.
fn overflows(significand: u64, digit: u64) -> bool {
    significand >= u64::MAX / 10 && (significand > u64::MAX / 10 || digit > u64::MAX % 10)
}

/// `10^e` for `0 <= e <= 308` (the literal, exactly as serde_json's table).
fn pow10(e: i32) -> f64 {
    format!("1e{}", e).parse::<f64>().unwrap_or(1.0)
}

/// Things `from_str` can produce.
pub trait Deserialize: Sized {
    fn from_json_value(v: Value) -> Result<Self, Error>;
}

impl Deserialize for Value {
    fn from_json_value(v: Value) -> Result<Value, Error> {
        Ok(v)
    }
}

/// Parse a JSON document.
pub fn from_str<T: Deserialize>(s: &str) -> Result<T, Error> {
    let mut p = Parser { s, b: s.as_bytes(), i: 0, depth: 128 };
    let v = p.value()?;
    if p.skip_ws().is_some() {
        return Err(p.peek_error("trailing characters"));
    }
    T::from_json_value(v)
}

// ------------------------------------------------------------------ writer

fn write_str_escaped(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_compact(v: &Value, out: &mut String) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => write_str_escaped(s, out),
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_compact(x, out);
            }
            out.push(']');
        }
        Value::Object(m) => {
            out.push('{');
            for (i, (k, x)) in m.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_str_escaped(k, out);
                out.push(':');
                write_compact(x, out);
            }
            out.push('}');
        }
    }
}

fn indent(out: &mut String, n: usize) {
    for _ in 0..n {
        out.push_str("  ");
    }
}

fn write_pretty(v: &Value, out: &mut String, level: usize) {
    match v {
        Value::Array(a) => {
            if a.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push_str("[\n");
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push_str(",\n");
                }
                indent(out, level + 1);
                write_pretty(x, out, level + 1);
            }
            out.push('\n');
            indent(out, level);
            out.push(']');
        }
        Value::Object(m) => {
            if m.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push_str("{\n");
            for (i, (k, x)) in m.iter().enumerate() {
                if i > 0 {
                    out.push_str(",\n");
                }
                indent(out, level + 1);
                write_str_escaped(k, out);
                out.push_str(": ");
                write_pretty(x, out, level + 1);
            }
            out.push('\n');
            indent(out, level);
            out.push('}');
        }
        other => write_compact(other, out),
    }
}

/// Things `to_string` / `to_value` accept.
pub trait Serialize {
    fn to_json_value(&self) -> Value;
}

impl Serialize for Value {
    fn to_json_value(&self) -> Value {
        self.clone()
    }
}
impl Serialize for bool {
    fn to_json_value(&self) -> Value {
        Value::Bool(*self)
    }
}
impl Serialize for i32 {
    fn to_json_value(&self) -> Value {
        Value::from(*self as i64)
    }
}
impl Serialize for i64 {
    fn to_json_value(&self) -> Value {
        Value::from(*self)
    }
}
impl Serialize for u8 {
    fn to_json_value(&self) -> Value {
        Value::from(*self as u64)
    }
}
impl Serialize for u32 {
    fn to_json_value(&self) -> Value {
        Value::from(*self as u64)
    }
}
impl Serialize for u64 {
    fn to_json_value(&self) -> Value {
        Value::from(*self)
    }
}
impl Serialize for usize {
    fn to_json_value(&self) -> Value {
        Value::from(*self as u64)
    }
}
impl Serialize for f64 {
    fn to_json_value(&self) -> Value {
        Value::from(*self)
    }
}
impl Serialize for str {
    fn to_json_value(&self) -> Value {
        Value::String(self.to_string())
    }
}
impl Serialize for String {
    fn to_json_value(&self) -> Value {
        Value::String(self.clone())
    }
}
impl<T: Serialize> Serialize for Vec<T> {
    fn to_json_value(&self) -> Value {
        Value::Array(self.iter().map(|x| x.to_json_value()).collect())
    }
}
impl<T: Serialize> Serialize for Option<T> {
    fn to_json_value(&self) -> Value {
        match self {
            Some(x) => x.to_json_value(),
            None => Value::Null,
        }
    }
}
impl<T: Serialize> Serialize for BTreeMap<String, T> {
    fn to_json_value(&self) -> Value {
        let mut m = Map::new();
        for (k, x) in self.iter() {
            m.insert(k.clone(), x.to_json_value());
        }
        Value::Object(m)
    }
}
impl<T: Serialize + ?Sized> Serialize for &T {
    fn to_json_value(&self) -> Value {
        (**self).to_json_value()
    }
}

/// Convert to a `Value`.
pub fn to_value<T: Serialize>(value: T) -> Result<Value, Error> {
    Ok(value.to_json_value())
}

/// Compact JSON text.
pub fn to_string<T: Serialize + ?Sized>(value: &T) -> Result<String, Error> {
    let mut out = String::new();
    write_compact(&value.to_json_value(), &mut out);
    Ok(out)
}

/// JSON text indented by two spaces.
pub fn to_string_pretty<T: Serialize + ?Sized>(value: &T) -> Result<String, Error> {
    let mut out = String::new();
    write_pretty(&value.to_json_value(), &mut out, 0);
    Ok(out)
}
