//! The one shared hyper client for the whole browser process
//! (Stage 5 #2).
//!
//! Pooling and TLS session resumption only work if the client and
//! the rustls config are shared: a fresh client per navigation (the
//! M1 behaviour) throws both away. The client is built once in a
//! `OnceLock` and cloned cheaply — the legacy `Client` shares its
//! pool across clones.
//!
//! Explicit caps, because hyper-util's defaults are footguns:
//! `pool_max_idle_per_host` defaults to `usize::MAX` (unbounded)
//! and the pool timer is unset, so idle eviction never runs unless
//! it is set here.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::Full;
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::client::legacy::{Client, connect::HttpConnector};
use hyper_util::rt::{TokioExecutor, TokioTimer};

use crate::dns::{CachedResolver, DnsCache};
use crate::proxy::ProxyConnector;

/// Body type for the shared client: empty request bodies (GET only
/// for now; POST bodies arrive with forms at M5).
pub type Body = Full<Bytes>;
/// The shared client type: hyper-util legacy client over a
/// rustls-backed HTTPS connector. The connector's resolver is
/// Pluto's [`CachedResolver`] (Stage 11 Rec 6) — DNS answers are
/// cached in front of `GaiResolver`, not re-queried per connect.
/// Record 174: the inner connector is [`ProxyConnector`], so
/// env-configured HTTP proxies (CONNECT for https, absolute-form
/// for http) apply to every fetch; with no proxy env it is the
/// direct connector it always was.
pub type HttpsClient = Client<HttpsConnector<ProxyConnector>, Body>;

/// Maximum idle connections kept per host. Matches the per-origin
/// HTTP/1.1 concurrency limit (6) — a host cannot accumulate more
/// idle sockets than it can use at once.
pub const POOL_MAX_IDLE_PER_HOST: usize = 6;
/// Idle connections are evicted after this long. Matches hyper's
/// default; the point is that it is *set*, with the timer below,
/// so eviction actually runs.
pub const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(90);
/// TCP/TLS connect must complete within this, or the attempt fails.
/// (Hyper-rustls's builder does not expose the inner connector's
/// timeout, so it is set on a hand-built `HttpConnector` and wrapped
/// in — see [`build_connector`].)
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Build Pluto's rustls `ClientConfig` explicitly, so the security
/// properties are visible in this crate instead of hiding inside
/// hyper-rustls's shorthand:
/// - ring is the only crypto provider (workspace rustls has
///   `default-features = false` + `ring`; a second provider would
///   panic at first TLS use),
/// - Mozilla roots via webpki-roots, compiled in, PLUS any PEM
///   bundle named by `SSL_CERT_FILE` (record 174: the OpenSSL/
///   curl convention — corporate TLS-inspecting proxies and
///   sandbox egress CAs live there; without it every https
///   load through such a proxy died on an untrusted issuer
///   even though the OS trusted it). The env var is the
///   user's own configuration, same trust as curl honouring
///   it; an unreadable/invalid bundle is logged and ignored,
///   never fatal, and never removes the compiled-in roots.
/// - TLS 1.3 preferred, 1.2 allowed (rustls safe defaults);
///   1.0/1.1 and weak ciphers are refused by rustls and never
///   re-enabled here,
/// - one shared resumption store (256 server names, 8 tickets each
///   — the rustls default, set explicitly so it stays true),
/// - 0-RTT (`enable_early_data`) OFF: early data is replayable,
///   and resumption alone saves work, not a round trip. If ever
///   enabled, gate it to idempotent GETs only.
/// - ALPN is intentionally left empty: `HttpsConnectorBuilder`
///   rewrites it from `enable_http1`/`enable_http2` to
///   `[h2, http/1.1]` and panics if it is pre-set.
pub fn tls_config() -> Result<rustls::ClientConfig, rustls::Error> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    add_env_ca_roots(&mut roots);
    let mut config = rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_root_certificates(roots)
    .with_no_client_auth();
    config.enable_early_data = false;
    config.resumption = rustls::client::Resumption::in_memory_sessions(256);
    debug_assert!(
        config.alpn_protocols.is_empty(),
        "ALPN is set by the connector builder, not here"
    );
    Ok(config)
}

/// Parse a PEM bundle into certificates (record 174).
/// Non-certificate sections and malformed entries are skipped;
/// the caller decides what an empty result means.
fn parse_pem_certs(
    pem: &[u8],
) -> Vec<rustls::pki_types::CertificateDer<'static>> {
    use rustls::pki_types::pem::PemObject;
    rustls::pki_types::CertificateDer::pem_slice_iter(pem)
        .filter_map(|cert| cert.ok())
        .collect()
}

/// System CA bundle locations, in order (Erin 2026-12-23:
/// startup screamed `/usr/lib/ssl/cert.pem unreadable` on
/// Debian, where that path does not exist — the bundle is
/// `/etc/ssl/certs/ca-certificates.crt`). `SSL_CERT_FILE`
/// still wins when set and readable; a stale env value
/// pointing at a missing file falls through to these
/// instead of warning, because the compiled-in webpki
/// roots work either way.
const SYSTEM_CA_BUNDLES: &[&str] = &[
    "/etc/ssl/certs/ca-certificates.crt", // Debian/Ubuntu
    "/etc/ssl/cert.pem",                  // Fedora/RHEL, Alpine, BSD
    "/usr/lib/ssl/cert.pem",              // OpenSSL default prefix
];

/// Candidate bundles to try: `SSL_CERT_FILE` first, then the
/// system locations, de-duplicated. Split from the env read
/// so tests can drive it without mutating process env.
fn ca_bundle_candidates(
    env_value: Option<std::ffi::OsString>,
) -> Vec<std::path::PathBuf> {
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    if let Some(path) = env_value.filter(|v| !v.is_empty()) {
        candidates.push(std::path::PathBuf::from(path));
    }
    for path in SYSTEM_CA_BUNDLES {
        let path = std::path::PathBuf::from(path);
        if !candidates.contains(&path) {
            candidates.push(path);
        }
    }
    candidates
}

/// Add one PEM bundle's roots to the store (record 174).
/// `None` = unreadable (missing counts: first-run/normal on
/// distros that use a different path, so the caller tries
/// the next candidate silently); `Some(n)` = readable, n
/// roots added (0 for a garbage/empty bundle).
fn add_ca_bundle(
    roots: &mut rustls::RootCertStore,
    path: &std::path::Path,
) -> Option<usize> {
    let pem = std::fs::read(path).ok()?;
    let certs = parse_pem_certs(&pem);
    let (added, ignored) = roots.add_parsable_certificates(certs);
    eprintln!(
        "[pluto] CA bundle {}: {added} CA roots added, {ignored} ignored",
        path.display()
    );
    Some(added)
}

/// Add OS CA roots to the store: first readable bundle that
/// actually adds roots wins. Warns only when no candidate
/// is readable at all — and even then the compiled-in
/// webpki roots still cover public sites, so it is a
/// warning, never fatal.
fn add_env_ca_roots(roots: &mut rustls::RootCertStore) {
    let candidates = ca_bundle_candidates(std::env::var_os("SSL_CERT_FILE"));
    for path in &candidates {
        if let Some(added) = add_ca_bundle(roots, path) {
            if added > 0 {
                return;
            }
        }
    }
    eprintln!(
        "[pluto] no readable system CA bundle (tried {}); \
         using compiled-in roots only",
        candidates
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    );
}

/// The one shared TLS config for the whole browser process
/// (Stage 11 Rec 6): built once, so every connector built from
/// it — the shared client and the preconnect path — shares the
/// same rustls session-resumption store (`ClientConfig` clones
/// share the store's Arc). A fresh config per connector would
/// prime a store nobody else reads.
pub fn shared_tls_config() -> &'static Arc<rustls::ClientConfig> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CONFIG.get_or_init(|| {
        Arc::new(tls_config().expect("rustls safe-default protocol versions always build"))
    })
}

/// The one shared DNS cache for the whole browser process
/// (Stage 11 Rec 6): the shared client's connector and the
/// preconnect / dns-prefetch paths resolve through this table.
pub fn shared_dns_cache() -> &'static DnsCache {
    static CACHE: OnceLock<DnsCache> = OnceLock::new();
    CACHE.get_or_init(DnsCache::new)
}

/// Build the HTTPS connector: the shared TLS config above over a
/// hand-built `HttpConnector` (connect timeout + Happy Eyeballs at
/// hyper-util's default 300 ms race — verified in the hyper-util
/// 0.1.21 source; DNS goes through Pluto's [`CachedResolver`]
/// (Stage 11 Rec 6), so a name resolved once is not re-queried
/// on the next connect — the old "DNS cache" comment on
/// [`shared_client`] was wrong: hyper-util's `GaiResolver` calls
/// `getaddrinfo` per connect, and no cache existed at all).
pub fn build_connector() -> HttpsConnector<ProxyConnector> {
    let mut http = HttpConnector::new_with_resolver(CachedResolver::new(shared_dns_cache().clone()));
    http.set_connect_timeout(Some(CONNECT_TIMEOUT));
    // `HttpConnector::new()` enforces http-only URIs by default
    // (`enforce_http: true`) and rejects https URIs with
    // "invalid URL, scheme is not http" before opening a socket —
    // which is exactly what `HttpsConnector` passes it for every
    // https navigation. hyper-rustls's own `build()` disables it;
    // a hand-built connector must do the same, or no site loads.
    http.enforce_http(false);
    HttpsConnectorBuilder::new()
        .with_tls_config((**shared_tls_config()).clone())
        .https_or_http()
        .enable_http1()
        .enable_http2()
        .wrap_connector(ProxyConnector::new(http))
}

/// HTTP/2 flow-control windows (record 177). Hyper's defaults
/// are the RFC minimums (64 KiB stream / 64 KiB connection).
/// With a slow body consumer — the tab thread parses and lays
/// out between chunk drains — the connection window exhausts
/// and the server stalls every stream on the connection,
/// headers included: microsoft.com committed at 89 s with 47
/// TTFB timeouts, bing.com at 65 s with 38, while curl fetched
/// the same URLs in ~1 s. Browsers advertise megabyte-scale
/// windows with adaptive growth; these match that shape
/// (1 MiB stream / 4 MiB connection, adaptive on). Measured
/// after: bing commit 10.8 s / 0 TTFB timeouts, microsoft
/// full 201 KB document / 0 timeouts.
pub const HTTP2_INITIAL_STREAM_WINDOW: u32 = 1024 * 1024;
/// See [`HTTP2_INITIAL_STREAM_WINDOW`].
pub const HTTP2_INITIAL_CONNECTION_WINDOW: u32 = 4 * 1024 * 1024;

/// Build the shared client with explicit pool caps. Cheap to clone;
/// clones share the pool.
pub fn build_client() -> HttpsClient {
    let connector = build_connector();
    let mut builder = Client::builder(TokioExecutor::new());
    builder
        .http2_adaptive_window(true)
        .http2_initial_stream_window_size(HTTP2_INITIAL_STREAM_WINDOW)
        .http2_initial_connection_window_size(HTTP2_INITIAL_CONNECTION_WINDOW);
    builder
        .pool_max_idle_per_host(POOL_MAX_IDLE_PER_HOST)
        .pool_idle_timeout(POOL_IDLE_TIMEOUT)
        .pool_timer(TokioTimer::new())
        .retry_canceled_requests(true)
        .build(connector)
}

/// The one shared client for the whole browser process. Built once;
/// the pool and the TLS resumption store live behind this handle.
/// The DNS cache does NOT live here — it lives in the connector's
/// resolver ([`shared_dns_cache`]); the old comment claiming
/// otherwise was wrong (see [`build_connector`]).
pub fn shared_client() -> &'static HttpsClient {
    static CLIENT: OnceLock<HttpsClient> = OnceLock::new();
    CLIENT.get_or_init(build_client)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tls_config_has_early_data_off_and_resumption_on() {
        let config = tls_config().expect("TLS config builds");
        assert!(!config.enable_early_data, "0-RTT stays off");
        // ALPN is empty here by design — the connector rewrites it.
        assert!(config.alpn_protocols.is_empty());
    }

    #[test]
    fn record177_http2_windows_are_browser_scale() {
        // The RFC-minimum 64 KiB windows stalled microsoft.com
        // and bing.com for over a minute (record 177); the
        // advertised windows must stay megabyte-scale.
        const { assert!(HTTP2_INITIAL_STREAM_WINDOW >= 1024 * 1024) };
        const {
            assert!(HTTP2_INITIAL_CONNECTION_WINDOW >= HTTP2_INITIAL_STREAM_WINDOW)
        };
    }

    #[test]
    fn shared_client_is_a_singleton() {
        assert!(std::ptr::eq(shared_client(), shared_client()));
    }

    /// Record 174: a PEM bundle (the `SSL_CERT_FILE` shape)
    /// parses and its CA lands in the root store; garbage and
    /// missing files add nothing and never panic. The cert is
    /// a throwaway self-signed CA generated for this test —
    /// public half only, no key anywhere near the tree.
    #[test]
    fn record174_ssl_cert_file_bundle_adds_roots() {
        const TEST_CA_PEM: &str = "-----BEGIN CERTIFICATE-----\n\
MIIDJTCCAg2gAwIBAgIUBpozU6yQJtmAZvw8ZHRP2twmqe4wDQYJKoZIhvcNAQEL\n\
BQAwIjEgMB4GA1UEAwwXUGx1dG8gUmVjb3JkMTc0IFRlc3QgQ0EwHhcNMjYxMjE0\n\
MjEzNDU0WhcNMzYxMjExMjEzNDU0WjAiMSAwHgYDVQQDDBdQbHV0byBSZWNvcmQx\n\
NzQgVGVzdCBDQTCCASIwDQYJKoZIhvcNAQEBBQADggEPADCCAQoCggEBAL8NBN+9\n\
5rIUNXuzy6FqMnqcGb7sbb+H70PnjOMblZxFqNgLt3ynSi3jFnRPZJZX4r7zKJAX\n\
hUt1rwtryzTcEBFvCduxiFwyruDe6mBUiH2f/D0wbH8+gvVfqssceJyoecdDQ6y6\n\
gBtl7RQSJ4MB4usWZBEAh/ZD+4uWRI8Sz3vp0Lorr/gkgLVavTcdnlm+ClEoXPVG\n\
+YJwRCVLNIulniAcrhxNL+8Q38dl6blVXaN+TdEqYTdL6L1bsKR6FPciZv0McD1D\n\
fVlpAhJ62imAq8hyz3aBYVWg1IjrcRsTrJ94ZbaVj1rzrwMhM8Ojdn1PJFGs90rm\n\
BaStPowPCYYk6VECAwEAAaNTMFEwHQYDVR0OBBYEFKxnx6/hOnRv0CsIVUIbJAQz\n\
dIrUMB8GA1UdIwQYMBaAFKxnx6/hOnRv0CsIVUIbJAQzdIrUMA8GA1UdEwEB/wQF\n\
MAMBAf8wDQYJKoZIhvcNAQELBQADggEBAJs9PtkRAOOyDKE1E1XVjUZpaT8wbbUM\n\
AWC1jSCT+XqUtfK6w5rlQfW98SM6nDpDdLXKao4+k1CPhcc9vH3N0Ii8wo1DEQ8W\n\
JpiyGgLXFxu2+tNEhLD4kCFhyvtJSWJf03AZX5R5P11ztQLxEWbcxJGnvzl1/e6z\n\
CWoB+Q9ZiIm/SQ3rA49Zk2Bd5saVHys4YeLr+g7hBrhKVom5Uk5PUpdFrHfsXCtx\n\
puNvzPG9LUCCrP/LgyHhUik8tCEZL3apMzSMOIKtRrk2CFvAp3dVMYce7UkPLrDW\n\
vXpu7pBW+R/hvu3uBl8yBpc5l0cVyfvTzzKErLRSsIy64NAyUPrJNAM=\n\
-----END CERTIFICATE-----\n";
        let dir = std::env::temp_dir().join(format!(
            "pluto-record174-ca-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let bundle = dir.join("ca-bundle.pem");
        std::fs::write(&bundle, TEST_CA_PEM).unwrap();

        let mut roots = rustls::RootCertStore::empty();
        assert_eq!(add_ca_bundle(&mut roots, &bundle), Some(1), "test CA added");
        assert_eq!(roots.len(), 1);

        let garbage = dir.join("garbage.pem");
        std::fs::write(&garbage, "not a pem bundle").unwrap();
        assert_eq!(add_ca_bundle(&mut roots, &garbage), Some(0));
        assert_eq!(
            add_ca_bundle(&mut roots, &dir.join("missing.pem")),
            None,
            "missing bundle is silent fall-through, not an error"
        );
        assert_eq!(roots.len(), 1, "compiled-in roots untouched by failures");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Erin 2026-12-23: Debian has no /usr/lib/ssl/cert.pem;
    /// a stale SSL_CERT_FILE pointing there must fall through
    /// to the Debian bundle, not scream at startup.
    #[test]
    fn ca_candidates_env_first_then_system_paths() {
        let candidates =
            ca_bundle_candidates(Some("/usr/lib/ssl/cert.pem".into()));
        assert_eq!(
            candidates,
            vec![
                std::path::PathBuf::from("/usr/lib/ssl/cert.pem"),
                std::path::PathBuf::from("/etc/ssl/certs/ca-certificates.crt"),
                std::path::PathBuf::from("/etc/ssl/cert.pem"),
            ],
            "env first, Debian next, no duplicate of the env path"
        );
        let no_env = ca_bundle_candidates(None);
        assert_eq!(
            no_env.first().map(|p| p.as_path()),
            Some(std::path::Path::new("/etc/ssl/certs/ca-certificates.crt")),
            "without env, Debian bundle is first"
        );
        assert_eq!(
            ca_bundle_candidates(Some("".into())),
            no_env,
            "empty env value is ignored"
        );
    }
}
