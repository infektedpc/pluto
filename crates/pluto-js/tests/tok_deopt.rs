//! Deopt routing proof (2026-12-16): a tok-js tab whose page
//! script/module hits a parse-level gap or compile-time pool
//! cap swaps whole-tab to QuickJS for the rest of the
//! document, re-runs the failing script/module verbatim, and
//! retries tok-js on the next navigation. Genuine syntax
//! errors and host expression reads never deopt.
//!
//! Deterministic trigger: `"1;".repeat(80_000)` exceeds the
//! tok-js token pool cap pre-execution (STATUS_PARSE, atomic)
//! and is valid JS QuickJS accepts. Own process: tok-js
//! claims its one realm here; the phases run sequentially in
//! one tab, which is also the swap/retry sequence under test.
//!
//! Run: cargo test -p pluto-js --features tok-js \
//!   --test tok_deopt -- --nocapture
#![cfg(feature = "tok-js")]

use std::sync::Arc;

use pluto_js::bindings::fetch::{FetchBackend, FetchCompletion, FetchRequest};
use pluto_js::bindings::storage::MemoryStorageBackend;
use pluto_js::bindings::test_host::TestHost;
use pluto_js::{RealmConfig, TabEngine, TabEngineKind};

/// Fetch backend that only tracks the document origin
/// (storage keying); no fetch is ever started here.
struct OriginFetch;

impl FetchBackend for OriginFetch {
    fn start_fetch(&self, _request: FetchRequest, _done: std::sync::mpsc::Sender<FetchCompletion>) {
    }
    fn document_origin(&self) -> Option<pluto_ipc::Origin> {
        Some(pluto_ipc::Origin::from_url("https://example.com/"))
    }
}

fn eval(tab: &mut TabEngine, source: &str) -> String {
    tab.eval_to_string(source)
        .unwrap_or_else(|e| panic!("eval {source:?} failed: {e}"))
}

#[test]
fn deopt_swap_and_navigation_retry() {
    let (mut tab, actual) =
        TabEngine::new(TabEngineKind::TokJs, &RealmConfig::default()).expect("tab creates");
    assert_eq!(actual, TabEngineKind::TokJs);
    assert_eq!(tab.kind(), TabEngineKind::TokJs);
    assert_eq!(tab.preferred_kind(), TabEngineKind::TokJs);
    assert_eq!(tab.deopt_count(), 0);

    tab.set_viewport(800.0, 600.0);
    tab.set_device_pixel_ratio(2.0);
    tab.set_dom_host_send(Box::new(TestHost::from_html(
        "<!doctype html><title>deopt</title><body>\
         <div id=\"out\">before</div><div id=\"keep\">before</div></body>",
    )));
    tab.set_fetch_backend(Arc::new(OriginFetch));
    tab.set_sw_bypass_backend(Arc::new(OriginFetch));
    tab.set_sw_client(4242);
    tab.set_storage_backend(Arc::new(MemoryStorageBackend::new()));
    tab.set_history_length(3, 1);

    // Early script on tok-js: DOM + storage + window.name +
    // history + console + a buffered navigation request.
    tab.eval_script(
        "globalThis.__early = 'gone';\
         document.getElementById('keep').textContent = 'kept';\
         localStorage.setItem('k', 'v1');\
         sessionStorage.setItem('s', 'sv');\
         window.name = 'named';\
         history.pushState({n: 1}, '');\
         console.log('early-console');\
         location.assign('/buffered');",
        "early.js",
    )
    .expect("early script runs on tok-js");
    assert_eq!(tab.kind(), TabEngineKind::TokJs);
    let pre_swap = eval(
        &mut tab,
        "[history.length, JSON.stringify(history.state), window.name,\
          window.innerWidth, window.devicePixelRatio].join('/')",
    );

    // Control: genuine syntax error stays on tok-js, recorded.
    tab.eval_script("var x =;", "bad.js")
        .expect("recorded, not returned");
    assert_eq!(
        tab.kind(),
        TabEngineKind::TokJs,
        "genuine syntax error deopted"
    );
    assert_eq!(tab.deopt_count(), 0);
    assert!(
        tab.script_errors()
            .iter()
            .any(|e| e.contains("SyntaxError")),
        "syntax error recorded: {:?}",
        tab.script_errors()
    );

    // Control: host expression reads never deopt, even on a
    // pool-cap source.
    let big = "1;".repeat(80_000);
    assert!(tab.eval_value(&big).is_err(), "pool-cap eval_value errors");
    assert!(
        tab.eval_to_string(&big).is_err(),
        "pool-cap eval_to_string errors"
    );
    assert_eq!(tab.kind(), TabEngineKind::TokJs, "host read deopted");
    assert_eq!(tab.deopt_count(), 0);

    // Pool-cap page script: whole tab swaps to QuickJS and
    // the script re-runs verbatim there.
    let deopt_script = format!(
        "{big}globalThis.__marker = 'ran';\
         document.getElementById('out').textContent = 'after-deopt';"
    );
    tab.eval_script(&deopt_script, "big.js")
        .expect("deopt script runs on QuickJS");
    assert_eq!(tab.kind(), TabEngineKind::QuickJs, "tab did not swap");
    assert_eq!(tab.preferred_kind(), TabEngineKind::TokJs);
    assert_eq!(tab.deopt_count(), 1);
    assert_eq!(
        eval(&mut tab, "globalThis.__marker"),
        "ran",
        "marker observable"
    );
    assert_eq!(
        eval(&mut tab, "typeof globalThis.__early"),
        "undefined",
        "earlier JS global is the documented heap loss"
    );
    assert_eq!(
        eval(&mut tab, "document.getElementById('keep').textContent"),
        "kept",
        "earlier DOM mutation intact (shared DomHost)"
    );
    assert_eq!(
        eval(&mut tab, "document.getElementById('out').textContent"),
        "after-deopt"
    );
    assert_eq!(
        eval(&mut tab, "localStorage.getItem('k')"),
        "v1",
        "storage intact"
    );
    assert_eq!(
        eval(&mut tab, "sessionStorage.getItem('s')"),
        "sv",
        "session intact"
    );
    assert_eq!(
        eval(
            &mut tab,
            "[history.length, JSON.stringify(history.state), window.name,\
              window.innerWidth, window.devicePixelRatio].join('/')"
        ),
        pre_swap,
        "history/window.name/viewport/DPR carried over"
    );
    assert!(
        tab.script_errors()
            .iter()
            .any(|e| e.contains("SyntaxError")),
        "buffered script errors carried over: {:?}",
        tab.script_errors()
    );
    let console = tab.take_console_lines();
    assert!(
        console
            .iter()
            .any(|(level, msg)| level == "log" && msg.contains("early-console")),
        "buffered console carried over: {console:?}"
    );
    assert!(
        console
            .iter()
            .any(|(level, msg)| level == "error" && msg.contains("SyntaxError")),
        "buffered error rides the console drain: {console:?}"
    );
    let navigations = tab.take_tok_navigations();
    assert!(
        navigations
            .iter()
            .any(|(url, _)| url.ends_with("/buffered")),
        "buffered navigation carried over: {navigations:?}"
    );

    // Subsequent scripts run on QuickJS; genuine syntax
    // errors record there too.
    tab.eval_script("globalThis.__after = 1;", "after.js")
        .unwrap();
    assert_eq!(eval(&mut tab, "globalThis.__after"), "1");
    tab.eval_script("var y =;", "bad2.js").unwrap();
    assert_eq!(tab.kind(), TabEngineKind::QuickJs);

    // Next navigation retries tok-js.
    tab.navigate().expect("navigate");
    assert_eq!(
        tab.kind(),
        TabEngineKind::TokJs,
        "navigation did not retry tok-js"
    );
    assert_eq!(tab.deopt_count(), 1);
    assert_eq!(eval(&mut tab, "typeof globalThis.__marker"), "undefined");
    assert_eq!(
        eval(&mut tab, "localStorage.getItem('k')"),
        "v1",
        "storage persists"
    );
    assert_eq!(
        eval(&mut tab, "window.name"),
        "named",
        "window.name syncs from host"
    );
    tab.set_history_length(3, 1);

    // Module phase. Control first: genuine module syntax
    // error stays on tok-js, recorded.
    tab.eval_script(
        "globalThis.__modEarly = 'gone';\
         window.addEventListener('resize', function() {\
           localStorage.setItem('resizeSeen', '1');\
         });",
        "mod-early.js",
    )
    .unwrap();
    tab.start_module_async("https://example.com/bad.js", "var x =;")
        .expect("recorded, not returned");
    assert_eq!(
        tab.kind(),
        TabEngineKind::TokJs,
        "genuine module syntax deopted"
    );
    assert_eq!(tab.deopt_count(), 1);
    assert!(
        tab.script_errors()
            .iter()
            .any(|e| e.contains("SyntaxError")),
        "module syntax error recorded: {:?}",
        tab.script_errors()
    );

    // Pool-cap entry module with a dependency in the shared
    // module-source graph: swaps, drains the queued resize
    // dispatch into tok first, evaluates on QuickJS against
    // the adopted graph.
    tab.module_sources().insert(
        "https://example.com/dep.js",
        "export const n = 42;".to_string(),
    );
    tab.dispatch_window_event("resize");
    let module_source = format!(
        "import {{ n }} from 'https://example.com/dep.js';{big}\
         globalThis.__modMarker = 'mod:' + n;"
    );
    tab.start_module_async("https://example.com/entry.js", &module_source)
        .expect("deopt module starts on QuickJS");
    assert_eq!(
        tab.kind(),
        TabEngineKind::QuickJs,
        "module deopt did not swap"
    );
    assert_eq!(tab.deopt_count(), 2);
    tab.run_until_idle().expect("module settles");
    assert_eq!(
        eval(&mut tab, "globalThis.__modMarker"),
        "mod:42",
        "module evaluated on QuickJS with adopted graph"
    );
    assert_eq!(eval(&mut tab, "typeof globalThis.__modEarly"), "undefined");
    assert_eq!(
        eval(&mut tab, "localStorage.getItem('resizeSeen')"),
        "1",
        "queued dispatch drained into tok before swap"
    );

    // And navigation retries tok-js again; a plain script
    // runs there.
    tab.navigate().expect("navigate again");
    assert_eq!(tab.kind(), TabEngineKind::TokJs);
    tab.eval_script("globalThis.__back = 'tok';", "back.js")
        .unwrap();
    assert_eq!(eval(&mut tab, "globalThis.__back"), "tok");
}
