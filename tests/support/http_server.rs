//! The local HTTP test server of the battery and mode tests
//! (`tests/batteries.rs`, `hrust-cli/tests/modes.rs`).

/// A small HTTP/1.1 test server: one request per connection, `Connection: close`.
/// `/404` -> 404, `/chunked` -> a chunked body, `/redirect` -> 302 to `/hello`,
/// `/close` -> a body ended by closing the connection, otherwise 200 with an
/// echo of the method, target, `content-type` / `x-*` headers and the body.
pub fn server() -> String {
    use std::io::{Read, Write};
    static URL: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    URL.get_or_init(|| {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let mut s = match s {
                    Ok(s) => s,
                    Err(_) => continue,
                };
                std::thread::spawn(move || {
                    let mut data = Vec::new();
                    let mut buf = [0u8; 8192];
                    let (head, body) = loop {
                        let n = s.read(&mut buf).unwrap_or(0);
                        data.extend_from_slice(&buf[..n]);
                        let t = String::from_utf8_lossy(&data).to_string();
                        if let Some(i) = t.find("\r\n\r\n") {
                            let cl = t[..i]
                                .lines()
                                .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                                .unwrap_or(0);
                            if data.len() >= i + 4 + cl || n == 0 {
                                break (t[..i].to_string(), String::from_utf8_lossy(&data[i + 4..]).to_string());
                            }
                        } else if n == 0 {
                            return;
                        }
                    };
                    let mut lines = head.lines();
                    let first = lines.next().unwrap_or("").to_string();
                    let target = first.split(' ').nth(1).unwrap_or("/").to_string();
                    let mut echo = format!("{}\n", first);
                    let mut hs: Vec<String> = lines
                        .filter(|l| {
                            let k = l.to_ascii_lowercase();
                            k.starts_with("content-type:") || k.starts_with("x-") || k.starts_with("content-length:")
                        })
                        .map(|l| l.to_ascii_lowercase())
                        .collect();
                    hs.sort();
                    for h in hs {
                        echo.push_str(&h);
                        echo.push('\n');
                    }
                    echo.push_str(&format!("body={}", body));
                    let resp = if target.starts_with("/404") {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nnot found".to_string()
                    } else if target.starts_with("/chunked") {
                        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n7\r\nHello, \r\n8\r\nchunked \r\n6\r\nworld!\r\n0\r\n\r\n".to_string()
                    } else if target.starts_with("/redirect") {
                        "HTTP/1.1 302 Found\r\nLocation: /hello?from=redirect\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    } else if target.starts_with("/close") {
                        "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nread until close".to_string()
                    } else {
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nX-Test: yes\r\nContent-Type: text/plain; charset=utf-8\r\nConnection: close\r\n\r\n{}",
                            echo.len(),
                            echo
                        )
                    };
                    let _ = s.write_all(resp.as_bytes());
                });
            }
        });
        format!("http://127.0.0.1:{}", port)
    })
    .clone()
}
