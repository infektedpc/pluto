//! Record 135 grep-gate: the browser remembers its last window
//! size and position and restores them on launch, opening
//! maximised when there is no saved geometry (or the saved rect
//! is unusable). The window itself cannot be moved or resized
//! in the sandbox (no display), so these tests pin the wiring
//! in source the way records 131/134 do — the pure resolve
//! logic is unit-tested in `lib.rs` instead.

use std::path::PathBuf;

fn src_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")
}

fn lib_rs() -> String {
    std::fs::read_to_string(src_dir().join("lib.rs")).expect("lib.rs is readable")
}

/// The body of `fn name(` in the source: from the signature to
/// the next `fn ` at the same indent. Enough to scope a token
/// check to one function.
fn fn_body(src: &str, name: &str) -> String {
    let sig = format!("fn {name}(");
    let start = src
        .find(&sig)
        .unwrap_or_else(|| panic!("lib.rs must contain `{sig}`"));
    let rest = &src[start..];
    let end = rest[1..]
        .find("\n    fn ")
        .map(|i| i + 1)
        .unwrap_or(rest.len());
    rest[..end].to_string()
}

#[test]
fn record135_run_opens_at_the_saved_size() {
    let src = lib_rs();
    let body = fn_body(&src, "run");
    // The window must be created at the saved size — not at
    // the 1024x768 default with a resize after first paint.
    assert!(
        body.contains("settings.size("),
        "run must pass the saved size to Settings::size()"
    );
    assert!(
        body.contains("resolve_window_restore(saved_geometry, None)"),
        "run must resolve the saved geometry before building Settings"
    );
}

#[test]
fn record135_window_events_feed_the_geometry_save() {
    let src = lib_rs();
    let body = fn_body(&src, "window_visibility");
    // Move and close-request events must reach the shell: the
    // position comes from Moved, and the close is the last
    // chance to save.
    assert!(
        body.contains("window::Event::Moved(position)"),
        "window_visibility must map Moved to a message"
    );
    assert!(
        body.contains("Message::WindowMoved(position.x, position.y)"),
        "Moved must carry the position into Message::WindowMoved"
    );
    assert!(
        body.contains("window::Event::CloseRequested"),
        "window_visibility must map CloseRequested to a message"
    );
    assert!(
        body.contains("Message::WindowCloseRequested"),
        "CloseRequested must map to Message::WindowCloseRequested"
    );
}

#[test]
fn record135_init_restores_the_saved_geometry() {
    let src = lib_rs();
    let body = fn_body(&src, "init");
    assert!(
        body.contains("window_restore_task(prefs.window_geometry)"),
        "init must build the restore task from the saved geometry"
    );
}

#[test]
fn record135_restore_task_maximises_without_geometry() {
    let src = lib_rs();
    let body = fn_body(&src, "window_restore_task");
    // No saved geometry (or an unusable rect) resolves to
    // Maximized — and maximised means the shell maximises the
    // window, never a fake fullscreen that would hide the
    // header bar and the tabs in it.
    assert!(
        body.contains("WindowRestore::Maximized"),
        "window_restore_task must handle the Maximized restore"
    );
    assert!(
        body.contains("window::maximize::<cosmic::Action<Message>>("),
        "the Maximized restore must call window::maximize"
    );
    assert!(
        body.contains("window::monitor_size("),
        "the restore must resolve against the live monitor size"
    );
}

#[test]
fn record135_geometry_persists_in_preferences_json() {
    let src = lib_rs();
    // The geometry lives in the same preferences.json as the
    // other shell prefs — no new config location.
    assert!(
        src.contains("window_geometry: Option<WindowGeometry>"),
        "ShellPrefs must carry the saved window geometry"
    );
    assert!(
        src.contains("\"window_geometry\""),
        "preferences.json must carry a window_geometry key"
    );
    assert!(
        src.contains("fn parse_window_geometry"),
        "the loader must decode the window_geometry object"
    );
}

#[test]
fn record135_off_screen_geometry_falls_back_to_maximised() {
    let src = lib_rs();
    let body = fn_body(&src, "resolve_window_restore");
    // A saved rect from a monitor that is gone must not open
    // off-screen: the resolve must detect it and maximise.
    assert!(
        body.contains("Fully off-screen"),
        "resolve_window_restore must detect a fully off-screen rect"
    );
    assert!(
        body.contains("GEOMETRY_MIN_VISIBLE"),
        "resolve_window_restore must keep part of the window on-screen"
    );
}
