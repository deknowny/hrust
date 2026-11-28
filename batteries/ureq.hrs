// ureq battery: a blocking HTTP/1.1 client, a subset of the ureq 2.x API
// written in the hrust subset on `std::net::TcpStream` (so `--allow-net`
// applies to every connection). `get`/`post`/`put`/`delete`/`head`/`patch`/
// `request`, `Request::set`/`query`/`call`/`send_string`/`send_bytes`,
// `Response::status`/`status_text`/`header`/`headers_names`/`content_type`/
// `charset`/`get_url`/`into_string`; 4xx/5xx are `Error::Status(code, response)`.
// Redirects of GET/HEAD are followed (up to 5); `Content-Length`, chunked and
// read-to-close bodies. `https://` connects through the leaf primitive
// `hrust_rt::tls_connect` (the host's TLS: rustls in hrust-cli and in native
// builds; `--allow-net` applies the same way).

use std::fmt;
use std::io::{Read, Write};
use std::net::TcpStream;

const USER_AGENT: &str = "ureq/2.12.1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    InvalidUrl,
    UnknownScheme,
    Dns,
    ConnectionFailed,
    TooManyRedirects,
    BadStatus,
    BadHeader,
    Io,
    HTTP,
}

impl ErrorKind {
    fn describe(&self) -> &'static str {
        match self {
            ErrorKind::InvalidUrl => "Bad URL",
            ErrorKind::UnknownScheme => "Unknown Scheme",
            ErrorKind::Dns => "Dns Failed",
            ErrorKind::ConnectionFailed => "Connection Failed",
            ErrorKind::TooManyRedirects => "Too Many Redirects",
            ErrorKind::BadStatus => "Bad Status",
            ErrorKind::BadHeader => "Bad Header",
            ErrorKind::Io => "Network Error",
            ErrorKind::HTTP => "HTTP status error",
        }
    }
}

#[derive(Debug)]
pub struct Transport {
    kind: ErrorKind,
    message: String,
    url: String,
}

impl Transport {
    pub fn kind(&self) -> ErrorKind {
        self.kind
    }
    pub fn message(&self) -> Option<&str> {
        if self.message.is_empty() {
            None
        } else {
            Some(&self.message)
        }
    }
}

impl fmt::Display for Transport {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        if !self.url.is_empty() {
            write!(f, "{}: ", self.url)?;
        }
        f.write_str(self.kind.describe())?;
        if !self.message.is_empty() {
            write!(f, ": {}", self.message)?;
        }
        Ok(())
    }
}

#[derive(Debug)]
pub enum Error {
    Status(u16, Response),
    Transport(Transport),
}

impl Error {
    pub fn kind(&self) -> ErrorKind {
        match self {
            Error::Status(_, _) => ErrorKind::HTTP,
            Error::Transport(t) => t.kind,
        }
    }
    pub fn into_response(self) -> Option<Response> {
        match self {
            Error::Status(_, r) => Some(r),
            Error::Transport(_) => None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Status(code, r) => write!(f, "{}: status code {}", r.url, code),
            Error::Transport(t) => write!(f, "{}", t),
        }
    }
}

fn transport(kind: ErrorKind, message: String, url: &str) -> Error {
    Error::Transport(Transport { kind, message, url: url.to_string() })
}

// ------------------------------------------------------------------ URLs

struct Url {
    tls: bool,
    host: String,
    port: u16,
    /// path and query, starting with `/`
    target: String,
    /// `host` or `host:port` (non-default port), for the `Host` header
    authority: String,
}

fn parse_url(url: &str) -> Result<Url, Error> {
    let rest = match url.split_once("://") {
        Some((scheme, rest)) => {
            let scheme = scheme.to_ascii_lowercase();
            if scheme != "http" && scheme != "https" {
                return Err(transport(ErrorKind::UnknownScheme, format!("unknown scheme: {}", scheme), url));
            }
            (scheme == "https", rest)
        }
        None => {
            return Err(Error::Transport(Transport {
                kind: ErrorKind::InvalidUrl,
                message: "failed to parse URL: RelativeUrlWithoutBase: relative URL without a base".to_string(),
                url: String::new(),
            }))
        }
    };
    let (tls, rest) = rest;
    let default_port = if tls { 443 } else { 80 };
    let (auth, target) = match rest.find(|c: char| c == '/' || c == '?' || c == '#') {
        Some(i) => (&rest[..i], rest[i..].to_string()),
        None => (rest, "/".to_string()),
    };
    let target = match target.split_once('#') {
        Some((t, _)) => t.to_string(),
        None => target,
    };
    let target = if target.starts_with('?') { format!("/{}", target) } else { target };
    let auth = match auth.rsplit_once('@') {
        Some((_, a)) => a,
        None => auth,
    };
    let (host, port) = match auth.rsplit_once(':') {
        Some((h, p)) if !h.is_empty() && !p.contains(']') => match p.parse::<u16>() {
            Ok(n) => (h.to_string(), n),
            Err(_) => return Err(transport(ErrorKind::InvalidUrl, "failed to parse URL: InvalidPort: invalid port number".to_string(), "")),
        },
        _ => (auth.to_string(), default_port),
    };
    if host.is_empty() {
        return Err(transport(ErrorKind::InvalidUrl, "failed to parse URL: EmptyHost: empty host".to_string(), ""));
    }
    let host = host.to_ascii_lowercase();
    let authority = if port == default_port { host.clone() } else { format!("{}:{}", host, port) };
    Ok(Url { tls, host, port, target, authority })
}

/// `application/x-www-form-urlencoded` (space as `+`), as the url crate.
fn form_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b == b'*' || b == b'-' || b == b'.' || b == b'_' {
            out.push(b as char);
        } else if b == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

// ------------------------------------------------------------------ request

#[derive(Debug, Clone)]
pub struct Request {
    method: String,
    url: String,
    headers: Vec<(String, String)>,
    query: Vec<(String, String)>,
}

pub fn request(method: &str, path: &str) -> Request {
    Request { method: method.to_string(), url: path.to_string(), headers: Vec::new(), query: Vec::new() }
}
pub fn get(path: &str) -> Request {
    request("GET", path)
}
pub fn post(path: &str) -> Request {
    request("POST", path)
}
pub fn put(path: &str) -> Request {
    request("PUT", path)
}
pub fn delete(path: &str) -> Request {
    request("DELETE", path)
}
pub fn head(path: &str) -> Request {
    request("HEAD", path)
}
pub fn patch(path: &str) -> Request {
    request("PATCH", path)
}

impl Request {
    /// Set a header (replacing one of the same name).
    pub fn set(self, header: &str, value: &str) -> Request {
        let mut r = self;
        r.headers.retain(|h| !h.0.eq_ignore_ascii_case(header));
        r.headers.push((header.to_string(), value.to_string()));
        r
    }
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|h| h.0.eq_ignore_ascii_case(name)).map(|h| h.1.as_str())
    }
    pub fn query(self, param: &str, value: &str) -> Request {
        let mut r = self;
        r.query.push((param.to_string(), value.to_string()));
        r
    }
    pub fn method(&self) -> &str {
        &self.method
    }
    pub fn url(&self) -> &str {
        &self.url
    }

    fn full_url(&self) -> String {
        if self.query.is_empty() {
            return self.url.clone();
        }
        let mut u = self.url.clone();
        u.push(if u.contains('?') { '&' } else { '?' });
        let parts: Vec<String> = self.query.iter().map(|(k, v)| format!("{}={}", form_encode(k), form_encode(v))).collect();
        u.push_str(&parts.join("&"));
        u
    }

    pub fn call(self) -> Result<Response, Error> {
        self.send(None)
    }

    pub fn send_string(self, data: &str) -> Result<Response, Error> {
        let body = data.as_bytes().to_vec();
        self.send(Some(body))
    }

    pub fn send_bytes(self, data: &[u8]) -> Result<Response, Error> {
        self.send(Some(data.to_vec()))
    }

    fn send(self, body: Option<Vec<u8>>) -> Result<Response, Error> {
        let mut url = self.full_url();
        let mut method = self.method.clone();
        let mut body = body;
        for _ in 0..6 {
            let resp = exchange(&method, &url, &self.headers, &body)?;
            let redirect = matches!(resp.status, 301 | 302 | 303 | 307 | 308);
            let follow = redirect && (method == "GET" || method == "HEAD" || resp.status == 303);
            if !follow {
                if resp.status >= 400 {
                    return Err(Error::Status(resp.status, resp));
                }
                return Ok(resp);
            }
            let loc = match resp.header("location") {
                Some(l) => l.to_string(),
                None => return Ok(resp),
            };
            url = join_url(&url, &loc);
            if resp.status == 303 {
                method = "GET".to_string();
                body = None;
            }
        }
        Err(transport(ErrorKind::TooManyRedirects, String::new(), &url))
    }
}

/// Resolve `loc` (absolute, `/path` or relative) against `base`.
fn join_url(base: &str, loc: &str) -> String {
    if loc.contains("://") {
        return loc.to_string();
    }
    let (scheme, rest) = base.split_once("://").unwrap_or(("http", base));
    let auth_end = rest.find('/').unwrap_or(rest.len());
    let auth = &rest[..auth_end];
    if loc.starts_with('/') {
        return format!("{}://{}{}", scheme, auth, loc);
    }
    let path = &rest[auth_end..];
    let path = path.split('?').next().unwrap_or("/");
    let dir = match path.rfind('/') {
        Some(i) => &path[..i + 1],
        None => "/",
    };
    format!("{}://{}{}{}", scheme, auth, dir, loc)
}

fn io_transport(e: std::io::Error, url: &str) -> Error {
    transport(ErrorKind::Io, e.to_string(), url)
}

/// A connection: plain TCP, or TLS on a handle of the leaf primitives.
struct Conn {
    tcp: Option<TcpStream>,
    tls: u64,
}

impl Conn {
    fn open(u: &Url) -> Result<Conn, std::io::Error> {
        if u.tls {
            let h = hrust_rt::tls_connect(u.host.clone(), u.port, 0)?;
            Ok(Conn { tcp: None, tls: h })
        } else {
            let s = TcpStream::connect((u.host.as_str(), u.port))?;
            Ok(Conn { tcp: Some(s), tls: 0 })
        }
    }

    fn read(&mut self, buf: &mut [u8]) -> Result<usize, std::io::Error> {
        match &mut self.tcp {
            Some(s) => s.read(buf),
            None => {
                let data = hrust_rt::tcp_read(self.tls, buf.len())?;
                for (i, b) in data.iter().enumerate() {
                    buf[i] = *b;
                }
                Ok(data.len())
            }
        }
    }

    fn write_all(&mut self, data: &[u8]) -> Result<(), std::io::Error> {
        match &mut self.tcp {
            Some(s) => s.write_all(data),
            None => hrust_rt::tcp_write(self.tls, data.to_vec()).map(|_| ()),
        }
    }

    fn close(&mut self) {
        match &mut self.tcp {
            Some(s) => {
                let _ = s.shutdown(std::net::Shutdown::Both);
            }
            None => {
                let _ = hrust_rt::tcp_shutdown(self.tls, 2);
                hrust_rt::tcp_close(self.tls);
            }
        }
    }
}

/// One request and its response on a fresh connection.
fn exchange(method: &str, url: &str, headers: &[(String, String)], body: &Option<Vec<u8>>) -> Result<Response, Error> {
    let u = parse_url(url)?;
    let mut stream = match Conn::open(&u) {
        Ok(s) => s,
        Err(e) => return Err(transport(ErrorKind::ConnectionFailed, format!("Connect error: {}", e), url)),
    };
    let mut hs: Vec<(String, String)> =
        vec![("Host".to_string(), u.authority.clone()), ("User-Agent".to_string(), USER_AGENT.to_string()), ("Accept".to_string(), "*/*".to_string())];
    for (k, v) in headers {
        match hs.iter().position(|h| h.0.eq_ignore_ascii_case(k)) {
            Some(p) => hs[p].1 = v.clone(),
            None => hs.push((k.clone(), v.clone())),
        }
    }
    let mut head = format!("{} {} HTTP/1.1\r\n", method, u.target);
    for (k, v) in &hs {
        head.push_str(&format!("{}: {}\r\n", k, v));
    }
    if let Some(b) = body {
        if !headers.iter().any(|h| h.0.eq_ignore_ascii_case("content-length")) {
            head.push_str(&format!("Content-Length: {}\r\n", b.len()));
        }
    }
    head.push_str("\r\n");
    let mut out = head.into_bytes();
    if let Some(b) = body {
        out.extend_from_slice(b);
    }
    if let Err(e) = stream.write_all(&out) {
        return Err(io_transport(e, url));
    }
    let resp = read_response(&mut stream, method == "HEAD", url);
    stream.close();
    resp
}

fn find_crlf2(b: &[u8]) -> Option<usize> {
    if b.len() < 4 {
        return None;
    }
    for i in 0..b.len() - 3 {
        if b[i] == b'\r' && b[i + 1] == b'\n' && b[i + 2] == b'\r' && b[i + 3] == b'\n' {
            return Some(i);
        }
    }
    None
}

fn read_response(stream: &mut Conn, head_only: bool, url: &str) -> Result<Response, Error> {
    let mut data: Vec<u8> = Vec::new();
    let mut buf = vec![0u8; 16384];
    let end = loop {
        if let Some(i) = find_crlf2(&data) {
            break i;
        }
        let n = match stream.read(&mut buf) {
            Ok(n) => n,
            Err(e) => return Err(io_transport(e, url)),
        };
        if n == 0 {
            return Err(transport(ErrorKind::Io, "Connection closed before the response".to_string(), url));
        }
        data.extend_from_slice(&buf[..n]);
    };
    let head = String::from_utf8_lossy(&data[..end]).to_string();
    let mut rest: Vec<u8> = data[end + 4..].to_vec();
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let mut parts = status_line.splitn(3, ' ');
    let version = parts.next().unwrap_or("");
    let status = match parts.next().and_then(|s| s.parse::<u16>().ok()) {
        Some(s) if version.starts_with("HTTP/") => s,
        _ => return Err(transport(ErrorKind::BadStatus, format!("Bad status line: {}", status_line), url)),
    };
    let status_text = parts.next().unwrap_or("").to_string();
    let mut headers: Vec<(String, String)> = Vec::new();
    for l in lines {
        match l.split_once(':') {
            Some((k, v)) => headers.push((k.trim().to_string(), v.trim().to_string())),
            None => return Err(transport(ErrorKind::BadHeader, format!("Bad header: {}", l), url)),
        }
    }
    let get = |name: &str| headers.iter().find(|h| h.0.eq_ignore_ascii_case(name)).map(|h| h.1.clone());
    let body = if head_only || status == 204 || status == 304 {
        Vec::new()
    } else if get("transfer-encoding").is_some_and(|t| t.to_ascii_lowercase().contains("chunked")) {
        read_chunked(stream, rest, url)?
    } else if let Some(n) = get("content-length").and_then(|v| v.parse::<usize>().ok()) {
        while rest.len() < n {
            let k = match stream.read(&mut buf) {
                Ok(k) => k,
                Err(e) => return Err(io_transport(e, url)),
            };
            if k == 0 {
                break;
            }
            rest.extend_from_slice(&buf[..k]);
        }
        rest.truncate(n);
        rest
    } else {
        loop {
            let k = match stream.read(&mut buf) {
                Ok(k) => k,
                Err(e) => return Err(io_transport(e, url)),
            };
            if k == 0 {
                break;
            }
            rest.extend_from_slice(&buf[..k]);
        }
        rest
    };
    Ok(Response { url: url.to_string(), status, status_text, headers, body })
}

fn read_chunked(stream: &mut Conn, start: Vec<u8>, url: &str) -> Result<Vec<u8>, Error> {
    let mut data = start;
    let mut buf = vec![0u8; 16384];
    let mut out = Vec::new();
    let mut pos = 0;
    loop {
        // a size line
        let line_end = loop {
            let mut found = None;
            let mut i = pos;
            while i + 1 < data.len() {
                if data[i] == b'\r' && data[i + 1] == b'\n' {
                    found = Some(i);
                    break;
                }
                i += 1;
            }
            if let Some(i) = found {
                break i;
            }
            let k = match stream.read(&mut buf) {
                Ok(k) => k,
                Err(e) => return Err(io_transport(e, url)),
            };
            if k == 0 {
                return Ok(out);
            }
            data.extend_from_slice(&buf[..k]);
        };
        let size_text = String::from_utf8_lossy(&data[pos..line_end]).to_string();
        let size_text = size_text.split(';').next().unwrap_or("").trim().to_string();
        let size = match usize::from_str_radix(&size_text, 16) {
            Ok(s) => s,
            Err(_) => return Err(transport(ErrorKind::Io, "Bad chunk size".to_string(), url)),
        };
        pos = line_end + 2;
        if size == 0 {
            return Ok(out);
        }
        while data.len() < pos + size + 2 {
            let k = match stream.read(&mut buf) {
                Ok(k) => k,
                Err(e) => return Err(io_transport(e, url)),
            };
            if k == 0 {
                break;
            }
            data.extend_from_slice(&buf[..k]);
        }
        let stop = (pos + size).min(data.len());
        out.extend_from_slice(&data[pos..stop]);
        pos = stop + 2;
    }
}

// ------------------------------------------------------------------ response

pub struct Response {
    url: String,
    status: u16,
    status_text: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Response {
    pub fn get_url(&self) -> &str {
        &self.url
    }
    pub fn status(&self) -> u16 {
        self.status
    }
    pub fn status_text(&self) -> &str {
        &self.status_text
    }
    /// A header by name (case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|h| h.0.eq_ignore_ascii_case(name)).map(|h| h.1.as_str())
    }
    pub fn headers_names(&self) -> Vec<String> {
        self.headers.iter().map(|h| h.0.to_ascii_lowercase()).collect()
    }
    pub fn has(&self, name: &str) -> bool {
        self.header(name).is_some()
    }
    pub fn content_type(&self) -> &str {
        match self.header("content-type") {
            Some(ct) => ct.split(';').next().unwrap_or("").trim(),
            None => "text/plain",
        }
    }
    pub fn charset(&self) -> &str {
        match self.header("content-type") {
            Some(ct) => match ct.split(';').map(|p| p.trim()).find(|p| p.to_ascii_lowercase().starts_with("charset=")) {
                Some(p) => p[8..].trim_matches('"'),
                None => "utf-8",
            },
            None => "utf-8",
        }
    }
    pub fn into_string(self) -> Result<String, std::io::Error> {
        match String::from_utf8(self.body) {
            Ok(s) => Ok(s),
            Err(_) => Err(hrust_rt::io_error("InvalidData".to_string(), "stream did not contain valid UTF-8".to_string())),
        }
    }
}

impl fmt::Debug for Response {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Response[status: {}, status_text: {}, url: {}]", self.status, self.status_text, self.url)
    }
}
