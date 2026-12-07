//! Record 131 grep-gate: the bottom tab bar's animations are
//! deleted, not disabled — the slide-up curtain, the blank-page
//! logo splash, and the decoration flags must not come back.
//! These tests read the source tree (via `CARGO_MANIFEST_DIR`)
//! instead of the crate, so the forbidden tokens can appear here
//! in the token list without tripping the gate themselves.

use std::path::PathBuf;

fn src_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")
}

fn lib_rs() -> String {
    std::fs::read_to_string(src_dir().join("lib.rs")).expect("lib.rs is readable")
}

#[test]
fn record131_tab_anim_module_is_gone() {
    assert!(
        !src_dir().join("tab_anim.rs").exists(),
        "src/tab_anim.rs was deleted in record 131"
    );
}

#[test]
fn record131_no_tab_transition_or_decoration_tokens_in_lib_rs() {
    let src = lib_rs();
    // Slide-up / splash tokens.
    for token in [
        "tab_anim",
        "TabTransition",
        "TabTransitionTick",
        "transition_overlay",
        "splash_logo",
        "SPLASH_LOGO",
        "ORBIT_TAGLINE",
        "TAB_BAR_HEIGHT",
    ] {
        assert!(
            !src.contains(token),
            "record 131 removed `{token}` from lib.rs"
        );
    }
    // Decoration-flag tokens: CSD is unconditional now, so the
    // old flags and the session auto-detect must not return.
    for token in [
        "parse_decorations_arg",
        "use_client_decorations",
        "--csd",
        "--ssd",
        "client-decorations",
        "server-decorations",
    ] {
        assert!(
            !src.contains(token),
            "record 131 removed `{token}` from lib.rs"
        );
    }
}

#[test]
fn record131_run_forces_client_side_decorations() {
    // `run()` sets the decorations flag to `true` and passes it
    // through, so `init` always shows the header bar (with the
    // tabs in it).
    let src = lib_rs();
    assert!(
        src.contains("let client_decorations = true;"),
        "run() must set client_decorations=true unconditionally"
    );
    assert!(
        src.contains("cosmic::app::run::<PlutoBrowser>(settings, client_decorations)"),
        "run() must pass the forced flag through to libcosmic"
    );
    assert!(
        src.contains("fn header_center(&self) -> Vec<Element<'_, Message>>"),
        "the tab strip must live in header_center"
    );
}
