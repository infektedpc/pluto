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
use pluto_ext::{ExtensionHost, MemoryTabs, NativeWidget, TabProvider, map_popup};
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("tab-counter")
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
fn decode_fixture_wasm(dir: &Path) {
    let encoded = std::fs::read_to_string(fixture_dir().join("extension.wasm.b64"))
        .expect("fixture .b64 present");
    let bytes = decode_base64(&encoded).expect("fixture decodes");
    std::fs::write(dir.join("extension.wasm"), bytes).expect("write fixture wasm");
}

fn copy_fixture_to_temp() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::copy(
        fixture_dir().join("manifest.toml"),
        dir.path().join("manifest.toml"),
    )
    .expect("copy fixture");
    decode_fixture_wasm(dir.path());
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
