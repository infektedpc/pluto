//! HTTP proxy support (record 174, site-loading round).
//!
//! Pluto previously spoke only direct TCP: on any network that
//! reaches the internet solely through an HTTP proxy (corporate
//! networks, some sandboxes) every navigation died with
//! `client error (Connect)` and no page ever loaded. That was
//! also why live-site diagnosis from the sandbox was impossible:
//! the sandbox egresses through a proxy, Pluto ignored it.
//!
//! Configuration is the environment, curl-style, read once per
//! process: `HTTPS_PROXY`/`https_proxy`, `HTTP_PROXY`/
//! `http_proxy`, `ALL_PROXY`/`all_proxy`, `NO_PROXY`/`no_proxy`
//! (matching and parsing by hyper-util's `Matcher`, the same
//! rules curl uses, including the CGI `HTTP_PROXY` guard).
//! There is no settings UI yet; the env is the configuration,
//! stated honestly in the README.
//!
//! Wire behaviour per scheme:
//! - `https:` — HTTP CONNECT tunnel to the proxy (with
//!   `Proxy-Authorization: Basic …` when the proxy URL carries
//!   credentials), then TLS to the origin over the tunnel. The
//!   proxy sees only the authority, never the path or headers.
//! - `http:` — plain connection to the proxy; the legacy client
//!   writes absolute-form request targets because the stream
//!   reports `Connected::proxy(true)`, and `build_request` adds
//!   `Proxy-Authorization` for proxied http URLs (never for
//!   https, where it would leak to the origin inside TLS).
//! - `wss:`/`ws:` — CONNECT tunnel, then the WebSocket
//!   handshake over it (see `websocket.rs`). A proxy that
//!   refuses CONNECT to port 80 will refuse plain `ws:`; that
//!   failure is reported, not silently retried direct.
//! - SOCKS proxies are NOT supported, and fail closed: a
//!   `socks5://` proxy URL produces an error, never a silent
//!   direct connection around a proxy the user configured.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};

use http::{HeaderValue, Uri};
use hyper::rt::{Read, ReadBufCursor, Write};
use hyper_util::client::legacy::connect::{Connected, Connection, HttpConnector};
use hyper_util::client::proxy::matcher::{Intercept, Matcher};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tower_service::Service;

use crate::dns::CachedResolver;

/// The process-wide proxy matcher, built from the environment
/// on first use. Read once: changing the env mid-process does
/// not re-route a running browser (same as curl per-invocation).
pub fn shared_matcher() -> &'static Arc<Matcher> {
    static MATCHER: OnceLock<Arc<Matcher>> = OnceLock::new();
    MATCHER.get_or_init(|| Arc::new(Matcher::from_env()))
}

/// Whether any proxy is configured at all (for honest status
/// reporting; the matcher itself decides per-URL).
pub fn proxy_configured() -> bool {
    // A matcher with no intercepts never intercepts; probe with
    // a sentinel https URL is not reliable (NO_PROXY could list
    // it), so this only answers "env named a proxy".
    ["https_proxy", "HTTPS_PROXY", "http_proxy", "HTTP_PROXY", "all_proxy", "ALL_PROXY"]
        .iter()
        .any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()))
}

/// The intercept for `uri`, refusing proxy schemes Pluto does
/// not speak. Failing closed matters: a user who configured a
/// SOCKS proxy for privacy must not get silent direct
/// connections when Pluto cannot honour it.
fn intercept_for(matcher: &Matcher, uri: &Uri) -> Result<Option<Intercept>, ProxyError> {
    match matcher.intercept(uri) {
        None => Ok(None),
        Some(intercept) => match intercept.uri().scheme_str() {
            Some("http") | Some("https") | None => Ok(Some(intercept)),
            Some(other) => Err(ProxyError::UnsupportedScheme(other.to_string())),
        },
    }
}

/// `Proxy-Authorization` value to add to a plain-`http:`
/// request that will travel through a proxy, or `None` when
/// the URL is direct, https (auth rides the CONNECT instead),
/// or the proxy needs no auth.
pub fn proxy_authorization_for(uri: &Uri) -> Option<HeaderValue> {
    if uri.scheme_str() != Some("http") {
        return None;
    }
    let intercept = intercept_for(shared_matcher(), uri).ok()??;
    intercept.basic_auth().cloned()
}

#[derive(Debug, thiserror::Error)]
pub enum ProxyError {
    #[error("proxy connect failed: {0}")]
    Connect(#[from] std::io::Error),
    #[error("proxy refused CONNECT: {0}")]
    Refused(String),
    #[error("proxy scheme not supported: {0} (only http/https proxies)")]
    UnsupportedScheme(String),
    #[error("proxy URL has no host")]
    NoHost,
}

/// One connected stream, direct or via proxy. `prefix` holds
/// bytes read past the CONNECT response headers (a proxy may
/// pipeline the first TLS flight); they are served before the
/// socket so nothing is lost. `proxied` drives absolute-form
/// request targets for plain http.
pub struct ProxyStream {
    inner: TokioIo<TcpStream>,
    prefix: Vec<u8>,
    prefix_pos: usize,
    proxied: bool,
}

impl ProxyStream {
    fn direct(inner: TokioIo<TcpStream>) -> Self {
        Self { inner, prefix: Vec::new(), prefix_pos: 0, proxied: false }
    }
    fn proxied_http(inner: TokioIo<TcpStream>) -> Self {
        Self { inner, prefix: Vec::new(), prefix_pos: 0, proxied: true }
    }
    fn tunnelled(inner: TokioIo<TcpStream>, prefix: Vec<u8>) -> Self {
        // Inside a CONNECT tunnel the request target is
        // origin-form again (TLS to the origin), so proxied
        // stays false.
        Self { inner, prefix, prefix_pos: 0, proxied: false }
    }
}

impl std::fmt::Debug for ProxyStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProxyStream")
            .field("proxied", &self.proxied)
            .field("prefix_len", &(self.prefix.len() - self.prefix_pos))
            .finish_non_exhaustive()
    }
}

impl Read for ProxyStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        mut buf: ReadBufCursor<'_>,
    ) -> Poll<Result<(), std::io::Error>> {
        if self.prefix_pos < self.prefix.len() {
            let remaining = &self.prefix[self.prefix_pos..];
            let n = remaining.len().min(buf.remaining());
            buf.put_slice(&remaining[..n]);
            self.prefix_pos += n;
            if self.prefix_pos == self.prefix.len() {
                self.prefix.clear();
                self.prefix_pos = 0;
            }
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl Write for ProxyStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<Result<usize, std::io::Error>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), std::io::Error>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Result<(), std::io::Error>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }
    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[std::io::IoSlice<'_>],
    ) -> Poll<Result<usize, std::io::Error>> {
        Pin::new(&mut self.inner).poll_write_vectored(cx, bufs)
    }
}

impl Connection for ProxyStream {
    fn connected(&self) -> Connected {
        Connected::new().proxy(self.proxied)
    }
}

/// Connector: direct by default, proxy when the matcher says
/// so. Wraps the same `HttpConnector` (DNS cache, connect
/// timeout, Happy Eyeballs) the direct path always used; the
/// proxy connection itself also goes through it, so proxy
/// hostnames resolve through the cache too.
#[derive(Clone)]
pub struct ProxyConnector {
    inner: HttpConnector<CachedResolver>,
    matcher: Arc<Matcher>,
}

impl ProxyConnector {
    pub fn new(inner: HttpConnector<CachedResolver>) -> Self {
        Self { inner, matcher: Arc::clone(shared_matcher()) }
    }

    #[cfg(test)]
    fn with_matcher(inner: HttpConnector<CachedResolver>, matcher: Matcher) -> Self {
        Self { inner, matcher: Arc::new(matcher) }
    }
}

/// The authority (`host:port`) a CONNECT asks for.
fn authority_for(uri: &Uri) -> Result<String, ProxyError> {
    let host = uri.host().ok_or(ProxyError::NoHost)?;
    let port = uri.port_u16().unwrap_or(match uri.scheme_str() {
        Some("https") | Some("wss") => 443,
        _ => 80,
    });
    // IPv6 literals need brackets in an authority.
    if host.contains(':') && !host.starts_with('[') {
        Ok(format!("[{host}]:{port}"))
    } else {
        Ok(format!("{host}:{port}"))
    }
}

/// Open a CONNECT tunnel over an already-connected proxy
/// stream. Returns any bytes the proxy sent past the response
/// headers (kept, never dropped).
pub async fn connect_tunnel(
    stream: &mut TcpStream,
    authority: &str,
    auth: Option<&HeaderValue>,
) -> Result<Vec<u8>, ProxyError> {
    let mut request = format!(
        "CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\nProxy-Connection: keep-alive\r\n"
    );
    if let Some(auth) = auth {
        let value = auth.to_str().map_err(|_| ProxyError::Refused("bad proxy auth".into()))?;
        request.push_str(&format!("Proxy-Authorization: {value}\r\n"));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).await?;

    // Read the response head. Bounded: a proxy that streams
    // forever without a header terminator is refused, not
    // buffered without limit.
    let mut buf: Vec<u8> = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        if let Some(end) = find_header_end(&buf) {
            let head = String::from_utf8_lossy(&buf[..end]).into_owned();
            let status_line = head.lines().next().unwrap_or("").to_string();
            let ok = status_line
                .split_whitespace()
                .nth(1)
                .and_then(|s| s.parse::<u16>().ok())
                .is_some_and(|code| (200..300).contains(&code));
            if !ok {
                return Err(ProxyError::Refused(status_line));
            }
            return Ok(buf[end..].to_vec());
        }
        if buf.len() > 64 * 1024 {
            return Err(ProxyError::Refused("proxy response headers too large".into()));
        }
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Err(ProxyError::Refused("proxy closed during CONNECT".into()));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|p| p + 4)
}

impl Service<Uri> for ProxyConnector {
    type Response = ProxyStream;
    type Error = ProxyError;
    type Future = Pin<Box<dyn Future<Output = Result<ProxyStream, ProxyError>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, uri: Uri) -> Self::Future {
        let mut inner = self.inner.clone();
        let matcher = Arc::clone(&self.matcher);
        Box::pin(async move {
            let intercept = intercept_for(&matcher, &uri)?;
            let Some(intercept) = intercept else {
                let stream = inner
                    .call(uri)
                    .await
                    .map_err(|e| ProxyError::Connect(std::io::Error::other(e.to_string())))?;
                return Ok(ProxyStream::direct(stream));
            };
            // Connect to the proxy itself. The proxy URI may
            // carry credentials in its authority; hyper's
            // connector wants a clean authority, so rebuild
            // scheme://host:port.
            let proxy_uri = intercept.uri();
            let proxy_host = proxy_uri.host().ok_or(ProxyError::NoHost)?;
            let proxy_port = proxy_uri.port_u16().unwrap_or(8080);
            let proxy_dst: Uri = format!("http://{proxy_host}:{proxy_port}")
                .parse()
                .map_err(|_| ProxyError::NoHost)?;
            let stream = inner.call(proxy_dst.clone()).await.map_err(|e| {
                eprintln!("[pluto] proxy connection to {proxy_dst} failed: {e}");
                ProxyError::Connect(std::io::Error::other(e.to_string()))
            })?;
            if uri.scheme_str() == Some("https") {
                let authority = authority_for(&uri)?;
                let mut tcp = stream.into_inner();
                let prefix = connect_tunnel(&mut tcp, &authority, intercept.basic_auth())
                    .await
                    .inspect_err(|e| {
                        eprintln!("[pluto] proxy CONNECT {authority} failed: {e}");
                    })?;
                Ok(ProxyStream::tunnelled(TokioIo::new(tcp), prefix))
            } else {
                Ok(ProxyStream::proxied_http(stream))
            }
        })
    }
}

/// A TCP stream with bytes already read past a CONNECT
/// response served first. Used by the WebSocket path, whose
/// stream type is tokio's, not hyper's.
pub struct PrefixedStream {
    inner: TcpStream,
    prefix: Vec<u8>,
    prefix_pos: usize,
}

impl PrefixedStream {
    pub fn new(inner: TcpStream, prefix: Vec<u8>) -> Self {
        Self { inner, prefix, prefix_pos: 0 }
    }
}

impl std::fmt::Debug for PrefixedStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PrefixedStream")
            .field("prefix_len", &(self.prefix.len() - self.prefix_pos))
            .finish_non_exhaustive()
    }
}

impl tokio::io::AsyncRead for PrefixedStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        if self.prefix_pos < self.prefix.len() {
            let remaining = &self.prefix[self.prefix_pos..];
            let n = remaining.len().min(buf.remaining());
            buf.put_slice(&remaining[..n]);
            self.prefix_pos += n;
            if self.prefix_pos == self.prefix.len() {
                self.prefix.clear();
                self.prefix_pos = 0;
            }
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl tokio::io::AsyncWrite for PrefixedStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// Open a CONNECT tunnel for a `ws:`/`wss:` URL when a proxy
/// applies (`ws` matches the http proxy rules, `wss` the
/// https ones — the same mapping curl uses). `Ok(None)` means
/// direct. The proxy hostname resolves through the OS
/// resolver here, like the direct WebSocket path always has.
pub async fn open_ws_tunnel(uri: &Uri) -> Result<Option<PrefixedStream>, ProxyError> {
    let scheme = match uri.scheme_str() {
        Some("ws") => "http",
        Some("wss") => "https",
        _ => return Ok(None),
    };
    let mut parts = uri.clone().into_parts();
    parts.scheme = Some(scheme.parse().map_err(|_| ProxyError::NoHost)?);
    let mapped = Uri::from_parts(parts).map_err(|_| ProxyError::NoHost)?;
    let Some(intercept) = intercept_for(shared_matcher(), &mapped)? else {
        return Ok(None);
    };
    let proxy_uri = intercept.uri();
    let proxy_host = proxy_uri.host().ok_or(ProxyError::NoHost)?;
    let proxy_port = proxy_uri.port_u16().unwrap_or(8080);
    let mut tcp = TcpStream::connect((proxy_host, proxy_port)).await?;
    let authority = authority_for(uri)?;
    let prefix = connect_tunnel(&mut tcp, &authority, intercept.basic_auth()).await?;
    Ok(Some(PrefixedStream::new(tcp, prefix)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn connector_for(proxy: &str, no: &str) -> ProxyConnector {
        let mut http = HttpConnector::new_with_resolver(CachedResolver::new(
            crate::client::shared_dns_cache().clone(),
        ));
        http.enforce_http(false);
        let matcher = Matcher::builder().all(proxy).no(no).build();
        ProxyConnector::with_matcher(http, matcher)
    }

    /// A mock proxy: answers CONNECT with 200, then echoes
    /// whatever arrives (standing in for the origin). Returns
    /// its address and a receiver for the CONNECT request line
    /// + headers it saw.
    async fn mock_proxy(
        status: &'static str,
        extra_after_headers: &'static [u8],
    ) -> (String, tokio::sync::oneshot::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 1024];
            while find_header_end(&buf).is_none() {
                let n = stream.read(&mut chunk).await.unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
            if status.starts_with("200") {
                let mut response =
                    format!("HTTP/1.1 {status}\r\n\r\n").into_bytes();
                response.extend_from_slice(extra_after_headers);
                stream.write_all(&response).await.unwrap();
                // Echo loop: origin stand-in.
                let mut echo = [0u8; 1024];
                loop {
                    match stream.read(&mut echo).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if stream.write_all(&echo[..n]).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            } else {
                stream
                    .write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\n\r\n").as_bytes())
                    .await
                    .unwrap();
            }
        });
        (format!("http://{addr}"), rx)
    }

    #[tokio::test]
    async fn record174_https_connect_tunnel_with_auth() {
        let (proxy, seen) = mock_proxy("200 Connection Established", b"").await;
        let proxy_with_auth = proxy.replacen("http://", "http://user:pass@", 1);
        let mut connector = connector_for(&proxy_with_auth, "");
        let stream = connector
            .call("https://example.com:8443/path".parse().unwrap())
            .await
            .expect("tunnel opens");
        assert!(!stream.connected().is_proxied(), "tunnel is origin-form inside");
        let request = seen.await.unwrap();
        assert!(
            request.starts_with("CONNECT example.com:8443 HTTP/1.1\r\n"),
            "CONNECT authority: {request:?}"
        );
        assert!(
            request.contains("Proxy-Authorization: Basic dXNlcjpwYXNz\r\n"),
            "basic auth rides CONNECT: {request:?}"
        );
    }

    #[tokio::test]
    async fn record174_connect_prefix_bytes_are_kept() {
        // Bytes pipelined after the CONNECT headers belong to
        // the origin stream; dropping them would corrupt TLS.
        let (proxy, _seen) = mock_proxy("200 OK", b"HELLO").await;
        let mut connector = connector_for(&proxy, "");
        let mut stream = connector
            .call("https://example.com/".parse().unwrap())
            .await
            .expect("tunnel opens");
        let mut buf = [0u8; 5];
        // Read through the hyper Read trait via TokioIo shim:
        // poll once with a manual waker is overkill — use the
        // prefix directly through a ReadBuf.
        let mut read_buf = hyper::rt::ReadBuf::new(&mut buf);
        let waker = futures_util::task::noop_waker();
        let mut cx = Context::from_waker(&waker);
        match Pin::new(&mut stream).poll_read(&mut cx, read_buf.unfilled()) {
            Poll::Ready(Ok(())) => {}
            other => panic!("prefix read: {other:?}"),
        }
        assert_eq!(read_buf.filled(), b"HELLO");
    }

    #[tokio::test]
    async fn record174_connect_refusal_is_an_error_not_direct() {
        let (proxy, _seen) = mock_proxy("407 Proxy Authentication Required", b"").await;
        let mut connector = connector_for(&proxy, "");
        let result = connector.call("https://example.com/".parse().unwrap()).await;
        match result {
            Err(ProxyError::Refused(line)) => assert!(line.contains("407"), "{line}"),
            other => panic!("expected refusal, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn record174_http_via_proxy_marks_absolute_form() {
        // Mock proxy that just accepts; for http the connector
        // hands back the proxy connection marked proxied, and
        // the legacy client writes absolute-form targets.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (_stream, _) = listener.accept().await.unwrap();
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        });
        let mut connector = connector_for(&format!("http://{addr}"), "");
        let stream = connector
            .call("http://example.com/page".parse().unwrap())
            .await
            .expect("proxy connection opens");
        assert!(stream.connected().is_proxied(), "http via proxy is absolute-form");
    }

    #[tokio::test]
    async fn record174_no_proxy_goes_direct() {
        // NO_PROXY match: the (dead) proxy is never contacted;
        // connecting to the origin listener succeeds.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (_stream, _) = listener.accept().await.unwrap();
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        });
        let mut connector = connector_for("http://127.0.0.1:1", "127.0.0.1");
        let stream = connector
            .call(format!("http://{addr}/").parse().unwrap())
            .await
            .expect("direct connection opens");
        assert!(!stream.connected().is_proxied());
    }

    #[test]
    fn record174_socks_proxy_fails_closed() {
        let matcher = Matcher::builder().all("socks5://127.0.0.1:1080").build();
        let uri: Uri = "https://example.com/".parse().unwrap();
        match intercept_for(&matcher, &uri) {
            Err(ProxyError::UnsupportedScheme(s)) => assert_eq!(s, "socks5"),
            other => panic!("expected fail-closed, got {other:?}"),
        }
    }

    #[test]
    fn record174_authority_defaults_and_ipv6() {
        assert_eq!(
            authority_for(&"https://example.com/".parse().unwrap()).unwrap(),
            "example.com:443"
        );
        assert_eq!(
            authority_for(&"http://example.com/".parse().unwrap()).unwrap(),
            "example.com:80"
        );
        assert_eq!(
            authority_for(&"wss://[::1]/".parse().unwrap()).unwrap(),
            "[::1]:443"
        );
    }
}
