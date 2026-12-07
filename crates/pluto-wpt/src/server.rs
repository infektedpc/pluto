//! The runner's own test server (record 126).
//!
//! WPT's own server (`wpt serve`, wptserve) is the full-fidelity
//! option: it generates `.any.js` variants, applies `.headers`
//! files, and serves HTTPS and the `web-platform.test` subdomains.
//! This server is the documented equivalent for the first run: it
//! serves the checkout root over plain HTTP on localhost, with two
//! additions WPT's own server does with `--inject-script`:
//!
//! * it injects `<script src="/resources/pluto-wpt-collector.js">`
//!   immediately after the `<script src=".../testharness.js">` tag
//!   of every `.html` response that loads testharness.js — the
//!   collector must run after testharness.js defines
//!   `add_completion_callback` and before any test code, and
//!   document order is the only guarantee;
//! * it serves the collector script itself at that path (the script
//!   is the runner's, not part of the checkout).
//!
//! Limits, stated plainly: no `.any.js` variant generation, no
//! `.headers` files, no HTTPS, no subdomains (`/etc/hosts` is not
//! writable in the sandbox, so `web-platform.test` never resolves
//! there). Tests that need any of those are outside the runnable
//! subset by construction.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

use crate::collector::{COLLECTOR_JS, COLLECTOR_PATH};

/// The marker the injector looks for: a script tag loading
/// testharness.js. Any relative or absolute path form counts.
const TESTHARNESS_MARKER: &[u8] = b"testharness.js";

/// Insert the collector script tag immediately after the closing
/// `</script>` of the script tag that loads testharness.js. Returns
/// the content unchanged when there is no such tag (not a
/// testharness page) — injection is inert for other pages.
pub fn inject_collector(html: &[u8]) -> Vec<u8> {
    let Some(marker) = find_subslice(html, TESTHARNESS_MARKER) else {
        return html.to_vec();
    };
    // The `<script` that opens the tag containing the marker.
    let has_open_tag = html[..marker]
        .windows(b"<script".len())
        .any(|w| w.eq_ignore_ascii_case(b"<script"));
    if !has_open_tag {
        return html.to_vec();
    }
    // The `</script>` that closes that tag, after the marker.
    let Some(close) = find_subslice(&html[marker..], b"</script>") else {
        return html.to_vec();
    };
    let insert_at = marker + close + b"</script>".len();
    let tag = format!("\n<script src=\"{COLLECTOR_PATH}\"></script>").into_bytes();
    let mut out = Vec::with_capacity(html.len() + tag.len());
    out.extend_from_slice(&html[..insert_at]);
    out.extend_from_slice(&tag);
    out.extend_from_slice(&html[insert_at..]);
    out
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|w| w == needle)
}

/// Content-Type by extension. testharness.js must arrive as
/// JavaScript and test pages as HTML, or the browser refuses them.
pub fn content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()) {
        Some("html") | Some("htm") => "text/html; charset=utf-8",
        Some("js") | Some("mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json",
        Some("png") => "image/png",
        Some("gif") => "image/gif",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("svg") => "image/svg+xml",
        Some("txt") => "text/plain; charset=utf-8",
        Some("xml") => "text/xml; charset=utf-8",
        Some("wasm") => "application/wasm",
        _ => "application/octet-stream",
    }
}

/// A running server over a WPT checkout root.
pub struct WptServer {
    root: Arc<PathBuf>,
    addr: SocketAddr,
    handle: JoinHandle<()>,
}

impl WptServer {
    /// Bind on 127.0.0.1:`port` (`0` picks a free port) and start
    /// serving `root`. The server runs until [`WptServer::shutdown`].
    pub async fn serve(root: PathBuf, port: u16) -> std::io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", port)).await?;
        let addr = listener.local_addr()?;
        let root = Arc::new(root);
        let handle = tokio::spawn(serve_loop(listener, Arc::clone(&root)));
        Ok(Self { root, addr, handle })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// `http://127.0.0.1:port/<test-path>` for a test file.
    pub fn url_for(&self, test_path: &str) -> String {
        format!("http://127.0.0.1:{}/{}", self.addr.port(), test_path)
    }

    pub fn shutdown(self) {
        self.handle.abort();
        let _ = &self.root;
    }
}

async fn serve_loop(listener: TcpListener, root: Arc<PathBuf>) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let root = Arc::clone(&root);
        tokio::spawn(async move {
            handle_connection(stream, &root).await;
        });
    }
}

async fn handle_connection(mut stream: TcpStream, root: &Path) {
    // Read until the end of the headers (or 64 KiB, whichever
    // comes first); this server only serves GETs.
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk).await {
            Ok(0) => return,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() > 65536 {
                    break;
                }
            }
            Err(_) => return,
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.lines();
    let Some(request_line) = lines.next() else {
        return;
    };
    let mut parts = request_line.split_whitespace();
    let (method, raw_path) = (parts.next().unwrap_or(""), parts.next().unwrap_or("/"));
    if method != "GET" {
        write_response(&mut stream, 405, "text/plain", b"method not allowed").await;
        return;
    }
    let path = raw_path.split('?').next().unwrap_or("/");
    if path == COLLECTOR_PATH {
        write_response(&mut stream, 200, "text/javascript; charset=utf-8", COLLECTOR_JS.as_bytes())
            .await;
        return;
    }
    let decoded = url_decode(path);
    // Reject escapes out of the checkout root.
    let mut full = root.to_path_buf();
    for part in decoded.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            write_response(&mut stream, 403, "text/plain", b"forbidden").await;
            return;
        }
        full.push(part);
    }
    match tokio::fs::read(&full).await {
        Ok(bytes) => {
            let is_html = full.extension().and_then(|e| e.to_str()) == Some("html");
            let body = if is_html {
                inject_collector(&bytes)
            } else {
                bytes
            };
            write_response(&mut stream, 200, content_type(&full), &body).await;
        }
        Err(_) => {
            write_response(&mut stream, 404, "text/plain", b"not found").await;
        }
    }
}

fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(b) = u8::from_str_radix(&s[i + 1..i + 3], 16)
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

async fn write_response(stream: &mut TcpStream, status: u16, ctype: &str, body: &[u8]) {
    let reason = match status {
        200 => "OK",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "OK",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(body).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record126_inject_after_testharness_tag() {
        let html = br#"<!doctype html><title>t</title>
<script src="/resources/testharness.js"></script>
<script src="/resources/testharnessreport.js"></script>
<script>test(function() {}, "x");</script>"#;
        let out = inject_collector(html);
        let text = String::from_utf8_lossy(&out);
        let th = text.find("testharness.js").unwrap();
        let inj = text.find(COLLECTOR_PATH).unwrap();
        let report = text.find("testharnessreport.js").unwrap();
        // Collector lands after the testharness tag and before the
        // report tag and the test body — document order preserved.
        assert!(th < inj && inj < report);
        assert_eq!(text.matches(COLLECTOR_PATH).count(), 1);
    }

    #[test]
    fn record126_inject_skips_non_testharness_pages() {
        let html = b"<html><head><title>plain</title></head><body>hi</body></html>";
        assert_eq!(inject_collector(html), html.to_vec());
        // A relative testharness path counts too.
        let rel = b"<script src=\"../resources/testharness.js\"></script><p>x</p>";
        let out = String::from_utf8_lossy(&inject_collector(rel)).into_owned();
        assert!(out.contains(COLLECTOR_PATH));
    }

    #[test]
    fn record126_content_types() {
        assert!(content_type(Path::new("a.html")).starts_with("text/html"));
        assert!(content_type(Path::new("a.js")).starts_with("text/javascript"));
        assert!(content_type(Path::new("a.css")).starts_with("text/css"));
        assert!(content_type(Path::new("a.png")).starts_with("image/png"));
    }

    #[tokio::test]
    async fn record126_server_serves_and_injects() {
        let root = std::env::temp_dir().join("pluto-wpt-server-test");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("resources")).unwrap();
        std::fs::write(
            root.join("t.html"),
            "<script src=\"/resources/testharness.js\"></script><p>hi</p>",
        )
        .unwrap();
        std::fs::write(root.join("resources/testharness.js"), "/* harness */").unwrap();
        let server = WptServer::serve(root.clone(), 0).await.expect("binds");
        let port = server.addr().port();

        let get = async |path: &str| -> String {
            let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            s.write_all(format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes())
                .await
                .unwrap();
            let mut buf = Vec::new();
            s.read_to_end(&mut buf).await.unwrap();
            String::from_utf8_lossy(&buf).into_owned()
        };
        let page = get("/t.html").await;
        assert!(page.contains("200 OK"));
        assert!(page.contains(COLLECTOR_PATH));
        let collector = get(COLLECTOR_PATH).await;
        assert!(collector.contains("add_completion_callback"));
        let missing = get("/nope.html").await;
        assert!(missing.contains("404"));
        let escape = get("/../secret").await;
        assert!(escape.contains("403"));
        server.shutdown();
        let _ = std::fs::remove_dir_all(&root);
    }
}
