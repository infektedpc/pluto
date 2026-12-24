//! Host integration tests (Record 148, M10 Rec 11): load the
//! signed Tab Counter sample component end to end —
//! load → popup as native widgets → round-trip — plus the
//! signature and capability gates.
//!
//! The fixture is built by `scripts/build-sample-ext.sh`
//! (sample component + manifest signed with the demo key).
//! These tests do NOT build the sample; they load the
//! committed fixture. The wasm travels base64-encoded
//! (`extension.wasm.b64`) because the snapshot push route is
//! text-only and refuses binaries; the tests decode it at load
//! time (same pattern as pluto-media's fixtures).

use pluto_ext::host::ui::{UiNode, WidgetKind};
use pluto_ext::manifest::ManifestError;
use pluto_ext::{
    ArchiveProvider, CapturedAsset, ExtensionHost, IdentityProvider, IdentityState,
    MemoryTabs, NativeWidget, PageSnapshot, TabProvider, UaProfileInfo, map_popup,
    post_json_loopback,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn fixture_named(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

/// Minimal standard-base64 decoder (test-only; avoids a new
/// dependency for one helper). Whitespace is skipped, `=` pads.
/// Copied from pluto-media's fixture helper — same pattern.
fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    fn val(c: u8) -> Result<u8, String> {
        match c {
            b'A'..=b'Z' => Ok(c - b'A'),
            b'a'..=b'z' => Ok(c - b'a' + 26),
            b'0'..=b'9' => Ok(c - b'0' + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            b'=' => Ok(0),
            _ => Err(format!("bad base64 byte {c}")),
        }
    }
    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !clean.len().is_multiple_of(4) {
        return Err("base64 length not a multiple of 4".to_string());
    }
    let mut out = Vec::with_capacity(clean.len() * 3 / 4);
    for chunk in clean.as_chunks::<4>().0 {
        let pad = chunk.iter().rev().take_while(|&&b| b == b'=').count();
        let n = ((val(chunk[0])? as u32) << 18)
            | ((val(chunk[1])? as u32) << 12)
            | ((val(chunk[2])? as u32) << 6)
            | (val(chunk[3])? as u32);
        out.push((n >> 16) as u8);
        if pad < 2 {
            out.push((n >> 8) as u8);
        }
        if pad < 1 {
            out.push(n as u8);
        }
    }
    Ok(out)
}

/// Decode the committed `extension.wasm.b64` into `dir` as
/// `extension.wasm`, the entry name the manifest points at.
fn decode_named_fixture_wasm(name: &str, dir: &Path) {
    let encoded = std::fs::read_to_string(fixture_named(name).join("extension.wasm.b64"))
        .expect("fixture .b64 present");
    let bytes = decode_base64(&encoded).expect("fixture decodes");
    std::fs::write(dir.join("extension.wasm"), bytes).expect("write fixture wasm");
}

fn copy_fixture_to_temp() -> tempfile::TempDir {
    copy_named_fixture_to_temp("tab-counter")
}

fn copy_named_fixture_to_temp(name: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::copy(
        fixture_named(name).join("manifest.toml"),
        dir.path().join("manifest.toml"),
    )
    .expect("copy fixture");
    decode_named_fixture_wasm(name, dir.path());
    dir
}

fn load_sample() -> (ExtensionHost, String) {
    // Load from a temp copy: `load` reads the wasm bytes eagerly
    // and instantiates the component in memory, so the temp dir
    // may drop once load returns.
    let dir = copy_fixture_to_temp();
    let mut host = ExtensionHost::new().expect("host");
    let tabs = Arc::new(MemoryTabs::new(
        "https://example.com",
        "Example Domain",
    ));
    let id = host.load(dir.path(), tabs).expect("load sample");
    assert_eq!(id, "tab-counter");
    (host, id)
}

#[test]
fn sample_loads_and_renders_popup_with_active_tab() {
    let (host, id) = load_sample();
    let popup = host.popup(&id).expect("popup rendered").expect("popup maps");
    let summary = popup.summarize();
    // on-load asked the host for the active tab and rendered it.
    assert!(
        summary.contains("Example Domain"),
        "popup should name the active tab: {summary}"
    );
    assert!(
        summary.contains("Count: 0"),
        "counter starts at 0: {summary}"
    );
    assert!(
        summary.contains("button(\"inc\""),
        "popup should have the inc button: {summary}"
    );
}

#[test]
fn ui_event_round_trip_increments_and_resets() {
    let (mut host, id) = load_sample();
    let after_inc = host
        .dispatch_ui_event(&id, "inc", "click", "")
        .expect("dispatch inc")
        .expect("re-rendered");
    assert!(
        after_inc.summarize().contains("Count: 1"),
        "one click increments: {}",
        after_inc.summarize()
    );
    let after_inc2 = host
        .dispatch_ui_event(&id, "inc", "click", "")
        .expect("dispatch inc again")
        .expect("re-rendered");
    assert!(after_inc2.summarize().contains("Count: 2"));
    let after_reset = host
        .dispatch_ui_event(&id, "reset", "click", "")
        .expect("dispatch reset")
        .expect("re-rendered");
    assert!(after_reset.summarize().contains("Count: 0"));
}

#[test]
fn tabs_create_goes_through_the_provider() {
    // The sample never calls create, so prove the provider path
    // directly: the host's MemoryTabs really opens a tab.
    let tabs = Arc::new(MemoryTabs::new("https://example.com", "Example Domain"));
    let created = tabs
        .create_tab("https://example.org")
        .expect("create tab");
    assert_eq!(created.url, "https://example.org");
    assert!(created.active);
    assert_eq!(tabs.list_tabs().len(), 2);
    assert_eq!(
        tabs.active_tab().map(|t| t.url),
        Some("https://example.org".to_string())
    );
}

#[test]
fn tampered_wasm_fails_signature_verification() {
    let dir = copy_fixture_to_temp();
    let wasm_path = dir.path().join("extension.wasm");
    let mut bytes = std::fs::read(&wasm_path).expect("read wasm");
    // Flip a byte in the middle of the component.
    let mid = bytes.len() / 2;
    bytes[mid] ^= 0xff;
    std::fs::write(&wasm_path, bytes).expect("write tampered wasm");
    let err = pluto_ext::verify_extension(dir.path()).expect_err("tampered wasm must fail");
    assert!(
        matches!(err, ManifestError::BadSignature),
        "expected BadSignature, got {err}"
    );
}

#[test]
fn tampered_manifest_permissions_fail_signature_verification() {
    let dir = copy_fixture_to_temp();
    // The signature covers the manifest fields too: granting a
    // permission after signing must fail verification.
    let manifest_path = dir.path().join("manifest.toml");
    let text = std::fs::read_to_string(&manifest_path).expect("read manifest");
    let text = text.replace(
        "permissions = [\"tabs\", \"ui\"]",
        "permissions = [\"tabs\"]",
    );
    std::fs::write(&manifest_path, text).expect("write manifest");
    let err = pluto_ext::verify_extension(dir.path()).expect_err("tampered manifest must fail");
    assert!(
        matches!(err, ManifestError::BadSignature),
        "expected BadSignature, got {err}"
    );
}

#[test]
fn unsigned_extension_is_refused() {
    let dir = copy_fixture_to_temp();
    let manifest_path = dir.path().join("manifest.toml");
    let text = std::fs::read_to_string(&manifest_path).expect("read manifest");
    // Strip the [signature] table entirely.
    let unsigned = text
        .split("\n[signature]")
        .next()
        .expect("split signature")
        .to_string();
    std::fs::write(&manifest_path, unsigned).expect("write manifest");
    let err = pluto_ext::verify_extension(dir.path()).expect_err("unsigned must fail");
    assert!(
        matches!(err, ManifestError::MissingSignature),
        "expected MissingSignature, got {err}"
    );
}

#[test]
fn unknown_permission_is_refused() {
    let dir = copy_fixture_to_temp();
    let manifest_path = dir.path().join("manifest.toml");
    let text = std::fs::read_to_string(&manifest_path).expect("read manifest");
    let text = text.replace(
        "permissions = [\"tabs\", \"ui\"]",
        "permissions = [\"tabs\", \"ui\", \"filesystem\"]",
    );
    std::fs::write(&manifest_path, text).expect("write manifest");
    let err = pluto_ext::verify_extension(dir.path()).expect_err("unknown permission must fail");
    assert!(
        matches!(err, ManifestError::UnknownPermission(_)),
        "expected UnknownPermission, got {err}"
    );
}

#[test]
fn extension_without_tabs_permission_cannot_instantiate() {
    // Same component (it imports tabs), manifest signed for ui
    // only: the linker never links tabs, so instantiation fails.
    // Re-sign with the demo seed after narrowing permissions.
    let dir = copy_fixture_to_temp();
    let manifest_path = dir.path().join("manifest.toml");
    let text = std::fs::read_to_string(&manifest_path).expect("read manifest");
    let text = text.replace(
        "permissions = [\"tabs\", \"ui\"]",
        "permissions = [\"ui\"]",
    );
    std::fs::write(&manifest_path, text).expect("write manifest");
    let seed: [u8; 32] = [
        1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23,
        24, 25, 26, 27, 28, 29, 30, 31, 32,
    ];
    pluto_ext::sign_extension(dir.path(), &seed).expect("re-sign ui-only");
    let mut host = ExtensionHost::new().expect("host");
    let tabs = Arc::new(MemoryTabs::new("https://example.com", "Example Domain"));
    let err = host.load(dir.path(), tabs).expect_err("tabs-less load must fail");
    let err = err.to_string();
    assert!(
        err.contains("tabs") || err.contains("import"),
        "instantiation should fail on the missing tabs import: {err}"
    );
}

#[test]
fn fuel_of_one_trips_the_limiter() {
    let dir = copy_fixture_to_temp();
    let mut host = ExtensionHost::with_fuel(1).expect("host");
    let tabs = Arc::new(MemoryTabs::new("https://example.com", "Example Domain"));
    let err = host.load(dir.path(), tabs).expect_err("fuel=1 must trip");
    assert!(
        err.to_string().contains("fuel"),
        "expected a fuel error, got {err}"
    );
}

#[test]
fn popup_mapping_rejects_bad_trees() {
    // Root is not a container.
    let nodes = vec![UiNode {
        kind: WidgetKind::Text("nope".to_string()),
        children: vec![],
    }];
    assert!(map_popup(&nodes).is_err());
    // Child index out of range.
    let nodes = vec![UiNode {
        kind: WidgetKind::Column,
        children: vec![7],
    }];
    assert!(map_popup(&nodes).is_err());
    // Cycle: node 1 points back at node 0.
    let nodes = vec![
        UiNode {
            kind: WidgetKind::Column,
            children: vec![1],
        },
        UiNode {
            kind: WidgetKind::Column,
            children: vec![0],
        },
    ];
    assert!(map_popup(&nodes).is_err());
    // A good tree maps.
    let nodes = vec![
        UiNode {
            kind: WidgetKind::Column,
            children: vec![1, 2],
        },
        UiNode {
            kind: WidgetKind::Text("hi".to_string()),
            children: vec![],
        },
        UiNode {
            kind: WidgetKind::Row,
            children: vec![],
        },
    ];
    let widget = map_popup(&nodes).expect("good tree maps");
    assert!(matches!(widget, NativeWidget::Column(_)));
    assert_eq!(
        widget.summarize(),
        "column[text(\"hi\"), row[]]"
    );
}

#[test]
fn load_twice_is_an_error() {
    let dir = copy_fixture_to_temp();
    let mut host = ExtensionHost::new().expect("host");
    let tabs: Arc<dyn TabProvider> =
        Arc::new(MemoryTabs::new("https://example.com", "Example Domain"));
    host.load(dir.path(), Arc::clone(&tabs))
        .expect("first load");
    assert!(host.load(dir.path(), tabs).is_err());
    assert_eq!(host.loaded_ids(), vec!["tab-counter".to_string()]);
}

/// Record 172: a fake capture provider + recording upload, so
/// the archiver guest runs its real pipeline against the real
/// host without a browser or a vault.
#[derive(Default)]
struct FakeArchive {
    posted: std::sync::Mutex<Vec<(String, String, String)>>,
}

impl ArchiveProvider for FakeArchive {
    fn capture_active_tab(&self) -> Result<PageSnapshot, String> {
        Ok(PageSnapshot {
            url: "http://127.0.0.1/page".to_string(),
            title: "after".to_string(),
            serialized_html: "<!DOCTYPE html><html><head><title>after</title></head>                <body><p>mutated-live</p><script>track()</script></body></html>"
                .to_string(),
            assets: vec![CapturedAsset {
                url: "http://127.0.0.1/style.css".to_string(),
                mime_type: "text/css".to_string(),
                data: b"p { color: red; }".to_vec(),
            }],
            captured_at_unix_ms: 1_700_000_000_000,
        })
    }

    fn post_json(
        &self,
        url: &str,
        bearer_token: &str,
        json_body: &str,
    ) -> Result<String, String> {
        self.posted.lock().unwrap().push((
            url.to_string(),
            bearer_token.to_string(),
            json_body.to_string(),
        ));
        Ok("{\"id\":7}".to_string())
    }
}

#[test]
fn archiver_captures_and_posts_to_vault() {
    let dir = copy_named_fixture_to_temp("archiver");
    let mut host = ExtensionHost::new().expect("host");
    let tabs = Arc::new(MemoryTabs::new("http://127.0.0.1/page", "after"));
    let archive = Arc::new(FakeArchive::default());
    let id = host
        .load_with_archive(dir.path(), tabs, archive.clone())
        .expect("load archiver");
    assert_eq!(id, "pluto-archiver");
    let popup = host.popup(&id).expect("popup").expect("popup maps");
    let summary = popup.summarize();
    assert!(summary.contains("Pluto Web Archiver"), "{summary}");
    assert!(summary.contains("btn_save"), "{summary}");
    assert!(summary.contains("quality_slider"), "{summary}");

    let after = host
        .dispatch_ui_event(&id, "btn_save", "click", "")
        .expect("dispatch save")
        .expect("re-rendered");
    let summary = after.summarize();
    assert!(summary.contains("Archived!"), "{summary}");

    let posted = archive.posted.lock().unwrap();
    assert_eq!(posted.len(), 1, "exactly one vault post");
    let (url, token, body) = &posted[0];
    assert_eq!(url, "http://127.0.0.1:8420/api/snapshots");
    assert_eq!(token, "dev-secret-token");
    // The real captured (live) DOM went up, scripts stripped
    // by the guest's default preset, title/url carried.
    assert!(body.contains("mutated-live"), "{body}");
    assert!(body.contains("\"title\":\"after\""), "{body}");
    assert!(!body.contains("track()"), "scripts stripped: {body}");
    assert!(body.contains("style.css"), "asset carried: {body}");
}

#[test]
fn archiver_without_archive_permission_cannot_instantiate() {
    // Same component (it imports archive), manifest re-signed
    // for ui only: the linker never links archive, so
    // instantiation fails — capture is permission-gated at
    // load, not at first use.
    let dir = copy_named_fixture_to_temp("archiver");
    let manifest_path = dir.path().join("manifest.toml");
    let text = std::fs::read_to_string(&manifest_path).expect("read manifest");
    let text = text.replace(
        "permissions = [\"ui\", \"archive\"]",
        "permissions = [\"ui\"]",
    );
    std::fs::write(&manifest_path, text).expect("write manifest");
    let seed: [u8; 32] = [
        1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23,
        24, 25, 26, 27, 28, 29, 30, 31, 32,
    ];
    pluto_ext::sign_extension(dir.path(), &seed).expect("re-sign ui-only");
    let mut host = ExtensionHost::new().expect("host");
    let tabs = Arc::new(MemoryTabs::new("http://127.0.0.1/page", "after"));
    let archive = Arc::new(FakeArchive::default());
    let err = host
        .load_with_archive(dir.path(), tabs, archive)
        .expect_err("archive-less load must fail");
    let err = err.to_string();
    assert!(
        err.contains("archive") || err.contains("import"),
        "instantiation should fail on the missing archive import: {err}"
    );
}

#[test]
fn post_json_loopback_refuses_non_loopback() {
    let err = post_json_loopback("http://example.com/api", "t", "{}")
        .expect_err("non-loopback must be refused");
    assert!(err.contains("not loopback"), "{err}");
    let err = post_json_loopback("https://127.0.0.1:8420/api", "t", "{}")
        .expect_err("https must be refused (plain-HTTP vault)");
    assert!(err.contains("loopback"), "{err}");
}

#[test]
fn post_json_loopback_round_trip() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let mut buf = [0u8; 8192];
        let n = stream.read(&mut buf).expect("read request");
        let request = String::from_utf8_lossy(&buf[..n]).into_owned();
        let body = "{\"id\":9}";
        let response = format!(
            "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).expect("respond");
        request
    });
    let url = format!("http://127.0.0.1:{}/api/snapshots", addr.port());
    let body = post_json_loopback(&url, "dev-secret-token", "{\"x\":1}")
        .expect("loopback post succeeds");
    assert_eq!(body, "{\"id\":9}");
    let request = server.join().expect("server thread");
    assert!(request.starts_with("POST /api/snapshots"), "{request}");
    assert!(
        request.contains("Authorization: Bearer dev-secret-token"),
        "{request}"
    );
    assert!(request.contains("{\"x\":1}"), "{request}");
}

/// The first-party User-Agent catalog (key, label, section),
/// exactly as the shell / pluto-net implement it. The fake
/// provider below serves it so the UA Switcher guest runs its
/// real popup against the real host.
const UA_CATALOG: &[(&str, &str, &str)] = &[
    ("pluto", "Default", "Default"),
    ("windows-firefox", "Windows / Firefox 161", "Desktop"),
    ("linux-firefox", "Linux / Firefox 161", "Desktop"),
    ("freebsd-firefox", "FreeBSD / Firefox 161", "Desktop"),
    ("macos-safari", "Mac OS X / Safari 26", "Desktop"),
    ("windows-edge", "Windows / Edge 145", "Desktop"),
    ("windows-chrome", "Windows / Chrome 158", "Desktop"),
    ("windows-firefox-esr", "Windows / Firefox 153 ESR", "Desktop"),
    ("macos-chrome", "Mac OS X / Chrome 158", "Desktop"),
    ("linux-chrome", "Linux / Chrome 158", "Desktop"),
    ("macos-firefox", "Mac OS X / Firefox 161", "Desktop"),
    ("linux-webkit", "Linux / WebKit", "Desktop"),
    ("windows-webkit", "Windows / WebKit (legacy Safari)", "Desktop"),
    ("android-phone-firefox", "Android Phone / Firefox 161", "Mobile"),
    ("android-phone-chrome", "Android Phone / Chrome 158", "Mobile"),
    ("android-tablet-firefox", "Android Tablet / Firefox 161", "Mobile"),
    ("android-tablet-chrome", "Android Tablet / Chrome 158", "Mobile"),
    ("iphone-safari", "iPhone / Safari 26", "Mobile"),
    ("ipad-safari", "iPad / Safari 26", "Mobile"),
    ("iphone-chrome", "iPhone / Chrome 158", "Mobile"),
    ("iphone-firefox", "iPhone / Firefox 161", "Mobile"),
];

/// In-memory identity provider: holds the switch state, counts
/// preferences requests, rejects unknown keys honestly.
struct FakeIdentity {
    state: std::sync::Mutex<IdentityState>,
    preferences_opened: std::sync::Mutex<usize>,
}

impl FakeIdentity {
    fn new() -> Self {
        Self {
            state: std::sync::Mutex::new(IdentityState {
                active_key: "pluto".to_string(),
                override_for_domain: false,
                random_mode: false,
                current_domain: "example.com".to_string(),
                current_ua: "Pluto/test".to_string(),
            }),
            preferences_opened: std::sync::Mutex::new(0),
        }
    }
}

impl IdentityProvider for FakeIdentity {
    fn profiles(&self) -> Vec<UaProfileInfo> {
        let active = self.state.lock().unwrap().active_key.clone();
        UA_CATALOG
            .iter()
            .map(|(key, label, section)| UaProfileInfo {
                key: key.to_string(),
                label: label.to_string(),
                section: section.to_string(),
                active: *key == active,
            })
            .collect()
    }

    fn state(&self) -> IdentityState {
        self.state.lock().unwrap().clone()
    }

    fn set_active(&self, key: &str) -> Result<String, String> {
        let Some((_, label, _)) = UA_CATALOG.iter().find(|(k, _, _)| *k == key) else {
            return Err(format!("unknown User-Agent profile {key:?}"));
        };
        let mut state = self.state.lock().unwrap();
        state.active_key = key.to_string();
        state.current_ua = format!("{label} (test)");
        Ok(format!("User-Agent set to {label}"))
    }

    fn set_override_for_domain(&self, enabled: bool) -> Result<String, String> {
        self.state.lock().unwrap().override_for_domain = enabled;
        Ok(format!("Override for Domain {enabled}"))
    }

    fn set_random_mode(&self, enabled: bool) -> Result<String, String> {
        self.state.lock().unwrap().random_mode = enabled;
        Ok(format!("Random Mode {enabled}"))
    }

    fn open_preferences(&self) -> Result<String, String> {
        *self.preferences_opened.lock().unwrap() += 1;
        Ok("Preferences requested".to_string())
    }
}

fn load_ua_switcher() -> (ExtensionHost, String, Arc<FakeIdentity>) {
    let dir = copy_named_fixture_to_temp("ua-switcher");
    let mut host = ExtensionHost::new().expect("host");
    let tabs = Arc::new(MemoryTabs::new(
        "https://example.com",
        "Example Domain",
    ));
    let identity = Arc::new(FakeIdentity::new());
    let id = host
        .load_with_identity(dir.path(), tabs, identity.clone())
        .expect("load ua-switcher");
    assert_eq!(id, "ua-switcher");
    (host, id, identity)
}

#[test]
fn ua_switcher_popup_lists_the_catalog() {
    let (host, id, _identity) = load_ua_switcher();
    let popup = host.popup(&id).expect("popup").expect("popup maps");
    let summary = popup.summarize();
    for needle in [
        "Preferences…",
        "Override for Domain",
        "Enable Random Mode",
        "◉ Default",
        "Desktop ▾",
        "Mobile ▾",
        "○ Windows / Firefox 161",
        "○ Windows / Chrome 158",
        "○ Windows / WebKit (legacy Safari)",
        "○ Android Phone / Firefox 161",
        "○ iPhone / Safari 26",
        "○ iPad / Safari 26",
        "Current UA: Pluto/test",
    ] {
        assert!(summary.contains(needle), "popup missing {needle:?}: {summary}");
    }
    // Every catalog entry is a radio button ua:<key>.
    for (key, label, _) in UA_CATALOG {
        assert!(
            summary.contains(&format!("button(\"ua:{key}\"")),
            "popup missing radio for {key} ({label}): {summary}"
        );
    }
}

#[test]
fn ua_switcher_click_switches_the_provider() {
    let (mut host, id, identity) = load_ua_switcher();
    let after = host
        .dispatch_ui_event(&id, "ua:windows-chrome", "click", "")
        .expect("dispatch radio")
        .expect("re-rendered");
    assert_eq!(identity.state().active_key, "windows-chrome");
    let summary = after.summarize();
    assert!(
        summary.contains(
            "button(\"ua:windows-chrome\", \"◉ Windows / Chrome 158\", active=true)"
        ),
        "selected radio is filled + active: {summary}"
    );
    assert!(
        summary.contains("○ Default"),
        "Default radio unselected: {summary}"
    );
    assert!(
        summary.contains("Current UA: Windows / Chrome 158 (test)"),
        "current UA line follows the switch: {summary}"
    );
}

#[test]
fn ua_switcher_toggles_and_preferences_reach_the_provider() {
    let (mut host, id, identity) = load_ua_switcher();
    let after = host
        .dispatch_ui_event(&id, "random", "change", "true")
        .expect("dispatch random on")
        .expect("re-rendered");
    assert!(identity.state().random_mode);
    assert!(
        after
            .summarize()
            .contains("toggle(\"random\", \"Enable Random Mode\", checked=true)"),
        "{}",
        after.summarize()
    );

    let after = host
        .dispatch_ui_event(&id, "override", "change", "true")
        .expect("dispatch override on")
        .expect("re-rendered");
    assert!(identity.state().override_for_domain);
    assert!(
        after.summarize().contains("Domain: example.com"),
        "override on shows the domain: {}",
        after.summarize()
    );

    host.dispatch_ui_event(&id, "override", "change", "false")
        .expect("dispatch override off");
    assert!(!identity.state().override_for_domain);

    host.dispatch_ui_event(&id, "preferences", "click", "")
        .expect("dispatch preferences");
    assert_eq!(*identity.preferences_opened.lock().unwrap(), 1);
}

#[test]
fn ua_switcher_collapsing_desktop_hides_its_entries() {
    let (mut host, id, _identity) = load_ua_switcher();
    let after = host
        .dispatch_ui_event(&id, "toggle-desktop", "click", "")
        .expect("dispatch collapse desktop")
        .expect("re-rendered");
    let summary = after.summarize();
    assert!(summary.contains("Desktop ▸"), "{summary}");
    assert!(
        !summary.contains("Windows / Chrome 158"),
        "desktop entries hidden: {summary}"
    );
    assert!(
        summary.contains("iPhone / Safari 26"),
        "mobile entries still shown: {summary}"
    );

    let after = host
        .dispatch_ui_event(&id, "toggle-desktop", "click", "")
        .expect("dispatch expand desktop")
        .expect("re-rendered");
    assert!(after.summarize().contains("Windows / Chrome 158"));
}

#[test]
fn ua_switcher_unknown_key_error_is_shown_not_silent() {
    let (mut host, id, identity) = load_ua_switcher();
    let after = host
        .dispatch_ui_event(&id, "ua:nope", "click", "")
        .expect("dispatch bad radio")
        .expect("re-rendered");
    assert_eq!(identity.state().active_key, "pluto", "no switch happened");
    assert!(
        after.summarize().contains("Error: unknown User-Agent profile"),
        "error line shown: {}",
        after.summarize()
    );
}

#[test]
fn ua_switcher_without_identity_permission_cannot_instantiate() {
    // Same component (it imports identity), manifest re-signed
    // for ui only: the linker never links identity, so
    // instantiation fails — switching is permission-gated at
    // load, not at first use.
    let dir = copy_named_fixture_to_temp("ua-switcher");
    let manifest_path = dir.path().join("manifest.toml");
    let text = std::fs::read_to_string(&manifest_path).expect("read manifest");
    let text = text.replace(
        "permissions = [\"ui\", \"identity\"]",
        "permissions = [\"ui\"]",
    );
    std::fs::write(&manifest_path, text).expect("write manifest");
    let seed: [u8; 32] = [
        1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23,
        24, 25, 26, 27, 28, 29, 30, 31, 32,
    ];
    pluto_ext::sign_extension(dir.path(), &seed).expect("re-sign ui-only");
    let mut host = ExtensionHost::new().expect("host");
    let tabs = Arc::new(MemoryTabs::new(
        "https://example.com",
        "Example Domain",
    ));
    let identity = Arc::new(FakeIdentity::new());
    let err = host
        .load_with_identity(dir.path(), tabs, identity)
        .expect_err("identity-less load must fail");
    let err = err.to_string();
    assert!(
        err.contains("identity") || err.contains("import"),
        "instantiation should fail on the missing identity import: {err}"
    );
}

/// Reader Focus: a fake capture carrying a small article with
/// nav/script noise, so extraction is proven end to end.
struct ArticleArchive;

impl ArchiveProvider for ArticleArchive {
    fn capture_active_tab(&self) -> Result<PageSnapshot, String> {
        Ok(PageSnapshot {
            url: "https://example.com/story".to_string(),
            title: "The Story".to_string(),
            serialized_html: "<html><body><nav><p>Menu link text that is long enough to pass a naive length filter easily</p></nav>\
                <article><h1>The Story</h1>\
                <p>First paragraph of the story, with enough words to be real article text &amp; more.</p>\
                <script>track()</script>\
                <p>Second paragraph follows here, also long enough to count as readable body text.</p>\
                </article><footer><p>Footer boilerplate that should never reach the reader view at all</p></footer></body></html>"
                .to_string(),
            assets: Vec::new(),
            captured_at_unix_ms: 1_700_000_000_000,
        })
    }

    fn post_json(
        &self,
        _url: &str,
        _bearer_token: &str,
        _json_body: &str,
    ) -> Result<String, String> {
        Err("reader focus never posts".to_string())
    }
}

#[test]
fn reader_focus_extracts_article_text() {
    let dir = copy_named_fixture_to_temp("reader-focus");
    let mut host = ExtensionHost::new().expect("host");
    let tabs = Arc::new(MemoryTabs::new("https://example.com/story", "The Story"));
    let id = host
        .load_with_archive(dir.path(), tabs, Arc::new(ArticleArchive))
        .expect("load reader focus");
    assert_eq!(id, "reader-focus");
    let popup = host.popup(&id).expect("popup").expect("popup maps");
    let summary = popup.summarize();
    assert!(summary.contains("Reader Focus"), "{summary}");
    assert!(summary.contains("First paragraph of the story"), "{summary}");
    assert!(summary.contains("Second paragraph follows"), "{summary}");
    assert!(!summary.contains("Menu link text"), "nav stripped: {summary}");
    assert!(!summary.contains("Footer boilerplate"), "footer stripped: {summary}");
    assert!(!summary.contains("track()"), "script stripped: {summary}");
    assert!(summary.contains("words"), "word count shown: {summary}");

    // Headings-only narrows to the h1.
    let after = host
        .dispatch_ui_event(&id, "headings-only", "change", "true")
        .expect("dispatch headings-only")
        .expect("re-rendered");
    let summary = after.summarize();
    assert!(summary.contains("The Story"), "{summary}");
    assert!(
        !summary.contains("First paragraph"),
        "paragraphs hidden in headings-only: {summary}"
    );
}

#[test]
fn reader_focus_capture_error_is_shown_not_silent() {
    // DenyArchive (the default `load`): capture must surface
    // as an honest error line, never a blank popup.
    let dir = copy_named_fixture_to_temp("reader-focus");
    let mut host = ExtensionHost::new().expect("host");
    let tabs = Arc::new(MemoryTabs::new("https://example.com", "Example Domain"));
    let id = host.load(dir.path(), tabs).expect("load reader focus");
    let popup = host.popup(&id).expect("popup").expect("popup maps");
    let summary = popup.summarize();
    assert!(summary.contains("Error:"), "{summary}");
    assert!(summary.contains("Capture page"), "{summary}");
}

#[test]
fn tab_saver_saves_and_restores_session() {
    let dir = copy_named_fixture_to_temp("tab-saver");
    let mut host = ExtensionHost::new().expect("host");
    let tabs = Arc::new(MemoryTabs::new("https://example.com", "Example Domain"));
    let id = host
        .load(dir.path(), tabs.clone())
        .expect("load tab saver");
    assert_eq!(id, "tab-saver");
    let popup = host.popup(&id).expect("popup").expect("popup maps");
    let summary = popup.summarize();
    assert!(summary.contains("Tab Saver"), "{summary}");
    assert!(summary.contains("1 tab(s) open now"), "{summary}");
    assert!(summary.contains("No saved sessions yet"), "{summary}");

    let after = host
        .dispatch_ui_event(&id, "save", "click", "")
        .expect("dispatch save")
        .expect("re-rendered");
    let summary = after.summarize();
    assert!(summary.contains("Saved Session 1 (1 tab(s))"), "{summary}");
    assert!(summary.contains("Restore Session 1"), "{summary}");

    // Restore with skip-already-open on: nothing new opens.
    let after = host
        .dispatch_ui_event(&id, "restore:0", "click", "")
        .expect("dispatch restore")
        .expect("re-rendered");
    let summary = after.summarize();
    assert!(summary.contains("opened 0 tab(s), skipped 1"), "{summary}");
    assert_eq!(tabs.list_tabs().len(), 1);

    // Skip off: restore reopens the saved URL as a real tab
    // through the provider.
    host.dispatch_ui_event(&id, "skip-open", "change", "false")
        .expect("dispatch skip off");
    let after = host
        .dispatch_ui_event(&id, "restore:0", "click", "")
        .expect("dispatch restore again")
        .expect("re-rendered");
    let summary = after.summarize();
    assert!(summary.contains("opened 1 tab(s)"), "{summary}");
    assert_eq!(tabs.list_tabs().len(), 2);
    assert_eq!(tabs.list_tabs()[1].url, "https://example.com");

    // Delete removes the session.
    let after = host
        .dispatch_ui_event(&id, "delete:0", "click", "")
        .expect("dispatch delete")
        .expect("re-rendered");
    assert!(after.summarize().contains("Deleted Session 1"));
}
