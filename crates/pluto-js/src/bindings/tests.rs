//! Binding tests (wave 2a): every item of §(f) 1–5 exercised
//! through `TabJs` + the [`TestHost`], plus the wrapper-identity /
//! stale-key / symbol-registry evidence the task requires.
//!
//! The tests run page JS and assert on the DOM (via the host) and on
//! JS-visible values (via `TabJs::eval_value`), so a passing test
//! means the whole crossing works — not just the Rust side.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::mpsc;

use pluto_ipc::{Origin, RequestMode};

use crate::bindings::events::TypedEventKind;
use crate::bindings::fetch::FetchStreamEvent;
use crate::bindings::fetch::{
    FetchBackend, FetchCompletion, FetchError, FetchRequest, FetchResponse, ResponseType,
};
use crate::bindings::test_host::{TestHost, TestHostLog};
use crate::bindings::websocket::{WebSocketBackend, WsConnectRequest, WsEvent};
use crate::engine::JsValue;
use crate::host::DomHost;
use crate::observers::ComputedIntersection;
use crate::realm::RealmConfig;
use crate::tab::TabJs;

pub(crate) const DOC: &str = r#"<!doctype html>
<html><head><title>Test Page</title></head><body>
<div id="app" class="root"><p id="para">Hello</p><button id="btn">Click</button></div>
<ul id="list"><li class="item">one</li><li class="item">two</li><li class="item">three</li></ul>
</body></html>"#;

pub(crate) fn test_tab() -> TabJs {
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(TestHost::from_html(DOC)));
    tab
}

/// Run `source` as a script task, then drive the loop to idle.
pub(crate) fn run(tab: &mut TabJs, source: &str) {
    tab.eval_script(source, "test.js").unwrap();
    tab.run_until_idle().unwrap();
}

pub(crate) fn read_str(tab: &mut TabJs, source: &str) -> String {
    match tab.eval_value(source).unwrap() {
        JsValue::String(s) => s,
        other => panic!("expected a string from `{source}`, got {other:?}"),
    }
}

pub(crate) fn read_num(tab: &mut TabJs, source: &str) -> f64 {
    match tab.eval_value(source).unwrap() {
        JsValue::Number(n) => n,
        other => panic!("expected a number from `{source}`, got {other:?}"),
    }
}

pub(crate) fn read_bool(tab: &mut TabJs, source: &str) -> bool {
    match tab.eval_value(source).unwrap() {
        JsValue::Bool(b) => b,
        other => panic!("expected a bool from `{source}`, got {other:?}"),
    }
}

/// A fake backend: records requests, answers every fetch with the
/// same canned response (synchronously, on the calling thread — the
/// loop still resolves through the Networking task queue).
struct FakeBackend {
    requests: Arc<Mutex<Vec<FetchRequest>>>,
    response: FetchResponse,
    error: Option<FetchError>,
    /// The document origin this backend fetches for, if any:
    /// `fetch_impl` reads it for the realm-side gate call
    /// (`check_fetch_allowed`), which since the Stage 9 Rec 2
    /// completion is a pass-through — cross-origin enforcement
    /// lives browser-side, not in the realm. `None` means the
    /// realm cannot know the origin.
    origin: Option<Origin>,
}

impl FakeBackend {
    fn ok(body: &str) -> (Arc<Self>, Arc<Mutex<Vec<FetchRequest>>>) {
        Self::ok_with_origin(body, None)
    }

    fn ok_with_origin(
        body: &str,
        origin: Option<Origin>,
    ) -> (Arc<Self>, Arc<Mutex<Vec<FetchRequest>>>) {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let backend = Arc::new(Self {
            requests: Arc::clone(&requests),
            response: FetchResponse {
                status: 200,
                status_text: "OK".to_string(),
                headers: vec![
                    ("content-type".to_string(), "application/json".to_string()),
                    ("x-test".to_string(), "yes".to_string()),
                ],
                body: body.as_bytes().to_vec(),
                response_type: ResponseType::Basic,
            },
            error: None,
            origin,
        });
        (backend, requests)
    }

    fn failing(error: FetchError) -> Arc<Self> {
        Arc::new(Self {
            requests: Arc::new(Mutex::new(Vec::new())),
            response: FetchResponse {
                status: 0,
                status_text: String::new(),
                headers: Vec::new(),
                body: Vec::new(),
                response_type: ResponseType::Opaque,
            },
            error: Some(error),
            origin: None,
        })
    }
}

impl FetchBackend for FakeBackend {
    fn document_origin(&self) -> Option<Origin> {
        self.origin.clone()
    }

    fn start_fetch(&self, request: FetchRequest, done: mpsc::Sender<FetchCompletion>) {
        let id = request.id;
        self.requests.lock().unwrap().push(request);
        let result = match &self.error {
            Some(e) => Err(e.clone()),
            None => Ok(self.response.clone()),
        };
        let _ = done.send(FetchCompletion { id, result });
    }
}

// ---------------------------------------------------------------- window

#[test]
fn window_identity_and_document() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__r = [
           window === globalThis,
           window.window === window,
           window.self === window,
           window.parent === window,
           window.top === window,
           window.opener,
           typeof document,
           document.nodeType,
           document.documentElement.tagName,
           document.nodeName,
         ].join(',');",
    );
    assert_eq!(
        read_str(&mut tab, "__r"),
        // `window.opener` is `null` with no opener; `join` renders
        // it as an empty slot.
        "true,true,true,true,true,,object,9,HTML,#document"
    );
}

#[test]
fn record126_css_namespace_supports_and_escape() {
    // Record 126: the `CSS` namespace — `CSS.supports` reuses the
    // `@supports` evaluator, `CSS.escape` serializes an identifier.
    // Before this the global did not exist and any page calling
    // `CSS.supports(...)` died with a ReferenceError (the WPT
    // interpolation harness calls it in every test).
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__r = [
           typeof CSS,
           CSS.supports('display', 'grid'),
           CSS.supports('border-left-style', 'dotted'),
           CSS.supports('border-left-style', 'initial'),
           CSS.supports('color', 'revert-rule'),
           CSS.supports('foo', 'bar'),
           CSS.supports('(display: grid)'),
           CSS.supports('(foo: bar)'),
           CSS.escape('hello'),
           CSS.escape('1abc'),
           CSS.escape('-1'),
           CSS.escape('-'),
           CSS.escape('foo bar'),
           CSS.escape('a.b'),
           CSS.escape(''),
         ].join('|');",
    );
    assert_eq!(
        read_str(&mut tab, "__r"),
        // `-1`: the leading `-` is a valid ident start and stays;
        // only the digit escapes.
        "object|true|true|true|true|false|true|false|hello|\\31 abc|-\\31 |\\-|foo\\ bar|a\\.b|"
    );
}

#[test]
fn record126_document_create_event_and_init() {
    // Record 126: the legacy `document.createEvent` constructor
    // (WPT's `testConstants` helper calls it in `setup()`; without
    // it the file errors before any test runs) plus the `init*`
    // methods that initialize the untyped event.
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__e = document.createEvent('Event'); \
         globalThis.__e.initEvent('click', true, true); \
         globalThis.__c = document.createEvent('CustomEvent'); \
         globalThis.__c.initCustomEvent('go', false, false, 42); \
         globalThis.__m = document.createEvent('MouseEvent'); \
         globalThis.__m.initMouseEvent('click', true, true, null, 0, 0, 0, 7, 8, false, false, false, false, 1, null); \
         globalThis.__r = [ \
           __e instanceof Event, __e.type, __e.bubbles, __e.cancelable, \
           __c instanceof CustomEvent, __c instanceof Event, __c.detail, \
           __m instanceof MouseEvent, __m.clientX, __m.clientY, __m.button, \
           document.createEvent('UIEvent') instanceof Event, \
         ].join('|');",
    );
    assert_eq!(
        read_str(&mut tab, "__r"),
        "true|click|true|true|true|true|42|true|7|8|1|true"
    );
    run(
        &mut tab,
        "globalThis.__r2 = 'no-throw'; \
         try { document.createEvent('NoSuchEvent'); globalThis.__r2 = 'no-throw'; } \
         catch (e) { globalThis.__r2 = e.name; }",
    );
    assert_eq!(read_str(&mut tab, "__r2"), "NotSupportedError");
}

#[test]
fn record130_create_event_uninitialized_dispatch_throws() {
    // Record 130: an event from `document.createEvent` cannot
    // be dispatched until an `init*` method runs (DOM:
    // `InvalidStateError`).
    let mut tab = test_tab();
    run(
        &mut tab,
        "const btn = document.getElementById('btn'); \
         let r = []; \
         const e = document.createEvent('Event'); \
         try { btn.dispatchEvent(e); r.push('no-throw'); } catch (err) { r.push(err.name); } \
         e.initEvent('click', true, true); \
         r.push(btn.dispatchEvent(e)); \
         globalThis.__r = r.join('|');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "InvalidStateError|true");
}

#[test]
fn record130_create_event_new_interfaces() {
    // Record 130: `createEvent` accepts the device-motion /
    // orientation interfaces and the legacy `HTMLEvents` /
    // `SVGEvents` aliases, returning an event-shaped object.
    let mut tab = test_tab();
    run(
        &mut tab,
        "let r = []; \
         for (const iface of ['DeviceMotionEvent', 'DeviceOrientationEvent', 'HTMLEvents', 'SVGEvents']) { \
           try { const e = document.createEvent(iface); r.push(e instanceof Event); } \
           catch (err) { r.push(err.name); } \
         } \
         globalThis.__r = r.join('|');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "true|true|true|true");
}

#[test]
fn record130_init_event_requires_type_and_clears_flags() {
    // Record 130: `initEvent` with no arguments throws
    // `TypeError`, and re-initializing clears the propagation
    // flags `stopPropagation` set.
    let mut tab = test_tab();
    run(
        &mut tab,
        "let r = []; \
         const e = document.createEvent('Event'); \
         try { e.initEvent(); r.push('no-throw'); } catch (err) { r.push(err.name); } \
         e.initEvent('x', false, false); \
         e.stopPropagation(); \
         r.push(e.cancelBubble); \
         e.initEvent('y', false, false); \
         r.push(e.cancelBubble); r.push(e.type); \
         globalThis.__r = r.join('|');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "TypeError|true|false|y");
}

#[test]
fn record130_cancel_bubble_is_set_true_only() {
    // Record 130: assigning `false` to `cancelBubble` has no
    // effect — only `stopPropagation` sets it.
    let mut tab = test_tab();
    run(
        &mut tab,
        "const e = new Event('x'); \
         e.cancelBubble = true; \
         const a = e.cancelBubble; \
         e.cancelBubble = false; \
         const b = e.cancelBubble; \
         e.stopPropagation(); \
         const c = e.cancelBubble; \
         globalThis.__r = [a, b, c].join('|');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "true|true|true");
}

#[test]
fn record130_stopped_before_dispatch_runs_no_listeners() {
    // Record 130: an event whose propagation was stopped before
    // dispatch runs no listeners, and dispatch clears the flag
    // so the event can be re-dispatched clean.
    let mut tab = test_tab();
    run(
        &mut tab,
        "let n = 0; \
         const btn = document.getElementById('btn'); \
         btn.addEventListener('x', () => { n++; }); \
         const e = new Event('x', { bubbles: true }); \
         e.stopPropagation(); \
         btn.dispatchEvent(e); \
         const after = e.cancelBubble; \
         btn.dispatchEvent(new Event('x', { bubbles: true })); \
         globalThis.__r = [n, after].join('|');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "1|false");
}

#[test]
fn record130_page_transition_event() {
    // Record 130: `PageTransitionEvent` exists, extends
    // `Event`, and carries `persisted` (default `false`).
    let mut tab = test_tab();
    run(
        &mut tab,
        "const a = new PageTransitionEvent('pageshow', { persisted: true }); \
         const b = new PageTransitionEvent('pagehide'); \
         globalThis.__r = [a instanceof Event, a instanceof PageTransitionEvent, a.persisted, b.persisted, a.type].join('|');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "true|true|true|false|pageshow");
}

#[test]
fn record130_dom_exception_global() {
    // Record 130: a real `DOMException` global with the legacy
    // code table (`InvalidStateError` is 11) and
    // `e.constructor === DOMException`.
    let mut tab = test_tab();
    run(
        &mut tab,
        "const e = new DOMException('bad state', 'InvalidStateError'); \
         const d = new DOMException(); \
         globalThis.__r = [e instanceof DOMException, e.name, e.code, e.message, e.constructor === DOMException, DOMException.INVALID_STATE_ERR, d.name, d.code, d.message].join('|');",
    );
    assert_eq!(
        read_str(&mut tab, "__r"),
        "true|InvalidStateError|11|bad state|true|11|Error|0|"
    );
}

#[test]
fn record130_throw_dom_is_dom_exception() {
    // Record 130: DOM errors thrown by bindings are real
    // `DOMException`s (`NotSupportedError` is code 9), not
    // plain `Error`s with `name` set.
    let mut tab = test_tab();
    run(
        &mut tab,
        "let r = []; \
         try { document.createEvent('NoSuchEvent'); } catch (e) { r.push(e instanceof DOMException, e.name, e.code, e.constructor === DOMException); } \
         globalThis.__r = r.join('|');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "true|NotSupportedError|9|true");
}

#[test]
fn timer_and_raf_maps_are_not_reachable_by_name() {
    // Wave-1 gap (a), fixed: the Maps live behind a symbol key.
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__r = [
           typeof __pluto_timers,
           typeof __pluto_raf,
           ('__pluto_timers' in globalThis),
         ].join(',');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "undefined,undefined,false");
    // …and the timers still work.
    run(&mut tab, "let n = 0; setTimeout(() => { n = 7; }, 0);");
    assert_eq!(read_num(&mut tab, "n"), 7.0);
}

#[test]
fn document_basics() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__r = [
           document.body.tagName,
           document.head.tagName,
           document.title,
           document.getElementById('para').textContent,
           document.getElementById('missing'),
         ].join('|');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "BODY|HEAD|Test Page|Hello|");
}

#[test]
fn document_title_is_writable() {
    let mut tab = test_tab();
    run(&mut tab, "document.title = 'New Title';");
    assert_eq!(read_str(&mut tab, "document.title"), "New Title");
}

// ---------------------------------------------------------------- document

#[test]
fn query_selector_uses_the_host_matcher() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__r = [
           document.querySelector('#para').textContent,
           document.querySelectorAll('.item').length,
           document.querySelector('div p').id,
           document.querySelector('ul > li').textContent,
           document.querySelector('li:first-child').textContent,
           document.querySelector('[id=\"btn\"]').tagName,
           document.querySelector('div, p').tagName,
           document.querySelector('.missing'),
           document.querySelectorAll('p.missing').length,
         ].join('|');",
    );
    assert_eq!(
        read_str(&mut tab, "__r"),
        "Hello|3|para|one|one|BUTTON|DIV||0"
    );
}

#[test]
fn element_query_selector_is_scoped() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const list = document.getElementById('list'); \
         globalThis.__r = [
           list.querySelectorAll('li').length,
           list.querySelector('li:last-child').textContent,
           list.querySelector('#para'),
         ].join('|');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "3|three|");
}

// ---------------------------------------------------------------- Round 2
// (record 87): index-seeded + cached querySelector(All).

/// A doc with nested structure, duplicate classes, and an element
/// that moves — the seeded/cached paths must agree with the walk
/// on every selector shape.
const QUERY_DOC: &str = r#"<!doctype html><html><body>
<main id="main"><section class="card featured"><h2>one</h2><p class="body">a</p></section>
<section class="card"><h2>two</h2><p class="body">b</p></section></main>
<aside><p class="body">c</p><a href="/x" class="body">d</a></aside>
</body></html>"#;

fn query_tab() -> TabJs {
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(TestHost::from_html(QUERY_DOC)));
    tab
}

#[test]
fn query_selector_seeded_results_match() {
    let mut tab = query_tab();
    run(
        &mut tab,
        "globalThis.__r = [
           document.querySelector('#main').tagName,
           document.querySelectorAll('.card').length,
           document.querySelectorAll('.body').length,
           document.querySelector('main .body').textContent,
           document.querySelectorAll('section.card').length,
           document.querySelectorAll('section, aside').length,
           document.querySelectorAll('p.body, a.body').length,
           document.querySelectorAll('[href]').length,
           document.querySelector('p:first-child').textContent,
           document.querySelectorAll('aside .body').length,
           document.getElementById('main').querySelectorAll('.body').length,
         ].join('|');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "MAIN|2|4|a|2|3|4|1|c|2|2");
}

#[test]
fn query_selector_in_template_content_finds_unindexed_nodes() {
    // Regression: `t.content.querySelector('b')` seeded to an
    // empty set (template contents are never indexed) instead of
    // falling back to the walk, so it returned null. The same
    // applies to querySelector(All) on a detached subtree.
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(TestHost::from_html(
        "<!doctype html><html><body>\
         <template id=\"t\"><p class=\"in\">Hello <b>world</b></p></template>\
         <div id=\"out\"></div></body></html>",
    )));
    run(
        &mut tab,
        "const t = document.querySelector('template'); \
         globalThis.__r = [t.content.querySelector('b').textContent, \
         t.content.querySelectorAll('.in').length, \
         t.content.querySelectorAll('p').length].join('|');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "world|1|1");
    // A detached subtree built by JS queries by walk too.
    run(
        &mut tab,
        "const d = document.createElement('div'); \
         d.innerHTML = '<span class=\"x\">hi</span>'; \
         globalThis.__r = d.querySelector('.x').textContent;",
    );
    assert_eq!(read_str(&mut tab, "__r"), "hi");
}

#[test]
fn query_selector_cache_invalidates_on_mutation() {
    let mut tab = query_tab();
    run(
        &mut tab,
        "globalThis.__r = [
           document.querySelectorAll('.card').length,
           document.querySelectorAll('.card').length,
         ].join('|');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "2|2");
    // A class change moves an element between result sets: the
    // second query must see it, not the cached set.
    run(
        &mut tab,
        "document.querySelector('aside').className = 'card'; \
         globalThis.__r = document.querySelectorAll('.card').length;",
    );
    assert_eq!(read_num(&mut tab, "__r"), 3.0);
    // Removing an element drops it from the results.
    run(
        &mut tab,
        "document.body.removeChild(document.querySelector('aside')); \
         globalThis.__r = [document.querySelectorAll('.card').length, document.querySelector('aside')].join('|');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "2|");
    // Appending a new match adds it — and getElementById finds it
    // without a walk.
    run(
        &mut tab,
        "const d = document.createElement('div'); d.id = 'fresh'; d.className = 'card'; \
         document.body.appendChild(d); \
         globalThis.__r = [document.querySelectorAll('.card').length, document.getElementById('fresh').tagName].join('|');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "3|DIV");
    // An id change moves the getElementById answer.
    run(
        &mut tab,
        "document.getElementById('fresh').id = 'moved'; \
         globalThis.__r = [document.getElementById('fresh'), document.getElementById('moved').tagName].join('|');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "|DIV");
}

/// Round 2 (record 87) lookup benchmark: same fixed ~2k-element
/// document as the parse bench, timed through the `TestHost`
/// (`DomHost` trait) so the numbers cover the seeded + cached
/// paths. Prints medians; asserts only that the answers are right
/// (timing is a measurement, not a contract).
#[test]
fn query_selector_lookup_reports_timing() {
    let mut html = String::from(
        "<!DOCTYPE html><html><head><title>bench</title></head><body><main id=\"main\">",
    );
    for i in 0..2000 {
        if i % 10 == 0 {
            html.push_str(&format!(
                "<section id=\"sec-{i}\" class=\"card featured\"><h2>S{i}</h2><p class=\"body\">T{i}</p></section>"
            ));
        } else {
            html.push_str(&format!(
                "<div class=\"item\" data-n=\"{i}\"><span class=\"label\">Item {i}</span></div>"
            ));
        }
    }
    html.push_str("</main></body></html>");
    let host = TestHost::from_html(&html);
    let root = host.dom.root().unwrap();
    // Correctness first: the seeded paths must agree with the walk.
    assert_eq!(host.query_selector_all(root, ".item").len(), 1800);
    assert_eq!(host.query_selector_all(root, ".card").len(), 200);
    assert!(host.query_selector(root, "#sec-1500").is_some());
    assert_eq!(
        host.get_element_by_id("sec-1990").map(|k| host.dom.tag(k)),
        Some(Some("section"))
    );
    assert_eq!(host.query_selector_all(root, "main .body").len(), 200);
    assert_eq!(host.query_selector_all(root, "[data-n]").len(), 1800);

    // Repeat-query timing on one host (cache hits after the first
    // call); first-call timing on a fresh host per run (no cache).
    let time_repeat = |f: &dyn Fn(&TestHost) -> usize| -> f64 {
        let mut times = Vec::new();
        for _ in 0..5 {
            let start = std::time::Instant::now();
            let n = f(&host);
            assert!(n > 0);
            times.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        times.sort_by(|a, b| a.partial_cmp(b).unwrap());
        times[2]
    };
    let time_first = |sel: &str| -> f64 {
        let mut times = Vec::new();
        for _ in 0..5 {
            let h = TestHost::from_html(&html);
            let r = h.dom.root().unwrap();
            let start = std::time::Instant::now();
            let n = h.query_selector_all(r, sel).len();
            assert!(n > 0);
            times.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        times.sort_by(|a, b| a.partial_cmp(b).unwrap());
        times[2]
    };
    // Cold: a fresh host per call (no cache, seeding only).
    let cold_by_id = {
        let mut times = Vec::new();
        for _ in 0..5 {
            let h = TestHost::from_html(&html);
            let start = std::time::Instant::now();
            let n = h.get_element_by_id("sec-1990").is_some() as usize;
            assert_eq!(n, 1);
            times.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        times.sort_by(|a, b| a.partial_cmp(b).unwrap());
        times[2]
    };
    let first_class = time_first(".card");
    let first_broad = time_first(".item");
    let repeat_broad = time_repeat(&|h| h.query_selector_all(root, ".item").len());
    let repeat_id = time_repeat(&|h| h.query_selector(root, "#sec-1500").is_some() as usize);
    let first_descendant = time_first("main .body");
    // Before-numbers, same binary: the old algorithms — a
    // full-tree DFS for getElementById, and the pre-Round-2
    // querySelectorAll (parse + full walk + full match, seeding
    // forced off) for '.card' — timed on the same document.
    let old_by_id = {
        let mut times = Vec::new();
        for _ in 0..5 {
            let start = std::time::Instant::now();
            let r = host.dom.root().unwrap();
            let mut stack = vec![r];
            let mut found = false;
            while let Some(node) = stack.pop() {
                if host.dom.attr(node, "id") == Some("sec-1990") {
                    found = true;
                    break;
                }
                stack.extend(host.dom.children(node).iter().rev());
            }
            assert!(found);
            times.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        times.sort_by(|a, b| a.partial_cmp(b).unwrap());
        times[2]
    };
    let old_walk_card = {
        let mut times = Vec::new();
        for _ in 0..5 {
            let host = TestHost::from_html(&html);
            let r = host.dom.root().unwrap();
            let start = std::time::Instant::now();
            let n = host.query_selector_all_unseeded(r, ".card").len();
            assert_eq!(n, 200);
            times.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        times.sort_by(|a, b| a.partial_cmp(b).unwrap());
        times[2]
    };
    eprintln!(
        "[pluto round2 lookup-bench] getElementById old-walk {old_by_id:.3}ms vs index cold {cold_by_id:.3}ms; \
         querySelectorAll('.card') old-walk {old_walk_card:.3}ms vs seeded first {first_class:.3}ms; '.item' first {first_broad:.3}ms \
         repeat {repeat_broad:.3}ms; querySelector('#sec-1500') repeat {repeat_id:.3}ms; \
         'main .body' first {first_descendant:.3}ms"
    );
}

#[test]
fn create_element_and_append() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const div = document.createElement('div'); \
         div.id = 'new'; div.className = 'fresh'; \
         div.textContent = 'made'; \
         document.getElementById('app').appendChild(div); \
         globalThis.__r = document.getElementById('new').textContent;",
    );
    assert_eq!(read_str(&mut tab, "__r"), "made");
    assert_eq!(
        read_num(&mut tab, "document.getElementById('app').childNodes.length"),
        3.0
    );
}

#[test]
fn create_element_ns_carries_namespace_and_create_element_does_not() {
    // Stage 15 (M7 Phase 1, Rec 1): createElementNS creates the
    // element in the given namespace; plain createElement always
    // creates an HTML-namespace element. namespaceURI reports the
    // HTML namespace URI for HTML elements, per DOM.
    let mut tab = test_tab();
    run(
        &mut tab,
        "const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg'); \
         const path = document.createElementNS('http://www.w3.org/2000/svg', 'path'); \
         const fo = document.createElementNS('http://www.w3.org/2000/svg', 'foreignObject'); \
         const div = document.createElement('div'); \
         const nul = document.createElementNS(null, 'span'); \
         globalThis.__r = [svg.namespaceURI, path.namespaceURI, fo.namespaceURI, fo.nodeName, fo.tagName, div.namespaceURI, nul.namespaceURI].join('|');",
    );
    assert_eq!(
        read_str(&mut tab, "__r"),
        "http://www.w3.org/2000/svg|http://www.w3.org/2000/svg|http://www.w3.org/2000/svg|foreignObject|foreignObject|http://www.w3.org/1999/xhtml|http://www.w3.org/1999/xhtml"
    );
}

#[test]
fn clone_node_preserves_namespace() {
    // Stage 15 (M7 Phase 1, Rec 1): cloneNode keeps the namespace
    // — a cloned <svg> stays SVG.
    let mut tab = test_tab();
    run(
        &mut tab,
        "const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg'); \
         const c = svg.cloneNode(false); \
         globalThis.__r = c.namespaceURI;",
    );
    assert_eq!(read_str(&mut tab, "__r"), "http://www.w3.org/2000/svg");
}

#[test]
fn create_text_node_and_parent_links() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const p = document.getElementById('para'); \
         const t = document.createTextNode('!'); \
         p.appendChild(t); \
         globalThis.__r = [p.textContent, t.parentNode === p, t.nodeType, t.nodeName].join('|');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "Hello!|true|3|#text");
}

#[test]
fn tree_surgery_insert_remove_replace() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const list = document.getElementById('list'); \
         const items = list.querySelectorAll('li'); \
         const extra = document.createElement('li'); extra.textContent = 'zero'; \
         list.insertBefore(extra, items[0]); \
         list.removeChild(items[1]); \
         const last = document.createElement('li'); last.textContent = 'LAST'; \
         list.replaceChild(last, items[2]); \
         globalThis.__r = [...list.childNodes].map(n => n.textContent).join(',');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "zero,one,LAST");
}

#[test]
fn tree_surgery_errors_have_dom_names() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const app = document.getElementById('app'); \
         const p = document.getElementById('para'); \
         const names = []; \
         try { app.appendChild(app); } catch (e) { names.push(e.name); } \
         try { app.removeChild(document.getElementById('list')); } catch (e) { names.push(e.name); } \
         try { app.appendChild(42); } catch (e) { names.push(e.name); } \
         try { app.insertBefore(p, document.createElement('span')); } catch (e) { names.push(e.name); } \
         globalThis.__r = names.join(',');",
    );
    assert_eq!(
        read_str(&mut tab, "__r"),
        "HierarchyRequestError,NotFoundError,TypeError,NotFoundError"
    );
}

#[test]
fn wrong_this_throws_type_error() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const el = document.createElement('div'); \
         const proto = Object.getPrototypeOf(el); \
         let name = 'none'; \
         try { proto.appendChild.call({}, el); } catch (e) { name = e.name; } \
         globalThis.__r = name;",
    );
    assert_eq!(read_str(&mut tab, "__r"), "TypeError");
}

// ---------------------------------------------------------------- Element

#[test]
fn attributes_are_live() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const p = document.getElementById('para'); \
         p.setAttribute('data-x', '1'); \
         const a = p.getAttribute('data-x'); \
         p.id = 'renamed'; \
         const b = document.getElementById('para'); \
         const c = document.getElementById('renamed') === p; \
         p.removeAttribute('data-x'); \
         globalThis.__r = [a, b, c, p.hasAttribute('data-x'), p.getAttribute('data-x')].join('|');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "1||true|false|");
}

#[test]
fn class_list() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const p = document.getElementById('para'); \
         const cl = p.classList; \
         const same = p.classList === cl; \
         cl.add('a', 'b'); cl.remove('a'); \
         const t1 = cl.toggle('b'); const t2 = cl.toggle('b'); \
         const forced = cl.toggle('c', true); \
         globalThis.__r = [same, cl.contains('b'), t1, t2, forced, cl.value, p.className].join('|');",
    );
    assert_eq!(
        read_str(&mut tab, "__r"),
        "true|true|false|true|true|b c|b c"
    );
}

#[test]
fn class_list_rejects_bad_tokens() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const cl = document.getElementById('para').classList; \
         const names = []; \
         try { cl.add(''); } catch (e) { names.push(e.name); } \
         try { cl.add('a b'); } catch (e) { names.push(e.name); } \
         globalThis.__r = names.join(',');",
    );
    assert_eq!(
        read_str(&mut tab, "__r"),
        "SyntaxError,InvalidCharacterError"
    );
}

#[test]
fn style_css_text_and_properties() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const p = document.getElementById('para'); \
         p.style.cssText = 'color: red; margin: 0;'; \
         p.style.setProperty('background-color', 'blue'); \
         const got = p.style.getPropertyValue('color'); \
         const removed = p.style.removeProperty('margin'); \
         globalThis.__r = [got, removed, p.style.cssText, p.getAttribute('style')].join('|');",
    );
    assert_eq!(
        read_str(&mut tab, "__r"),
        "red|0|color: red; background-color: blue;|color: red; background-color: blue;"
    );
}

#[test]
fn record129_style_idl_attributes() {
    // Record 129: `CSSStyleDeclaration` IDL attributes — the
    // WPT parsing/computed/inheritance helpers set and read
    // styles through `style.camelCase` / `style['kebab-case']`,
    // which used to set unread expandos (the host style never
    // changed) instead of routing through `setProperty` /
    // `getPropertyValue`.
    let mut tab = test_tab();
    run(
        &mut tab,
        "const p = document.getElementById('para'); \
         p.style.color = 'red'; \
         p.style.backgroundColor = 'blue'; \
         p.style['margin-top'] = '3px'; \
         p.style.float = 'left'; \
         globalThis.__r = [p.style.color, p.style.backgroundColor, p.style.getPropertyValue('background-color'), p.style.getPropertyValue('margin-top'), p.style.cssFloat, p.getAttribute('style')].join('|');",
    );
    assert_eq!(
        read_str(&mut tab, "__r"),
        "red|blue|blue|3px|left|color: red; background-color: blue; margin-top: 3px; float: left;"
    );
}

#[test]
fn record129_style_invalid_values_rejected() {
    // Record 129: setting an IDL attribute to a value outside
    // the property's grammar is silently ignored (CSSOM) — the
    // WPT `test_invalid_value` helper relies on it, and the
    // invalid files pass only when the bad value never lands.
    let mut tab = test_tab();
    run(
        &mut tab,
        "const p = document.getElementById('para'); \
         p.style.isolation = 'none'; \
         p.style.mixBlendMode = 'auto'; \
         p.style.backgroundBlendMode = 'normal luminosity'; \
         p.style.isolation = 'isolate'; \
         globalThis.__r = [p.style.getPropertyValue('isolation'), p.style.getPropertyValue('mix-blend-mode'), p.style.getPropertyValue('background-blend-mode'), p.style.isolation].join('|');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "isolate|||isolate");
}

#[test]
fn record129_event_subclass_constructors() {
    // Record 129: the WPT `Event-subclasses-constructors` file
    // (0/49 before): UIEvent / FocusEvent / MouseEvent /
    // WheelEvent / KeyboardEvent / CompositionEvent / TouchEvent /
    // GamepadEvent with exact prototype chains, exact dict
    // values, `isTrusted === false`, and the UIEvent view
    // TypeError.
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__r = (() => { const out = []; \
         out.push(new Event('x').isTrusted === false); \
         out.push(Event.NONE === 0 && Event.CAPTURING_PHASE === 1 && Event.AT_TARGET === 2 && Event.BUBBLING_PHASE === 3); \
         out.push(new FocusEvent('focus', {relatedTarget: document}) instanceof UIEvent); \
         out.push(new FocusEvent('focus') instanceof Event); \
         out.push(new MouseEvent('click') instanceof UIEvent); \
         out.push(new WheelEvent('wheel') instanceof MouseEvent); \
         out.push(new KeyboardEvent('keydown') instanceof UIEvent); \
         out.push(new CompositionEvent('compositionstart') instanceof UIEvent); \
         out.push(new TouchEvent('touchstart') instanceof UIEvent); \
         let gamepadThrew = false; try { new GamepadEvent('gamepadconnected'); } catch (e) { gamepadThrew = e instanceof TypeError; } \
         out.push(gamepadThrew); \
         const m = new MouseEvent('click', {ctrlKey: true, shiftKey: true, altKey: true, metaKey: true, screenX: 40, screenY: 40, clientX: 40, clientY: 40, button: 40, buttons: 40, relatedTarget: document, view: window, detail: 7}); \
         out.push(m.ctrlKey && m.shiftKey && m.altKey && m.metaKey && m.screenX === 40 && m.clientX === 40 && m.button === 40 && m.buttons === 40 && m.relatedTarget === document && m.view === window && m.detail === 7); \
         out.push(m.getModifierState('Control') && m.getModifierState('Shift') && !m.getModifierState('AltGraph')); \
         const k = new KeyboardEvent('keydown', {key: 'string', code: 'string', location: 7, repeat: true, isComposing: true, charCode: 7, keyCode: 7, which: 7, ctrlKey: true}); \
         out.push(k.key === 'string' && k.code === 'string' && k.location === 7 && k.repeat && k.isComposing && k.charCode === 7 && k.keyCode === 7 && k.which === 7 && k.ctrlKey); \
         const w = new WheelEvent('wheel', {deltaX: 3.1, deltaY: 3.1, deltaZ: 3.1, deltaMode: 40}); \
         out.push(w.deltaX === 3.1 && w.deltaY === 3.1 && w.deltaZ === 3.1 && w.deltaMode === 40); \
         out.push(new CompositionEvent('compositionstart', {data: 'foo'}).data === 'foo'); \
         out.push(new TouchEvent('touchstart').touches instanceof TouchList); \
         out.push(new TouchEvent('touchstart').touches.length === 0); \
         let threw = false; try { new UIEvent('x', {view: 7}); } catch (e) { threw = e instanceof TypeError; } \
         out.push(threw); \
         class Sub extends Event {}; out.push(new Sub('x') instanceof Event); \
         return out.every(Boolean); })();",
    );
    assert!(read_bool(&mut tab, "__r"));
}

#[test]
fn record129_event_listener_options_capture_coercion() {
    // Record 129: the WPT `EventListenerOptions-capture` file
    // (0/4 before): options are parsed BEFORE the null-listener
    // early return (the `capture` getter must run), and boolean
    // options coerce with real ToBoolean (2.3 / "AAAA" truthy,
    // 0 / "" / NaN falsy).
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__r = (() => { const out = []; \
         let saw = false; const opts = {}; Object.defineProperty(opts, 'capture', { get() { saw = true; return true; } }); \
         document.body.addEventListener('x', null, opts); out.push(saw); \
         const el = document.getElementById('btn'); \
         let n = 0; el.addEventListener('y', () => n++, {capture: 2}); el.dispatchEvent(new Event('y')); out.push(n === 1); \
         let m = 0; el.addEventListener('z', () => m++, {capture: 'AAAA'}); el.dispatchEvent(new Event('z')); out.push(m === 1); \
         out.push(Event.CAPTURING_PHASE === 1 && Event.BUBBLING_PHASE === 3); \
         return out.every(Boolean); })();",
    );
    assert!(read_bool(&mut tab, "__r"));
}

#[test]
fn record129_passive_by_default() {
    // Record 129: the WPT `passive-by-default` file (57
    // subtests): `wheel` is passive by default on the window
    // (preventDefault is a no-op, dispatch returns true) but
    // NOT on a div; an explicit `{passive: false}` overrides
    // the default, and `{passive: undefined}` does not.
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__r = (() => { const out = []; \
         const div = document.getElementById('app'); \
         let winPrevented = false; \
         window.addEventListener('wheel', (e) => { e.preventDefault(); winPrevented = e.defaultPrevented; }); \
         out.push(window.dispatchEvent(new WheelEvent('wheel', {cancelable: true})) === true); \
         out.push(winPrevented === false); \
         let divPrevented = false; \
         div.addEventListener('wheel', (e) => { e.preventDefault(); divPrevented = e.defaultPrevented; }); \
         out.push(div.dispatchEvent(new WheelEvent('wheel', {cancelable: true})) === false); \
         out.push(divPrevented === true); \
         let win2 = false; \
         window.addEventListener('touchmove', (e) => { e.preventDefault(); }, {passive: false}); \
         out.push(window.dispatchEvent(new TouchEvent('touchmove', {cancelable: true})) === false); \
         let _ = win2; \
         return out.every(Boolean); })();",
    );
    assert!(read_bool(&mut tab, "__r"));
}

#[test]
fn record129_object_listeners_this_and_handle_event() {
    // Record 129: the WPT `EventTarget-this-of-listener` file
    // (0/6 before): function listeners run with `this` = the
    // target; object listeners run their CURRENT `handleEvent`
    // with `this` = the object; a function that merely HAS a
    // `handleEvent` property still runs as a function.
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__r = (() => { const out = []; \
         const el = document.getElementById('btn'); \
         let fnThis = null; el.addEventListener('a', function () { fnThis = this; }); \
         el.dispatchEvent(new Event('a')); out.push(fnThis === el); \
         const obj = {}; let objThis = null, objEvent = null; \
         el.addEventListener('b', obj); \
         obj.handleEvent = function (e) { objThis = this; objEvent = e; }; \
         el.dispatchEvent(new Event('b')); out.push(objThis === obj && objEvent.type === 'b'); \
         let calledFn = false; const fnWithHandle = function () { calledFn = true; }; \
         fnWithHandle.handleEvent = function () { calledFn = 'wrong'; }; \
         el.addEventListener('c', fnWithHandle); el.dispatchEvent(new Event('c')); \
         out.push(calledFn === true); \
         const noHandle = {}; el.addEventListener('d', noHandle); \
         el.dispatchEvent(new Event('d')); out.push(true); \
         return out.every(Boolean); })();",
    );
    assert!(read_bool(&mut tab, "__r"));
}

#[test]
fn record129_window_event_and_src_element() {
    // Record 129: the WPT `event-global` file (0/8 before):
    // `window.event` exists (initially `undefined`), is the
    // event during dispatch, restores the OUTER event through
    // nested dispatch, and is `undefined` again afterwards;
    // `srcElement` mirrors `target`.
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__r = (() => { const out = []; \
         out.push('event' in window && window.event === undefined); \
         const el = document.getElementById('btn'); \
         let during = null, src = null, nestedDuring = null, afterNested = null; \
         el.addEventListener('outer', (e) => { \
           during = window.event; src = e.srcElement; \
           el.dispatchEvent(new Event('inner')); \
           afterNested = window.event; \
         }); \
         el.addEventListener('inner', () => { nestedDuring = window.event; }); \
         el.dispatchEvent(new Event('outer')); \
         out.push(during !== null && during.type === 'outer'); \
         out.push(src === el); \
         out.push(nestedDuring !== null && nestedDuring.type === 'inner'); \
         out.push(afterNested !== null && afterNested.type === 'outer'); \
         out.push(window.event === undefined); \
         return out.every(Boolean); })();",
    );
    assert!(read_bool(&mut tab, "__r"));
}

#[test]
fn record129_create_processing_instruction_and_attribute() {
    // Record 129: the WPT `EventTarget-this-of-listener` file
    // needs `createProcessingInstruction`, and
    // `attributes-are-nodes` (0/4 before) needs
    // `createAttribute` + `Attr` with a `Node` prototype and
    // `HierarchyRequestError` from tree surgery.
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__r = (() => { const out = []; \
         const pi = document.createProcessingInstruction('target', 'data'); \
         out.push(pi.nodeType === 7 && pi.nodeName === 'target'); \
         const attr = document.createAttribute('foo'); \
         out.push(attr instanceof Node && attr.name === 'foo' && attr.value === '' && attr.ownerElement === null); \
         out.push(Attr.prototype instanceof Node); \
         let errName = ''; try { document.body.appendChild(attr); } catch (e) { errName = e.name; } \
         out.push(errName === 'HierarchyRequestError'); \
         let errName2 = ''; try { document.body.insertBefore(attr, null); } catch (e) { errName2 = e.name; } \
         out.push(errName2 === 'HierarchyRequestError'); \
         let bad = ''; try { document.createProcessingInstruction('xml', 'data'); } catch (e) { bad = e.name; } \
         out.push(bad === 'InvalidCharacterError'); \
         return out.every(Boolean); })();",
    );
    assert!(read_bool(&mut tab, "__r"));
}

#[test]
fn record129_input_type_setter_and_click_activation() {
    // Record 129: the WPT
    // `Event-dispatch-detached-input-and-change` file (4/12
    // before): `input.type = 'checkbox'` must actually set the
    // type (it was getter-only, so the setter silently did
    // nothing), and a click on a checkbox toggles it and fires
    // `input` then `change` — including a DETACHED control
    // (WPT `Event-dispatch-click`: "disconnected checkbox should
    // be checked"). The toggle is pre-click: handlers already
    // see the new state.
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__r = (() => { const out = []; \
         const cb = document.createElement('input'); cb.type = 'checkbox'; \
         out.push(cb.type === 'checkbox'); \
         document.body.appendChild(cb); \
         const seen = []; cb.addEventListener('input', () => seen.push('input')); \
         cb.addEventListener('change', () => seen.push('change')); \
         let checkedInHandler = null; \
         cb.addEventListener('click', () => { checkedInHandler = cb.checked; }); \
         cb.dispatchEvent(new MouseEvent('click', {bubbles: true, cancelable: true})); \
         out.push(cb.checked === true && checkedInHandler === true && seen.join(',') === 'input,change'); \
         const detached = document.createElement('input'); detached.type = 'checkbox'; \
         const seen2 = []; detached.addEventListener('input', () => seen2.push('input')); \
         detached.dispatchEvent(new MouseEvent('click', {bubbles: true, cancelable: true})); \
         out.push(detached.checked === true && seen2.join(',') === 'input'); \
         const plain = document.createElement('input'); plain.type = 'checkbox'; \
         document.body.appendChild(plain); \
         plain.dispatchEvent(new Event('click', {bubbles: true, cancelable: true})); \
         out.push(plain.checked === false); \
         return out.every(Boolean); })();",
    );
    assert!(read_bool(&mut tab, "__r"));
}

#[test]
fn record129_event_target_constructor_and_performance() {
    // Record 129: the WPT `event-global-event-targets` /
    // `passive-by-default-non-node` / `generic-events-stay-cancelable`
    // files (0/5, 0/2, 0/1 before): `new EventTarget()` with
    // working listeners, `EventTarget` without `new` throws,
    // and `performance` is an `EventTarget`.
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__r = (() => { const out = []; \
         const et = new EventTarget(); let ran = 0; \
         et.addEventListener('x', () => ran++); \
         out.push(et.dispatchEvent(new Event('x')) === true && ran === 1); \
         let threw = false; try { EventTarget(); } catch (e) { threw = e instanceof TypeError; } \
         out.push(threw); \
         let perfCount = 0; \
         performance.addEventListener('y', () => perfCount++); \
         out.push(performance.dispatchEvent(new Event('y')) === true && perfCount === 1); \
         const et2 = new EventTarget(); \
         et2.addEventListener('z', (e) => e.preventDefault(), {passive: true}); \
         out.push(et2.dispatchEvent(new Event('z', {cancelable: true})) === true); \
         return out.every(Boolean); })();",
    );
    assert!(read_bool(&mut tab, "__r"));
}

#[test]
fn record177_performance_timeline_mark_measure_observer() {
    // Record 177: Performance Timeline — bing.com threw
    // "PerformanceObserver is not defined" and github.com
    // modules died on `performance.mark(...)` at line 1.
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__seen = [];          const po = new PerformanceObserver((list) => {            for (const e of list.getEntries()) __seen.push(e.entryType + ':' + e.name);          });          po.observe({ entryTypes: ['mark', 'measure'] });          performance.mark('start');          performance.mark('mid', { detail: 7 });          performance.measure('span', 'start', 'mid');          performance.measure('dur', { start: 'start', duration: 5 });",
    );
    assert_eq!(
        read_str(&mut tab, "__seen.join(',')"),
        "mark:start,mark:mid,measure:span,measure:dur"
    );
    assert_eq!(
        read_str(
            &mut tab,
            "[performance.getEntriesByType('mark').length, performance.getEntriesByName('mid')[0].detail, performance.getEntriesByName('span')[0] instanceof PerformanceMeasure, performance.getEntriesByName('dur')[0].duration, typeof performance.timeOrigin, performance.timeOrigin > 0].join(',')"
        ),
        "2,7,true,5,number,true"
    );
    // Buffered observer sees past entries; takeRecords drains.
    run(
        &mut tab,
        "globalThis.__buffered = [];          const po2 = new PerformanceObserver((list) => {            for (const e of list.getEntries()) __buffered.push(e.name);          });          po2.observe({ type: 'mark', buffered: true });          globalThis.__taken = po2.takeRecords().length;",
    );
    // takeRecords drained the buffered queue synchronously,
    // so the callback does not also fire for those records.
    assert_eq!(read_num(&mut tab, "__taken"), 2.0);
    assert_eq!(read_str(&mut tab, "__buffered.join(',')"), "");
    run(&mut tab, "performance.mark('late');");
    assert_eq!(read_str(&mut tab, "__buffered.join(',')"), "late");
    assert!(read_bool(
        &mut tab,
        "PerformanceObserver.supportedEntryTypes.includes('resource') &&          PerformanceObserver.supportedEntryTypes.includes('navigation') &&          !PerformanceObserver.supportedEntryTypes.includes('paint')"
    ));
    // Unknown mark in measure throws SyntaxError; clearMarks works.
    assert!(read_bool(
        &mut tab,
        "(() => { try { performance.measure('x', 'nope'); return false; }            catch (e) { return e.name === 'SyntaxError'; } })()"
    ));
    run(&mut tab, "performance.clearMarks('start');");
    assert_eq!(
        read_num(&mut tab, "performance.getEntriesByType('mark').length"),
        2.0
    );
    // Resource entry hook (fetch/XHR completions report here)
    // and the navigation entry exist with real shapes.
    run(
        &mut tab,
        "performance.__plutoAddResourceEntry('https://example.com/a.js', 'fetch', 1, 2, 100, 200);",
    );
    assert!(read_bool(
        &mut tab,
        "(() => { const r = performance.getEntriesByType('resource')[0];            return r instanceof PerformanceResourceTiming && r.initiatorType === 'fetch'              && r.responseStatus === 200 && r.duration === 2; })()"
    ));
    assert!(read_bool(
        &mut tab,
        "performance.getEntriesByType('navigation').length === 1"
    ));
    assert!(read_bool(&mut tab, "typeof reportError === 'function'"));
    // currentScript is null outside classic-script execution.
    assert!(read_bool(&mut tab, "document.currentScript === null"));
    // Per-tag element interfaces (github: HTMLButtonElement).
    assert!(read_bool(
        &mut tab,
        "document.createElement('button') instanceof HTMLButtonElement &&          !(document.createElement('div') instanceof HTMLButtonElement) &&          document.createElement('div') instanceof HTMLDivElement &&          document.createElement('a') instanceof HTMLAnchorElement &&          document.createElement('input') instanceof HTMLInputElement &&          document.createElement('h2') instanceof HTMLHeadingElement &&          document.createElement('button') instanceof HTMLElement &&          document.createElement('button') instanceof Element"
    ));
}

#[test]
fn record129_init_keyboard_event_dispatch_guard() {
    // Record 129: the WPT `Event-init-while-dispatching` file
    // (0/5 before): `initKeyboardEvent` works outside a
    // dispatch, and every `init*` is a no-op while the event
    // is dispatching.
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__r = (() => { const out = []; \
         const k = new KeyboardEvent('keydown', {key: 'A'}); \
         k.initKeyboardEvent('keydown', true, true, window, 'b', 2, 'Control Shift', true, ''); \
         out.push(k.key === 'b' && k.location === 2 && k.ctrlKey && k.shiftKey && k.repeat); \
         const el = document.getElementById('btn'); \
         const e2 = new KeyboardEvent('keydown', {key: 'A'}); \
         el.addEventListener('keydown', (e) => { \
           e.initKeyboardEvent('keydown', true, true, window, 'z', 9, '', true, ''); \
           e.initMouseEvent('click', true, true, window, 0, 0, 0, 0, 0, false, false, false, false, 0, null); \
         }); \
         el.dispatchEvent(e2); \
         out.push(e2.key === 'A' && e2.location === 0 && e2.repeat === false); \
         return out.every(Boolean); })();",
    );
    assert!(read_bool(&mut tab, "__r"));
}

#[test]
fn record129_timestamp_quantized_to_5_microseconds() {
    // Record 129: the WPT `Event-timestamp-safe-resolution`
    // file (0/1 before): `performance.now()` (and event
    // `timeStamp`, which shares the clock) is quantized to
    // 5-microsecond steps.
    let mut tab = test_tab();
    run(
        &mut tab,
        "const n = performance.now(); const q = n / 0.005; \
         globalThis.__r = Math.abs(q - Math.round(q)) < 0.0001; \
         globalThis.__r2 = (() => { const t = new Event('x').timeStamp; const q2 = t / 0.005; return Math.abs(q2 - Math.round(q2)) < 0.0001; })();",
    );
    assert!(read_bool(&mut tab, "__r"));
    assert!(read_bool(&mut tab, "__r2"));
}

#[test]
fn record129_element_from_point_validation() {
    // Record 129: `document.elementFromPoint` /
    // `elementsFromPoint` — non-finite coordinates and points
    // outside the viewport return null / [] (the TestHost has
    // no layout tree, so in-viewport points also return null
    // here; the real hit-test path is covered by the layout
    // `hit_test_all` test and the WPT re-run).
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__r = document.elementFromPoint(NaN, 0) === null && document.elementFromPoint(0, Infinity) === null && document.elementFromPoint(-1, 10) === null && document.elementFromPoint(100, 100) === null; \
         globalThis.__r2 = Array.isArray(document.elementsFromPoint(NaN, 0)) && document.elementsFromPoint(NaN, 0).length === 0 && document.elementsFromPoint(100, 100).length === 0;",
    );
    assert!(read_bool(&mut tab, "__r"));
    assert!(read_bool(&mut tab, "__r2"));
}

#[test]
fn record129_html_collection_proxy() {
    // Record 129: the WPT `HTMLCollection-*` files (0/2, 0/4,
    // 0/5, 0/7, 3/6, 0/2, 0/8, 0/7, 0/6 before): `children`
    // and `getElementsBy*` return a live `HTMLCollection`
    // Proxy — indexed access, `length`, `item` / `namedItem`,
    // iteration, named properties, own-property descriptors,
    // and the set/delete/defineProperty rules.
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__r = (() => { const out = []; \
         const list = document.getElementById('list'); \
         const c = list.children; \
         out.push(c.length === 3 && c[0].textContent === 'one' && c[2].textContent === 'three'); \
         out.push(c.item(0).textContent === 'one' && c.item(3) === null && c.item(4294967296).textContent === 'one' && c.item(-2) === null); \
         out.push(c['2147483645'] === undefined); \
         out.push([...c].map(e => e.textContent).join(',') === 'one,two,three'); \
         out.push('length' in c && Symbol.iterator in c && !('values' in c) && !('entries' in c) && !('forEach' in c)); \
         const names = Object.getOwnPropertyNames(c); \
         out.push(names[0] === '0' && names[1] === '1' && names[2] === '2'); \
         const d0 = Object.getOwnPropertyDescriptor(c, '0'); \
         out.push(d0.value === c[0] && d0.writable === false && d0.enumerable === true && d0.configurable === true); \
         const li = document.createElement('li'); li.id = 'fourth'; li.textContent = 'four'; \
         list.appendChild(li); \
         out.push(c.length === 4 && c[3].textContent === 'four'); \
         out.push(c.fourth === li && c.namedItem('fourth') === li); \
         out.push(c[''] === undefined && c.namedItem('') === null && !('' in c)); \
         out.push(Object.getOwnPropertyNames(c).includes('fourth')); \
         const dn = Object.getOwnPropertyDescriptor(c, 'fourth'); \
         out.push(dn.value === li && dn.enumerable === false && dn.configurable === true); \
         let threwStrict = false; try { 'use strict'; c[0] = 5; } catch (e) { threwStrict = e instanceof TypeError; } \
         out.push(c[0].textContent === 'one'); \
         c.customName = 'hello'; out.push(c.customName === 'hello'); \
         delete c.customName; out.push(c.customName === undefined); \
         out.push(c.namedItem('fourth') === li); \
         const proto = Object.create(c); \
         let threwLen = false; try { proto.length; } catch (e) { threwLen = e instanceof TypeError; } \
         out.push(threwLen); \
         out.push(proto.fourth === li); \
         proto.fourth = 'foo'; out.push(proto.fourth === 'foo' && c.fourth === li); \
         return out.every(Boolean); })();",
    );
    assert!(read_bool(&mut tab, "__r"));
}

#[test]
fn record129_html_collection_tag_ns_and_live_removal() {
    // Record 129: `getElementsByTagNameNS` (document +
    // element) and live removal — the collection reflects a
    // removed element immediately, and the `*` / namespace
    // forms work.
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__r = (() => { const out = []; \
         const all = document.getElementsByTagNameNS('http://www.w3.org/1999/xhtml', '*'); \
         out.push(all.length > 0); \
         const lis = document.getElementsByTagNameNS('http://www.w3.org/1999/xhtml', 'li'); \
         out.push(lis.length === 3); \
         const list = document.getElementById('list'); \
         const scoped = list.getElementsByTagNameNS('http://www.w3.org/1999/xhtml', 'li'); \
         out.push(scoped.length === 3); \
         const first = list.children[0]; list.removeChild(first); \
         out.push(list.children.length === 2 && lis.length === 2); \
         out.push(document.getElementsByTagName('li').length === 2); \
         return out.every(Boolean); })();",
    );
    assert!(read_bool(&mut tab, "__r"));
}

#[test]
fn inner_html_round_trips_and_scripts_are_inert() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const app = document.getElementById('app'); \
         globalThis.__before = app.innerHTML; \
         app.innerHTML = '<span id=\"in\">inner</span><script>globalThis.__inert = 1;</script>'; \
         globalThis.__after = document.getElementById('in').textContent;",
    );
    assert!(read_str(&mut tab, "__before").contains("para"));
    assert_eq!(read_str(&mut tab, "__after"), "inner");
    assert_eq!(read_str(&mut tab, "typeof __inert"), "undefined");
}

/// Site-compat round (example.com's s.js): `insertAdjacentHTML`
/// inserts the parsed fragment at all four positions, in order.
#[test]
fn insert_adjacent_html_all_four_positions() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const app = document.getElementById('app'); \
         const para = document.getElementById('para'); \
         para.insertAdjacentHTML('beforebegin', '<span id=\"bb\">bb</span>'); \
         para.insertAdjacentHTML('afterend', '<span id=\"ae\">ae</span>'); \
         app.insertAdjacentHTML('afterbegin', '<span id=\"ab\">ab</span>'); \
         app.insertAdjacentHTML('beforeend', '<span id=\"be\">be</span>'); \
         globalThis.__r = [...app.children].map(c => c.id).join(',');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "ab,bb,para,ae,btn,be");
}

/// A fragment script stays inert through `insertAdjacentHTML`,
/// like `innerHTML`.
#[test]
fn insert_adjacent_html_scripts_are_inert() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const para = document.getElementById('para'); \
         para.insertAdjacentHTML('beforeend', '<script>globalThis.__inert = 1;</script><em id=\"em\">em</em>'); \
         globalThis.__r = document.getElementById('em') !== null;",
    );
    assert!(read_bool(&mut tab, "__r"));
    assert_eq!(read_str(&mut tab, "typeof __inert"), "undefined");
}

/// An invalid `insertAdjacentHTML` position is a SyntaxError.
#[test]
fn insert_adjacent_html_invalid_position_throws() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const para = document.getElementById('para'); \
         try { para.insertAdjacentHTML('middle', '<p>x</p>'); globalThis.__r = 'no-throw'; } \
         catch (e) { globalThis.__r = e.name; }",
    );
    assert_eq!(read_str(&mut tab, "__r"), "SyntaxError");
}

/// Site-compat round (example.com's s.js): `prepend` moves an
/// existing node (never duplicates it) and keeps argument order;
/// a string argument becomes a text node.
#[test]
fn prepend_moves_existing_node_and_keeps_order() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const list = document.getElementById('list'); \
         const items = list.querySelectorAll('li'); \
         list.prepend(items[2]); \
         globalThis.__r1 = [...list.children].map(c => c.textContent).join(','); \
         const a = document.createElement('li'); a.textContent = 'zero'; \
         list.prepend('!', a); \
         globalThis.__r2 = [...list.childNodes].map(c => c.textContent).join(',');",
    );
    assert_eq!(read_str(&mut tab, "__r1"), "three,one,two");
    assert_eq!(read_str(&mut tab, "__r2"), "!,zero,three,one,two");
}

/// `children` is the element children only; `lang` reflects the
/// `lang` content attribute ("" when absent).
#[test]
fn children_returns_elements_only_and_lang_reflects() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const app = document.getElementById('app'); \
         const para = document.getElementById('para'); \
         globalThis.__kids = app.children.length; \
         globalThis.__lang0 = para.lang; \
         para.lang = 'ar'; \
         globalThis.__lang1 = para.lang; \
         globalThis.__attr = para.getAttribute('lang');",
    );
    assert_eq!(read_num(&mut tab, "__kids"), 2.0);
    assert_eq!(read_str(&mut tab, "__lang0"), "");
    assert_eq!(read_str(&mut tab, "__lang1"), "ar");
    assert_eq!(read_str(&mut tab, "__attr"), "ar");
}

/// Site-compat round (example.com's s.js): `navigator.languages`
/// defaults to the en-US locale until Pluto has locale plumbing.
#[test]
fn navigator_languages_defaults() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__r = navigator.languages.join(',') + '|' + navigator.language; \
         globalThis.__arr = Array.isArray(navigator.languages);",
    );
    assert_eq!(read_str(&mut tab, "__r"), "en-US,en|en-US");
    assert!(read_bool(&mut tab, "__arr"));
}

/// Compat round 1 (Apple): `navigator.userAgent` / `vendor` /
/// `platform` — Apple's UA-sniffing library builds its detection
/// object from `window.navigator.userAgent` and every `test(e)`
/// threw "cannot read property 'indexOf' of undefined" because
/// the property did not exist at all. `userAgent` is the wire
/// UA (`Pluto/<version>`), `vendor` is empty, `platform` is the
/// build platform.
#[test]
fn navigator_user_agent_vendor_platform() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__ua = navigator.userAgent; \
         globalThis.__vendor = navigator.vendor; \
         globalThis.__platform = navigator.platform;",
    );
    assert_eq!(
        read_str(&mut tab, "__ua"),
        format!("Pluto/{}", env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(read_str(&mut tab, "__vendor"), "");
    assert_eq!(read_str(&mut tab, "__platform"), "Linux x86_64");
    // Apple's detection shape: the object it builds must have
    // string `ua` / `vendor` / `platform` so `e.ua.indexOf(…)`
    // never throws on an undefined operand.
    run(
        &mut tab,
        "const d = {ua: navigator.userAgent, platform: navigator.platform, vendor: navigator.vendor}; \
         globalThis.__det = d.ua.indexOf('Pluto') + ':' + d.platform.indexOf('Linux') + ':' + d.vendor.indexOf('Apple');",
    );
    assert_eq!(read_str(&mut tab, "__det"), "0:0:-1");
}

/// Compat round 1 (Apple): `window.matchMedia` + `innerWidth` /
/// `innerHeight` read the tab's viewport. Apple's `getBreakpoint`
/// calls `matchMedia("(max-width: …)").matches` on every call;
/// the default viewport is 1024×768, so the S breakpoint is
/// false, M is true, L is false — and a resize flips them.
#[test]
fn match_media_uses_viewport() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__w = window.innerWidth; \
         globalThis.__h = window.innerHeight; \
         globalThis.__s = window.matchMedia('only screen and (max-width: 734px)').matches; \
         globalThis.__m = window.matchMedia('only screen and (max-width: 1068px)').matches; \
         globalThis.__l = window.matchMedia('only screen and (min-width: 1069px)').matches; \
         globalThis.__media = window.matchMedia('(max-width: 734px)').media; \
         globalThis.__plain = window.matchMedia('(max-width: 734px)').matches;",
    );
    assert_eq!(read_num(&mut tab, "__w"), 1024.0);
    assert_eq!(read_num(&mut tab, "__h"), 768.0);
    assert!(!read_bool(&mut tab, "__s"));
    assert!(read_bool(&mut tab, "__m"));
    assert!(!read_bool(&mut tab, "__l"));
    assert_eq!(read_str(&mut tab, "__media"), "(max-width: 734px)");
    assert!(!read_bool(&mut tab, "__plain"));
    // A resize re-evaluates on the next call (no stale value).
    tab.set_viewport(700.0, 900.0);
    run(
        &mut tab,
        "globalThis.__w2 = window.innerWidth; \
         globalThis.__s2 = window.matchMedia('only screen and (max-width: 734px)').matches; \
         globalThis.__m2 = window.matchMedia('only screen and (max-width: 1068px)').matches;",
    );
    assert_eq!(read_num(&mut tab, "__w2"), 700.0);
    assert!(read_bool(&mut tab, "__s2"));
    assert!(read_bool(&mut tab, "__m2"));
    // The listener methods exist and accept a listener (they
    // never fire in v1 — documented in `install_window`).
    run(
        &mut tab,
        "const m = window.matchMedia('(max-width: 734px)'); \
         m.addListener(()=>{}); m.addEventListener('change', ()=>{}); \
         globalThis.__onchange = m.onchange;",
    );
    assert!(matches!(
        tab.eval_value("__onchange").unwrap(),
        JsValue::Null
    ));
}

/// Compat round 1 (Apple): `window.screen` — Apple's
/// `head.built.js` feature test reads `window.screen.width`
/// and Pluto had no `screen` at all, so the `tablet` test
/// threw "cannot read property 'width' of undefined". The
/// screen reports the window size (no display-size channel
/// exists in Pluto — documented in `install_window`).
#[test]
fn window_screen_reports_viewport() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__sw = window.screen.width; \
         globalThis.__sh = window.screen.height; \
         globalThis.__aw = window.screen.availWidth; \
         globalThis.__ah = window.screen.availHeight; \
         globalThis.__cd = window.screen.colorDepth; \
         globalThis.__pd = window.screen.pixelDepth;",
    );
    assert_eq!(read_num(&mut tab, "__sw"), 1024.0);
    assert_eq!(read_num(&mut tab, "__sh"), 768.0);
    assert_eq!(read_num(&mut tab, "__aw"), 1024.0);
    assert_eq!(read_num(&mut tab, "__ah"), 768.0);
    assert_eq!(read_num(&mut tab, "__cd"), 24.0);
    assert_eq!(read_num(&mut tab, "__pd"), 24.0);
    tab.set_viewport(700.0, 900.0);
    run(&mut tab, "globalThis.__sw2 = window.screen.width;");
    assert_eq!(read_num(&mut tab, "__sw2"), 700.0);
}

/// Compat round 1 (Apple): `hreflang` reflects the content
/// attribute — the locale switcher's `_findCountryMatches`
/// reads `link.hreflang.split("-")` for every `[hreflang]`
/// element, and the property did not exist, so `.split` threw
/// on `undefined`.
#[test]
fn hreflang_reflects_attribute() {
    const LINKS: &str = r#"<!doctype html><html><head><link rel="alternate" hreflang="en-US" href="https://www.apple.com/us/"><link rel="alternate" hreflang="fr-FR" href="https://www.apple.com/fr/"></head><body><a id="plain" href="/">x</a></body></html>"#;
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(TestHost::from_html(LINKS)));
    run(
        &mut tab,
        "const links = document.querySelectorAll('[hreflang]'); \
         globalThis.__n = links.length; \
         globalThis.__first = links[0].hreflang; \
         globalThis.__country = links[0].hreflang.split('-')[1]; \
         globalThis.__plain = document.getElementById('plain').hreflang;",
    );
    assert_eq!(read_num(&mut tab, "__n"), 2.0);
    assert_eq!(read_str(&mut tab, "__first"), "en-US");
    assert_eq!(read_str(&mut tab, "__country"), "US");
    assert_eq!(read_str(&mut tab, "__plain"), "");
}

/// Compat round 1 (Apple): the DOM constructor globals —
/// `Node`, `Element`, `HTMLElement`, `Text`, `Comment`,
/// `Document`, `NodeList` — did not exist at all, so Apple's
/// analytics threw `NodeList is not defined` and its modules
/// threw `HTMLElement is not defined`. The constructors throw
/// on `new` ("Illegal constructor") per WebIDL, and
/// `instanceof` reads the real wrapper chains.
#[test]
fn dom_constructor_globals_and_instanceof() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__types = [typeof Node, typeof Element, typeof HTMLElement, typeof Text, typeof Comment, typeof Document, typeof NodeList].join(','); \
         globalThis.__body = document.body instanceof HTMLElement && document.body instanceof Element && document.body instanceof Node; \
         globalThis.__text = document.querySelector('p').firstChild instanceof Text; \
         globalThis.__doc = document instanceof Document; \
         globalThis.__arrIsList = document.querySelectorAll('p') instanceof NodeList; \
         let threw = false; try { new HTMLElement(); } catch (e) { threw = e instanceof TypeError; } \
         globalThis.__threw = threw;",
    );
    assert_eq!(
        read_str(&mut tab, "__types"),
        "function,function,function,function,function,function,function"
    );
    assert!(read_bool(&mut tab, "__body"));
    assert!(read_bool(&mut tab, "__text"));
    assert!(read_bool(&mut tab, "__doc"));
    // Round R3: querySelectorAll returns a real NodeList.
    assert!(read_bool(&mut tab, "__arrIsList"));
    assert!(read_bool(&mut tab, "__threw"));
}

/// Record 156 (Web Components first slice): `customElements`
/// did not exist at all — Joel's 2026-12-10 log hit
/// `customElements is not defined` ×7. Defining a name upgrades
/// the elements already in the document (constructor, then
/// `attributeChangedCallback` for observed attributes present,
/// then `connectedCallback`), and the lifecycle keeps firing on
/// attribute change (observed only), removal, re-insertion,
/// and moves (disconnected + connected).
#[test]
fn record156_define_upgrades_existing_and_lifecycle() {
    const CE_DOC: &str = r#"<!doctype html><html><body><my-el id="a" label="hi"></my-el><div id="host"></div></body></html>"#;
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(TestHost::from_html(CE_DOC)));
    run(
        &mut tab,
        "globalThis.__log = []; \
         class MyEl extends HTMLElement { \
           static observedAttributes = ['label']; \
           constructor() { super(); __log.push('ctor'); this.__made = true; } \
           connectedCallback() { __log.push('connected'); } \
           disconnectedCallback() { __log.push('disconnected'); } \
           attributeChangedCallback(name, oldValue, newValue) { \
             __log.push('attr:' + name + ':' + oldValue + '->' + newValue); } \
         } \
         globalThis.__MyEl = MyEl; \
         customElements.whenDefined('my-el').then((ctor) => { \
           __log.push('whenDefined:' + (ctor === MyEl)); }); \
         customElements.define('my-el', MyEl); \
         globalThis.__el = document.getElementById('a');",
    );
    assert_eq!(
        read_str(&mut tab, "__log.join(',')"),
        "ctor,attr:label:null->hi,connected,whenDefined:true"
    );
    assert!(read_bool(
        &mut tab,
        "__el instanceof __MyEl && __el instanceof HTMLElement && __el.__made === true"
    ));
    assert!(read_bool(
        &mut tab,
        "customElements.get('my-el') === __MyEl && customElements.getName(__MyEl) === 'my-el'"
    ));
    // Observed attribute changes fire; unobserved ones do not.
    run(
        &mut tab,
        "__el.setAttribute('label', 'bye'); \
         __el.setAttribute('other', 'x'); \
         __el.className = 'fancy'; \
         __el.removeAttribute('label');",
    );
    assert_eq!(
        read_str(&mut tab, "__log.join(',')"),
        "ctor,attr:label:null->hi,connected,whenDefined:true,\
         attr:label:hi->bye,attr:label:bye->null"
    );
    // Removal disconnects; re-insertion reconnects; a move
    // within the document fires both, in that order.
    run(&mut tab, "__el.remove();");
    assert!(read_str(&mut tab, "__log.join(',')").ends_with(",disconnected"));
    run(&mut tab, "document.body.appendChild(__el);");
    assert!(read_str(&mut tab, "__log.join(',')").ends_with(",disconnected,connected"));
    run(
        &mut tab,
        "document.getElementById('host').appendChild(__el);",
    );
    assert!(read_str(&mut tab, "__log.join(',')").ends_with(",connected,disconnected,connected"));
}

/// Record 156: elements created after `define` upgrade at
/// creation (`document.createElement`, `new MyEl()`, clone,
/// `innerHTML`), detached elements upgrade via
/// `customElements.upgrade(root)`, and parser-style insertion
/// (host-side, no mutation hook — simulated with
/// `document.write`) is caught by the tab-loop sweep.
#[test]
fn record156_create_direct_clone_inner_html_and_sweep() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__log = []; \
         class XFoo extends HTMLElement { \
           constructor() { super(); __log.push('ctor'); } \
           connectedCallback() { __log.push('connected'); } \
         } \
         globalThis.__XFoo = XFoo; \
         customElements.define('x-foo', XFoo); \
         globalThis.__made = document.createElement('x-foo');",
    );
    // Constructor ran at creation; not connected yet.
    assert_eq!(read_str(&mut tab, "__log.join(',')"), "ctor");
    assert!(read_bool(&mut tab, "__made instanceof __XFoo"));
    run(&mut tab, "document.body.appendChild(__made);");
    assert_eq!(read_str(&mut tab, "__log.join(',')"), "ctor,connected");
    // Direct construction creates a real element of that name.
    run(
        &mut tab,
        "globalThis.__direct = new __XFoo(); \
         globalThis.__directTag = __direct.tagName;",
    );
    assert_eq!(read_str(&mut tab, "__log.join(',')"), "ctor,connected,ctor");
    assert_eq!(read_str(&mut tab, "__directTag"), "X-FOO");
    assert!(read_bool(&mut tab, "__direct instanceof __XFoo"));
    // innerHTML insertion upgrades + connects; a clone upgrades
    // detached.
    run(
        &mut tab,
        "const host = document.createElement('div'); \
         document.body.appendChild(host); \
         host.innerHTML = '<x-foo id=\"inner\"></x-foo>'; \
         globalThis.__clone = document.getElementById('inner').cloneNode(false);",
    );
    assert_eq!(
        read_str(&mut tab, "__log.join(',')"),
        "ctor,connected,ctor,ctor,connected,ctor"
    );
    // A detached subtree upgrades on demand.
    run(
        &mut tab,
        "const frag = document.createElement('div'); \
         frag.innerHTML = '<x-foo></x-foo>'; \
         globalThis.__frag = frag;",
    );
    // innerHTML on a detached host already upgraded it (ctor,
    // no connected); upgrade() on an upgraded tree is a no-op.
    assert_eq!(
        read_str(&mut tab, "__log.join(',')"),
        "ctor,connected,ctor,ctor,connected,ctor,ctor"
    );
    run(&mut tab, "customElements.upgrade(__frag);");
    assert_eq!(
        read_str(&mut tab, "__log.join(',')"),
        "ctor,connected,ctor,ctor,connected,ctor,ctor"
    );
    // Parser-style insertion: document.write lands host-side
    // with no mutation hook; the sweep after the script task
    // upgrades + connects it.
    run(&mut tab, "document.write('<x-foo id=\"late\"></x-foo>');");
    assert_eq!(
        read_str(&mut tab, "__log.join(',')"),
        "ctor,connected,ctor,ctor,connected,ctor,ctor,ctor,connected"
    );
    assert!(read_bool(
        &mut tab,
        "document.getElementById('late') instanceof __XFoo"
    ));
}

/// Record 156: name validation, duplicate definition, the
/// honest `extends` refusal, `whenDefined` rejection for an
/// invalid name, and the registry's own shape. (`attachShadow`
/// exists since record 160.)
#[test]
fn record156_define_validation_and_registry_shape() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__log = []; \
         class AOne extends HTMLElement {} \
         const attempt = (label, fn) => { \
           try { fn(); __log.push(label + ':ok'); } \
           catch (e) { __log.push(label + ':' + e.name); } }; \
         attempt('nohyphen', () => customElements.define('foo', AOne)); \
         attempt('upper', () => customElements.define('Foo-bar', AOne)); \
         attempt('reserved', () => customElements.define('font-face', AOne)); \
         attempt('leading', () => customElements.define('-x', AOne)); \
         attempt('good', () => customElements.define('a-one', AOne)); \
         attempt('dupname', () => customElements.define('a-one', class extends HTMLElement {})); \
         attempt('dupctor', () => customElements.define('a-two', AOne)); \
         attempt('extends', () => customElements.define('a-three', class extends HTMLElement {}, { extends: 'div' })); \
         attempt('notctor', () => customElements.define('a-four', () => {})); \
         __log.push('get:' + String(customElements.get('nope-nope'))); \
         customElements.whenDefined('bad').then( \
           () => __log.push('whenDefined:resolved'), \
           (e) => __log.push('whenDefined:' + e.name)); \
         __log.push('registry:' + (customElements instanceof CustomElementRegistry)); \
         attempt('newregistry', () => new CustomElementRegistry()); \
         const el = document.createElement('a-one'); \
         __log.push('attachShadow:' + typeof el.attachShadow);",
    );
    assert_eq!(
        read_str(&mut tab, "__log.join(',')"),
        "nohyphen:SyntaxError,upper:SyntaxError,reserved:SyntaxError,\
         leading:SyntaxError,good:ok,dupname:NotSupportedError,\
         dupctor:NotSupportedError,extends:NotSupportedError,\
         notctor:TypeError,get:undefined,registry:true,\
         newregistry:TypeError,attachShadow:function,whenDefined:SyntaxError"
    );
}

/// Record 160 (Shadow DOM first slice): attachShadow open/closed,
/// error cases, constructor attach (the common pattern), query
/// encapsulation, slots (named/default/fallback/assignedNodes),
/// slotchange, and event retargeting.
#[test]
fn record160_attach_shadow_open_closed_and_errors() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__log = []; \
         const attempt = (label, fn) => { \
           try { fn(); __log.push(label + ':ok'); } \
           catch (e) { __log.push(label + ':' + e.name); } }; \
         const host = document.createElement('div'); \
         document.body.appendChild(host); \
         globalThis.__host = host; \
         attempt('badmode', () => host.attachShadow({ mode: 'ajar' })); \
         attempt('nomode', () => host.attachShadow({})); \
         attempt('noopts', () => host.attachShadow()); \
         globalThis.__root = host.attachShadow({ mode: 'open' }); \
         attempt('double', () => host.attachShadow({ mode: 'open' })); \
         const input = document.createElement('input'); \
         attempt('badhost', () => input.attachShadow({ mode: 'open' })); \
         __log.push('open:' + (host.shadowRoot === __root)); \
         __log.push('instanceof:' + (__root instanceof ShadowRoot) + '/' + \
           (__root instanceof DocumentFragment)); \
         __log.push('host:' + (__root.host === host) + ' mode:' + __root.mode); \
         __root.innerHTML = '<span id=\"in\" class=\"secret\">inside</span>'; \
         __log.push('shadowqs:' + __root.querySelector('.secret').textContent); \
         __log.push('shadowbyid:' + __root.getElementById('in').textContent); \
         __log.push('docqs:' + String(document.querySelector('.secret'))); \
         __log.push('hostqs:' + String(host.querySelector('.secret'))); \
         __log.push('docbyid:' + String(document.getElementById('in'))); \
         __log.push('innerhtml:' + __root.innerHTML); \
         const closedHost = document.createElement('div'); \
         document.body.appendChild(closedHost); \
         const closed = closedHost.attachShadow({ mode: 'closed' }); \
         closed.innerHTML = '<b>hidden</b>'; \
         __log.push('closed:' + String(closedHost.shadowRoot) + '/' + \
           closed.querySelector('b').textContent + '/' + closed.mode); \
         const clone = host.cloneNode(true); \
         __log.push('clone:' + String(clone.shadowRoot));",
    );
    assert_eq!(
        read_str(&mut tab, "__log.join(',')"),
        "badmode:TypeError,nomode:TypeError,noopts:TypeError,\
         double:NotSupportedError,badhost:NotSupportedError,\
         open:true,instanceof:true/true,host:true mode:open,\
         shadowqs:inside,shadowbyid:inside,docqs:null,hostqs:null,\
         docbyid:null,innerhtml:<span id=\"in\" class=\"secret\">inside</span>,\
         closed:null/hidden/closed,clone:null"
    );
}

#[test]
fn record160_custom_element_constructor_slots_and_slotchange() {
    const DOC160: &str = r#"<!doctype html><html><body><x-card id="card"><span slot="title">Title</span><p>Body text</p></x-card><x-card id="empty"></x-card></body></html>"#;
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(TestHost::from_html(DOC160)));
    run(
        &mut tab,
        "globalThis.__log = []; \
         class XInner extends HTMLElement { \
           connectedCallback() { __log.push('inner-connected'); } \
           disconnectedCallback() { __log.push('inner-disconnected'); } } \
         customElements.define('x-inner', XInner); \
         class XCard extends HTMLElement { \
           constructor() { super(); \
             const root = this.attachShadow({ mode: 'open' }); \
             root.innerHTML = '<h2><slot name=\"title\">No title</slot></h2>' + \
               '<div><slot>fallback</slot></div><x-inner></x-inner>'; \
             root.querySelectorAll('slot').forEach((s) => { \
               s.addEventListener('slotchange', () => { \
                 __log.push('slotchange:' + s.getRootNode().host.id + ':' + (s.name || 'default') + ':' + \
                   s.assignedNodes().length); }); }); \
           } \
           connectedCallback() { __log.push('card-connected'); } } \
         customElements.define('x-card', XCard); \
         globalThis.__card = document.getElementById('card');",
    );
    // Constructor attach worked during upgrade; the internal
    // custom element connected with the host; slotchange fired
    // at the checkpoint for both slots of both cards (the empty
    // card's slots report 0 assigned — fallback shows).
    let log = read_str(&mut tab, "__log.join(',')");
    assert!(log.contains("card-connected"), "{log}");
    assert!(log.contains("inner-connected"), "{log}");
    assert!(log.contains("slotchange:card:title:1"), "{log}");
    assert!(log.contains("slotchange:card:default:1"), "{log}");
    assert!(log.contains("slotchange:empty:title:0"), "{log}");
    assert!(read_bool(
        &mut tab,
        "__card.shadowRoot.querySelector('slot[name=title]') \
           .assignedElements()[0].textContent === 'Title'"
    ));
    assert!(read_bool(
        &mut tab,
        "__card.querySelector('p').assignedSlot === \
           __card.shadowRoot.querySelector('slot:not([name])')"
    ));
    assert!(read_bool(
        &mut tab,
        "(() => { const inner = __card.shadowRoot.querySelector('x-inner'); \
           return inner.isConnected && \
             inner.getRootNode() === __card.shadowRoot && \
             inner.getRootNode({ composed: true }) === document && \
             inner.ownerDocument === document && \
             __card.contains(inner) === false; })()"
    ));
    // Removing the host disconnects the shadow-internal element.
    run(&mut tab, "__card.remove();");
    assert!(read_str(&mut tab, "__log.join(',')").contains("inner-disconnected"));
}

#[test]
fn record160_event_retargeting_and_composed() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__log = []; \
         const host = document.createElement('div'); \
         host.id = 'evt-host'; \
         document.body.appendChild(host); \
         const root = host.attachShadow({ mode: 'open' }); \
         root.innerHTML = '<button id=\"b\">go</button>'; \
         const btn = root.querySelector('button'); \
         btn.addEventListener('ping', (e) => \
           __log.push('btn:' + e.target.id + ':' + e.currentTarget.id)); \
         root.addEventListener('ping', (e) => \
           __log.push('root:' + e.target.id)); \
         host.addEventListener('ping', (e) => \
           __log.push('host:' + e.target.id + ':' + \
             e.composedPath().map((n) => n.id || n.nodeName || 'window').join('>'))); \
         document.addEventListener('ping', (e) => \
           __log.push('doc:' + e.target.id)); \
         btn.dispatchEvent(new Event('ping', { bubbles: true, composed: true })); \
         __log.push('--'); \
         btn.dispatchEvent(new Event('ping', { bubbles: true, composed: false }));",
    );
    assert_eq!(
        read_str(&mut tab, "__log.join(',')"),
        "btn:b:b,root:b,host:evt-host:b>#document-fragment>evt-host>BODY>HTML>#document>window,\
         doc:evt-host,--,btn:b:b,root:b"
    );
}

/// Shadow DOM completion: manual slot assignment + assign()
/// errors, delegatesFocus focus delegation, init flags read
/// back, clonable roots clone (non-clonable do not).
#[test]
fn shadow_completion_manual_assign_delegates_focus_clonable() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__log = []; \
         const attempt = (label, fn) => { \
           try { fn(); __log.push(label + ':ok'); } \
           catch (e) { __log.push(label + ':' + e.name); } }; \
         const host = document.createElement('div'); \
         host.innerHTML = '<span id=\"a\">A</span><span id=\"b\">B</span>'; \
         document.body.appendChild(host); \
         const root = host.attachShadow({ mode: 'open', slotAssignment: 'manual', delegatesFocus: true, clonable: true, serializable: true }); \
         __log.push('flags:' + root.delegatesFocus + '/' + root.clonable + '/' + root.serializable + '/' + root.slotAssignment); \
         root.innerHTML = '<button id=\"btn\">go</button><slot id=\"s1\"></slot><slot id=\"s2\">fb</slot>'; \
         const s1 = root.getElementById('s1'); \
         const s2 = root.getElementById('s2'); \
         __log.push('before:' + s1.assignedNodes().length + '/' + s2.assignedNodes({ flatten: true })[0].textContent); \
         s1.assign(host.children[1], host.children[0]); \
         __log.push('assigned:' + s1.assignedNodes().map((n) => n.id).join('') + '/' + (host.children[0].assignedSlot === s1)); \
         s2.assign(host.children[0]); \
         __log.push('moved:' + s1.assignedNodes().length + '/' + s2.assignedNodes().length); \
         attempt('outside', () => s1.assign(document.body)); \
         const named = document.createElement('div'); \
         document.body.appendChild(named); \
         const namedRoot = named.attachShadow({ mode: 'open' }); \
         namedRoot.innerHTML = '<slot></slot>'; \
         attempt('named-assign', () => namedRoot.querySelector('slot').assign(named)); \
         attempt('bad-slot-assignment', () => document.createElement('div').attachShadow({ mode: 'open', slotAssignment: 'auto' })); \
         host.focus(); \
         __log.push('focus:' + (document.activeElement === host) + '/' + (root.activeElement.id)); \
         const clone = host.cloneNode(true); \
         __log.push('clonable:' + (clone.shadowRoot !== null) + '/' + clone.shadowRoot.querySelector('button').textContent + '/' + clone.shadowRoot.slotAssignment); \
         const plain = document.createElement('div'); \
         plain.attachShadow({ mode: 'open' }).innerHTML = '<p>x</p>'; \
         __log.push('nonclonable:' + String(plain.cloneNode(true).shadowRoot));",
    );
    assert_eq!(
        read_str(&mut tab, "__log.join(',')"),
        "flags:true/true/true/manual,before:0/fb,assigned:ba/true,\
         moved:1/1,outside:NotFoundError,named-assign:NotSupportedError,\
         bad-slot-assignment:TypeError,focus:true/btn,\
         clonable:true/go/manual,nonclonable:null"
    );
}

/// Shadow DOM completion: declarative shadow DOM from markup
/// and from innerHTML, closed composedPath filtering, and
/// MutationObserver scoping across the boundary.
#[test]
fn shadow_completion_declarative_closed_path_mutation_observer() {
    const DOC: &str = r#"<!doctype html><html><body><x-card id="card"><template shadowrootmode="open"><p id="in">inside</p><slot></slot></template><span>light</span></x-card></body></html>"#;
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(TestHost::from_html(DOC)));
    run(
        &mut tab,
        "globalThis.__log = []; \
         const card = document.getElementById('card'); \
         __log.push('decl:' + (card.shadowRoot !== null) + '/' + \
           card.shadowRoot.getElementById('in').textContent + '/' + \
           card.querySelector('template') + '/' + \
           card.shadowRoot.querySelector('slot').assignedNodes()[0].textContent); \
         const host = document.createElement('div'); \
         document.body.appendChild(host); \
         host.innerHTML = '<x-inner id=\"xi\"><template shadowrootmode=\"closed\"><b id=\"secret\">s</b></template></x-inner>'; \
         const xi = document.getElementById('xi'); \
         __log.push('decl-innerhtml-closed:' + String(xi.shadowRoot) + '/' + xi.innerHTML.includes('template')); \
         const closedHost = document.createElement('div'); \
         closedHost.id = 'ch'; \
         document.body.appendChild(closedHost); \
         const closed = closedHost.attachShadow({ mode: 'closed' }); \
         closed.innerHTML = '<button id=\"cb\">go</button>'; \
         const cb = closed.getElementById('cb'); \
         cb.addEventListener('ping', (e) => __log.push('inside-path:' + \
           e.composedPath().map((n) => n.id || n.nodeName || 'window').join('>'))); \
         closedHost.addEventListener('ping', (e) => __log.push('outside-path:' + \
           e.composedPath().map((n) => n.id || n.nodeName || 'window').join('>'))); \
         cb.dispatchEvent(new Event('ping', { bubbles: true, composed: true })); \
         globalThis.__seen = []; \
         const docObs = new MutationObserver((recs) => { \
           for (const r of recs) __seen.push('doc:' + r.type + ':' + (r.target.id || r.target.nodeName)); }); \
         docObs.observe(document.body, { childList: true, subtree: true, attributes: true }); \
         const rootObs = new MutationObserver((recs) => { \
           for (const r of recs) __seen.push('root:' + r.type); }); \
         rootObs.observe(card.shadowRoot, { childList: true, subtree: true, attributes: true }); \
         card.shadowRoot.getElementById('in').setAttribute('data-x', '1'); \
         const extra = document.createElement('i'); \
         card.shadowRoot.appendChild(extra); \
         card.setAttribute('data-y', '2');",
    );
    let log = read_str(&mut tab, "__log.join(',')");
    assert!(log.contains("decl:true/inside/null/light"), "{log}");
    assert!(log.contains("decl-innerhtml-closed:null/false"), "{log}");
    assert!(
        log.contains("inside-path:cb>#document-fragment>ch>BODY>HTML>#document>window"),
        "{log}"
    );
    assert!(
        log.contains("outside-path:ch>BODY>HTML>#document>window"),
        "{log}"
    );
    // Mutation delivery is a microtask checkpoint; a fresh run
    // drains it. Document observer sees the host attribute but
    // nothing inside the shadow tree; root observer sees both
    // shadow mutations.
    run(&mut tab, "globalThis.__drained = __seen.join(',');");
    let seen = read_str(&mut tab, "__drained");
    assert!(seen.contains("root:attributes"), "{seen}");
    assert!(seen.contains("root:childList"), "{seen}");
    assert!(seen.contains("doc:attributes:card"), "{seen}");
    assert!(!seen.contains("doc:childList"), "{seen}");
}

/// Compat round 1 (Yahoo): the sibling/child getters plus
/// `CharacterData.data` on comment nodes — React's flight
/// loader (`$RC`) flips the `<!--$?-->` Suspense marker
/// before `<template id="B:0">` via
/// `a.previousSibling.data = "$~"`, and every piece of that
/// chain was missing (`previousSibling` read `undefined`,
/// comments had no `data` accessor, the host rejected comment
/// writes).
#[test]
fn sibling_navigation_and_comment_data() {
    const YAHOO_SHAPE: &str = r#"<!doctype html><html><body><div id="d"><button id="x">b</button><!--$?--><template id="B:0"></template><nav id="n"></nav><!--/$--></div></body></html>"#;
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(TestHost::from_html(YAHOO_SHAPE)));
    run(
        &mut tab,
        "const t = document.getElementById('B:0'); \
         const prev = t.previousSibling; \
         globalThis.__prevType = prev.nodeType; \
         globalThis.__prevName = prev.nodeName; \
         globalThis.__prevData = prev.data; \
         prev.data = '$~'; \
         globalThis.__flipped = t.previousSibling.data; \
         globalThis.__nextIsNav = t.nextSibling === document.getElementById('n'); \
         globalThis.__firstIsBtn = document.getElementById('d').firstChild === document.getElementById('x'); \
         globalThis.__lastIsComment = document.getElementById('d').lastChild.nodeType === 8; \
         globalThis.__prevEl = t.previousElementSibling === document.getElementById('x'); \
         globalThis.__nextEl = t.nextElementSibling === document.getElementById('n'); \
         globalThis.__btnPrevNull = document.getElementById('x').previousSibling === null; \
         globalThis.__lastNextNull = document.getElementById('d').lastChild.nextSibling === null; \
         globalThis.__prevIsComment = prev instanceof Comment;",
    );
    assert_eq!(read_num(&mut tab, "__prevType"), 8.0);
    assert_eq!(read_str(&mut tab, "__prevName"), "#comment");
    assert_eq!(read_str(&mut tab, "__prevData"), "$?");
    assert_eq!(read_str(&mut tab, "__flipped"), "$~");
    assert!(read_bool(&mut tab, "__nextIsNav"));
    assert!(read_bool(&mut tab, "__firstIsBtn"));
    assert!(read_bool(&mut tab, "__lastIsComment"));
    assert!(read_bool(&mut tab, "__prevEl"));
    assert!(read_bool(&mut tab, "__nextEl"));
    assert!(read_bool(&mut tab, "__btnPrevNull"));
    assert!(read_bool(&mut tab, "__lastNextNull"));
    assert!(read_bool(&mut tab, "__prevIsComment"));
}

/// `querySelectorAll` returns a real Array, so the spread in
/// s.js (`[...document.querySelectorAll("p")]`) works.
#[test]
fn spread_of_query_selector_all_works() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const ps = [...document.querySelectorAll('p')]; \
         globalThis.__r = ps.length + ':' + ps[0].id;",
    );
    assert_eq!(read_str(&mut tab, "__r"), "1:para");
}

/// Site-compat round: the literal example.com script (one English
/// paragraph in the document, the rest injected by s.js) runs to
/// completion on the bindings and leaves six paragraphs, the
/// Learn-more link, the book SVG, and English first.
#[test]
fn example_com_script_injects_translations() {
    const EXAMPLE: &str = r#"<!doctype html><html lang=en><head><meta charset=utf-8><link rel=icon href=data:,><meta name=viewport content="width=device-width,initial-scale=1"><title>Example Domain</title><style>html{color-scheme:light dark;background:light-dark(#eee,#222)}body{font:16px/1.6 system-ui,sans-serif;max-width:26em;margin:auto;padding:25vh 2em 2em;text-align:center}</style></head><body><p>This domain is for use in documentation examples without needing permission. This is not a service; avoid relying on it for testing and monitoring purposes.</p><script src=/s.js></script></body></html>"#;
    // Byte-for-byte the script example.com serves at /s.js
    // (2026-11-30), with the page's own HTML above.
    const S_JS: &str = r##"var B=document.body,P,p;B.children[0].insertAdjacentHTML("afterend","<p lang=ar dir=rtl>هذا النطاق مُخصص للاستخدام في أمثلة التوثيق دون الحاجة إلى إذن. هذه ليست خدمة، يُرجى تجنب الاعتماد عليها لأغراض الاختبار والمراقبة.</p><p lang=zh>该域名仅用于文档示例，无需获得许可。这并非一项服务，请勿将其用于测试和监控目的。</p><p lang=fr>L’usage de ce domaine est réservé à des exemples de documentation, sans autorisation préalable.  Il ne s’agit pas d’un service ; son utilisation à des fins de test ou de surveillance est à éviter.</p><p lang=ru>Данный домен предназначен для использования в примерах документации без необходимости получения предварительного разрешения. Это не сервис; не рекомендуется его использование для тестирования и мониторинга.</p><p lang=es>Este dominio está destinado al uso en ejemplos de documentación sin necesidad de permiso. Esto no es un servicio; evitar utilizarlo para realizar pruebas o monitoreos.</p><a href=https://iana.org/help/example-domains>Learn more</a>");P=[...B.querySelectorAll("p")];P[0].lang="en";navigator.languages.some(l=>p=P.find(p=>p.lang==l.split("-")[0]));p=p||P[0];B.prepend(p);B.insertAdjacentHTML("afterbegin",'<style>svg{display:block;margin:-2.75em auto 0;opacity:.55}p+p{font-size:.875em;opacity:.6}</style><svg viewBox=0,0,20,20 width=44 height=44 fill=currentColor aria-hidden=true><path fill=none stroke=currentColor stroke-width=1.3 stroke-linejoin=round d="M6 4H3v12q4 0 7 1.5-1-3.5-4-4.5V2q3.5 1 4 3v12.5q3-1.5 7-1.5V4q-4.5 0-7 1"/><g transform=rotate(-6,13.6,8.3)><path id=q d="M11.5 6.6h1.8v1.8l-1 1.6-.6-.3.8-1.3h-1z"/><use href=#q x=2.4 /></g></svg>')"##;
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(TestHost::from_html(EXAMPLE)));
    run(&mut tab, S_JS);
    assert_eq!(
        read_num(&mut tab, "document.querySelectorAll('p').length"),
        6.0
    );
    assert_eq!(
        read_str(&mut tab, "document.querySelectorAll('p')[0].lang"),
        "en"
    );
    assert_eq!(
        read_str(&mut tab, "document.querySelectorAll('p')[1].lang"),
        "ar"
    );
    assert_eq!(
        read_str(&mut tab, "document.querySelectorAll('p')[5].lang"),
        "es"
    );
    assert!(read_bool(
        &mut tab,
        "document.querySelector('a[href*=\"iana.org\"]') !== null"
    ));
    assert!(read_bool(
        &mut tab,
        "document.querySelector('svg') !== null"
    ));
    assert!(read_bool(
        &mut tab,
        "document.querySelector('use') !== null"
    ));
}

#[test]
fn document_write_appends_markup() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "document.write('<p id=\"w\">written</p>'); \
         document.writeln('<span id=\"w2\">two</span>'); \
         globalThis.__r = [document.getElementById('w').textContent, document.getElementById('w2').textContent].join(',');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "written,two");
}

#[test]
fn click_dispatches_and_bubbles() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const order = []; \
         const btn = document.getElementById('btn'); \
         btn.addEventListener('click', (e) => order.push('btn:' + e.target.id + ':' + e.currentTarget.id)); \
         document.getElementById('app').addEventListener('click', () => order.push('app')); \
         document.addEventListener('click', () => order.push('doc')); \
         window.addEventListener('click', () => order.push('win')); \
         btn.click(); \
         globalThis.__r = order.join(',');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "btn:btn:btn,app,doc,win");
}

#[test]
fn stop_propagation_and_prevent_default() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const order = []; \
         const btn = document.getElementById('btn'); \
         btn.addEventListener('click', (e) => { order.push('btn'); e.stopPropagation(); }); \
         document.getElementById('app').addEventListener('click', () => order.push('app')); \
         const ev = new Event('click', { bubbles: true, cancelable: true }); \
         ev.preventDefault(); \
         const notCanceled = btn.dispatchEvent(new Event('click', { bubbles: true, cancelable: true })); \
         const canceled = btn.dispatchEvent(ev); \
         globalThis.__r = [order.join(','), notCanceled, canceled, ev.defaultPrevented].join('|');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "btn,btn|true|false|true");
}

#[test]
fn capture_listeners_run_first() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const order = []; \
         const btn = document.getElementById('btn'); \
         document.getElementById('app').addEventListener('click', () => order.push('capture'), true); \
         document.getElementById('app').addEventListener('click', () => order.push('bubble'), false); \
         btn.addEventListener('click', () => order.push('target')); \
         btn.click(); \
         globalThis.__r = order.join(',');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "capture,target,bubble");
}

#[test]
fn remove_and_once_listeners() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "let n = 0; let m = 0; \
         const btn = document.getElementById('btn'); \
         const f = () => { n++; }; \
         btn.addEventListener('click', f); \
         btn.addEventListener('click', f); \
         btn.click(); \
         btn.removeEventListener('click', f); \
         btn.click(); \
         btn.addEventListener('click', () => { m++; }, { once: true }); \
         btn.click(); btn.click(); \
         globalThis.__r = [n, m].join(',');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "1,1");
}

#[test]
fn custom_event_carries_detail() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "let got = null; \
         document.getElementById('app').addEventListener('made-up', (e) => { got = e.detail; }); \
         const ev = new CustomEvent('made-up', { bubbles: true, detail: 42 }); \
         document.getElementById('btn').dispatchEvent(ev); \
         globalThis.__r = String(got);",
    );
    assert_eq!(read_str(&mut tab, "__r"), "42");
}

#[test]
fn throwing_listener_does_not_stop_dispatch() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const order = []; \
         const btn = document.getElementById('btn'); \
         btn.addEventListener('click', () => { throw new Error('listener-boom'); }); \
         btn.addEventListener('click', () => order.push('second')); \
         btn.click(); \
         globalThis.__r = order.join(',');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "second");
    assert!(
        tab.script_errors()
            .iter()
            .any(|e| e.contains("listener-boom")),
        "listener error recorded: {:?}",
        tab.script_errors()
    );
}

#[test]
fn external_dispatch_arrives_as_a_task() {
    let host = TestHost::from_html(DOC);
    let btn = host.find_tag(host.dom.root().unwrap(), "button").unwrap();
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(host));
    run(
        &mut tab,
        "let n = 0; document.getElementById('btn').addEventListener('click', () => { n++; });",
    );
    tab.dispatch_event(btn, "click", true);
    tab.run_until_idle().unwrap();
    assert_eq!(read_num(&mut tab, "n"), 1.0);
}

// ---------------------------------------------------------------- identity

#[test]
fn wrapper_identity_holds() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__r = [
           document.body === document.body,
           document.getElementById('para') === document.getElementById('para'),
           document.getElementById('para').parentNode === document.getElementById('app'),
           document.querySelector('.item') === document.querySelectorAll('.item')[0],
           document.body.parentNode === document.documentElement,
           document.getElementById('para').parentElement === document.getElementById('app'),
           document.body.parentElement === document.documentElement,
           document.documentElement.parentElement,
           document.getElementById('para').firstChild.parentElement === document.getElementById('para'),
         ].join(',');",
    );
    assert_eq!(
        read_str(&mut tab, "__r"),
        // `documentElement.parentElement` is `null` (its parent is
        // the Document); `join` renders it as an empty slot.
        "true,true,true,true,true,true,true,,true"
    );
}

#[test]
fn stale_keys_read_null_and_setters_throw() {
    let mut tab = test_tab();
    // A detached node is still a live node: removal is not
    // staleness, so its getters keep working and it is no longer
    // findable by id.
    run(
        &mut tab,
        "const p = document.getElementById('para'); \
         globalThis.__p = p; \
         p.parentNode.removeChild(p); \
         globalThis.__r = [p.textContent, p.tagName, document.getElementById('para')].join('|');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "Hello|P|");
    // True staleness: swap the host for a fresh document. The old
    // wrapper's key no longer validates against the new Dom, so
    // getters read null (repeatedly — the evicted id stays stale)
    // and setters throw TypeError.
    tab.set_dom_host(Box::new(TestHost::from_html(
        "<html><head><title>Other</title></head><body><p>other</p></body></html>",
    )));
    run(
        &mut tab,
        "globalThis.__r = [__p.textContent, __p.tagName, __p.parentNode].join('|'); \
         let name = 'none'; \
         try { __p.textContent = 'x'; } catch (e) { name = e.name; } \
         globalThis.__setter = name;",
    );
    // (`join` renders `null` as `""`, so three nulls read as `"||"`.)
    assert_eq!(read_str(&mut tab, "__r"), "||");
    assert_eq!(read_str(&mut tab, "__setter"), "TypeError");
}

// ---------------------------------------------------------------- console

#[test]
fn console_goes_to_the_host_log() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "console.log('hello', 42, true); console.warn('careful'); console.error('boom');",
    );
    let lines = tab.console_lines();
    assert_eq!(
        lines,
        vec![
            ("log".to_string(), "hello 42 true".to_string()),
            ("warn".to_string(), "careful".to_string()),
            ("error".to_string(), "boom".to_string()),
        ]
    );
}

#[test]
fn console_drain_takes_only_new_lines() {
    // Stage 17 (M9 stages 1–2): the drain is a take, not a
    // clone — a tick with nothing new sends nothing, and a
    // later log arrives exactly once.
    let mut tab = test_tab();
    run(&mut tab, "console.log('one');");
    assert_eq!(
        tab.take_console_lines(),
        vec![("log".to_string(), "one".to_string())]
    );
    assert!(tab.take_console_lines().is_empty());
    assert!(tab.console_lines().is_empty());
    run(&mut tab, "console.log('two'); console.warn('three');");
    assert_eq!(
        tab.take_console_lines(),
        vec![
            ("log".to_string(), "two".to_string()),
            ("warn".to_string(), "three".to_string()),
        ]
    );
    assert!(tab.take_console_lines().is_empty());
}

#[test]
fn console_drain_carries_uncaught_errors_as_error_lines() {
    // Stage 17 (M9 stages 1–2): a throwing script reaches the
    // same drain as an `("error", …)` line, and is consumed by
    // it — `script_errors` is empty after the drain.
    let mut tab = test_tab();
    run(&mut tab, "throw new Error('kaboom');");
    assert!(
        tab.script_errors().iter().any(|e| e.contains("kaboom")),
        "expected kaboom in errors: {:?}",
        tab.script_errors()
    );
    let lines = tab.take_console_lines();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].0, "error");
    assert!(lines[0].1.contains("kaboom"), "line: {:?}", lines[0]);
    assert!(tab.script_errors().is_empty());
    assert!(tab.take_console_lines().is_empty());
}

#[test]
fn repl_eval_formats_values_and_throws() {
    // Stage 17 (M9 stages 1–2): the REPL formats on the tab
    // thread — primitives render like `String(value)`, an
    // object renders `[object Object]`, and a throw comes back
    // as the formatted exception, not a panic.
    let mut tab = test_tab();
    assert_eq!(tab.eval_to_string("1 + 2").unwrap(), "3");
    assert_eq!(tab.eval_to_string("'a' + 'b'").unwrap(), "ab");
    assert_eq!(tab.eval_to_string("1 < 2").unwrap(), "true");
    assert_eq!(tab.eval_to_string("undefined").unwrap(), "undefined");
    assert_eq!(tab.eval_to_string("null").unwrap(), "null");
    assert_eq!(tab.eval_to_string("({a: 1})").unwrap(), "[object Object]");
    assert_eq!(tab.eval_to_string("[1, 2]").unwrap(), "1,2");
    let err = tab.eval_to_string("throw new Error('repl-boom');");
    assert!(err.is_err());
    assert!(
        err.unwrap_err().contains("repl-boom"),
        "expected repl-boom in the formatted throw"
    );
    // A snippet sees page state, like a page script would.
    run(&mut tab, "const replState = 41;");
    assert_eq!(tab.eval_to_string("replState + 1").unwrap(), "42");
}

// ---------------------------------------------------------------- onerror

#[test]
fn window_onerror_can_suppress_the_report() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const seen = []; \
         window.onerror = (msg) => { seen.push(msg); return true; }; \
         globalThis.__seen = seen;",
    );
    tab.eval_script("throw new Error('suppressed-boom');", "s.js")
        .unwrap();
    tab.run_until_idle().unwrap();
    assert!(
        read_str(&mut tab, "__seen.join(',')").contains("suppressed-boom"),
        "onerror saw the error"
    );
    assert!(
        tab.script_errors().is_empty(),
        "suppressed error must not be recorded: {:?}",
        tab.script_errors()
    );
}

#[test]
fn window_onerror_returning_false_keeps_the_report() {
    let mut tab = test_tab();
    run(&mut tab, "window.onerror = () => false;");
    tab.eval_script("throw new Error('kept-boom');", "s.js")
        .unwrap();
    tab.run_until_idle().unwrap();
    assert!(
        tab.script_errors().iter().any(|e| e.contains("kept-boom")),
        "error kept: {:?}",
        tab.script_errors()
    );
}

// ---------------------------------------------------------------- timers + dom

#[test]
fn timer_callback_mutates_the_dom() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "let n = 0; \
         setTimeout(() => { \
           n++; \
           document.getElementById('para').textContent = 'later ' + n; \
         }, 0);",
    );
    assert_eq!(
        read_str(&mut tab, "document.getElementById('para').textContent"),
        "later 1"
    );
}

#[test]
fn raf_callback_mutates_the_dom() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "let ts = 0; \
         requestAnimationFrame((t) => { \
           ts = t; \
           document.getElementById('para').textContent = 'framed'; \
         });",
    );
    assert_eq!(
        read_str(&mut tab, "document.getElementById('para').textContent"),
        "framed"
    );
    assert!(read_num(&mut tab, "ts") >= 0.0);
}

#[test]
fn microtask_runs_before_timeout_with_dom() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const order = []; \
         setTimeout(() => order.push('timeout'), 0); \
         queueMicrotask(() => order.push('micro')); \
         Promise.resolve().then(() => order.push('promise')); \
         globalThis.__order = order;",
    );
    // The microtasks drain in the checkpoint after the script task;
    // the timeout fires on a later turn.
    assert_eq!(
        read_str(&mut tab, "__order.join(',')"),
        "micro,promise,timeout"
    );
}

// ---------------------------------------------------------------- Record 95: requestIdleCallback + indexedDB stub

/// Record 95: `requestIdleCallback` fires on the loop's next idle
/// point with a real IdleDeadline (`didTimeout` false, a numeric
/// `timeRemaining()` inside the spec's 0..=50 ms cap). It is a
/// real scheduling hook, not a stub: the callback does not run
/// synchronously.
#[test]
fn record95_request_idle_callback_runs_with_deadline() {
    let mut tab = test_tab();
    assert_eq!(read_str(&mut tab, "typeof requestIdleCallback"), "function");
    run(
        &mut tab,
        "window.__idle = null; window.__ranSync = false; \
         requestIdleCallback(function (d) { \
           window.__idle = { didTimeout: d.didTimeout, remaining: d.timeRemaining(), hasFn: typeof d.timeRemaining }; \
         }); \
         window.__ranSync = (window.__idle !== null);",
    );
    // Not synchronous: the flag read right after registration is false.
    assert!(!read_bool(&mut tab, "window.__ranSync"));
    assert_eq!(read_str(&mut tab, "typeof window.__idle"), "object");
    assert!(!read_bool(&mut tab, "window.__idle.didTimeout"));
    assert_eq!(read_str(&mut tab, "window.__idle.hasFn"), "function");
    let remaining = read_num(&mut tab, "window.__idle.remaining");
    assert!(
        (0.0..=50.0).contains(&remaining),
        "timeRemaining {remaining} outside 0..=50"
    );
}

/// Record 95: `cancelIdleCallback` prevents the callback from
/// running, and a non-function argument is a TypeError.
#[test]
fn record95_cancel_idle_callback_prevents_run() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "window.__idle = false; \
         var id = requestIdleCallback(function () { window.__idle = true; }); \
         cancelIdleCallback(id); \
         window.__err = null; \
         try { requestIdleCallback(42); } catch (e) { window.__err = e.name; }",
    );
    assert!(!read_bool(&mut tab, "window.__idle"));
    assert_eq!(read_str(&mut tab, "window.__err"), "TypeError");
}

/// Record 95 shipped an indexedDB stub; record 169 replaced
/// it with the real API. Without a document origin (no fetch
/// backend attached, the opaque-origin shape) `open()` throws
/// `SecurityError` synchronously, per spec.
#[test]
fn record95_indexeddb_stub_fails_via_onerror_not_throw() {
    let mut tab = test_tab();
    assert_eq!(read_str(&mut tab, "typeof indexedDB"), "object");
    run(
        &mut tab,
        "window.__errName = null; \
         try { indexedDB.open('x'); } catch (e) { window.__errName = e.name; }",
    );
    assert_eq!(read_str(&mut tab, "window.__errName"), "SecurityError");
    assert!(tab.script_errors().is_empty(), "{:?}", tab.script_errors());
}

/// Record 95: `form.action` returns the resolved URL, not
/// `undefined` (the probe found the gap on Google's fallback
/// form: `<form action="/search">` read `undefined` from JS
/// even though submission used the attribute and worked).
#[test]
fn record95_form_action_returns_resolved_url() {
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(TestHost::from_html(
        "<!doctype html><html><body>\
         <form id=\"f\" action=\"/search\"><input name=\"q\"></form>\
         <form id=\"g\"><input name=\"q\"></form></body></html>",
    )));
    run(
        &mut tab,
        "globalThis.__r = [ \
           document.getElementById('f').action, \
           document.getElementById('g').action, \
           document.querySelector('input').action \
         ].join('|');",
    );
    assert_eq!(
        read_str(&mut tab, "__r"),
        "https://example.com/search|https://example.com/|"
    );
}

// ---------------------------------------------------------------- fetch

#[test]
fn fetch_json_loader_updates_the_dom() {
    let (backend, requests) = FakeBackend::ok(r#"{"items":[1,2,3]}"#);
    let mut tab = test_tab();
    tab.set_fetch_backend(backend);
    run(
        &mut tab,
        "fetch('/api/items') \
           .then((r) => { globalThis.__status = r.status; globalThis.__ok = r.ok; return r.json(); }) \
           .then((d) => { document.getElementById('para').textContent = 'items:' + d.items.length; });",
    );
    assert_eq!(
        read_str(&mut tab, "document.getElementById('para').textContent"),
        "items:3"
    );
    assert_eq!(read_num(&mut tab, "__status"), 200.0);
    assert!(read_bool(&mut tab, "__ok"));
    assert_eq!(requests.lock().unwrap().len(), 1);
    assert_eq!(
        requests.lock().unwrap()[0].url,
        "https://example.com/api/items"
    );
    assert_eq!(requests.lock().unwrap()[0].method, "GET");
}

#[test]
fn fetch_response_fields_and_text() {
    let (backend, _) = FakeBackend::ok("hello body");
    let mut tab = test_tab();
    tab.set_fetch_backend(backend);
    run(
        &mut tab,
        "fetch('/x') \
           .then((r) => { \
             globalThis.__r = [r.status, r.statusText, r.ok, r.headers.get('x-test'), r.headers.get('X-TEST'), r.headers.get('missing')].join('|'); \
             return r.text(); \
           }) \
           .then((t) => { globalThis.__body = t; });",
    );
    assert_eq!(read_str(&mut tab, "__r"), "200|OK|true|yes|yes|");
    assert_eq!(read_str(&mut tab, "__body"), "hello body");
}

#[test]
fn fetch_rejects_without_a_backend() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "fetch('/x').catch((e) => { globalThis.__caught = e.name + ':' + e.message; });",
    );
    assert!(
        read_str(&mut tab, "__caught").contains("TypeError"),
        "caught: {}",
        read_str(&mut tab, "__caught")
    );
}

#[test]
fn fetch_backend_error_rejects() {
    let mut tab = test_tab();
    tab.set_fetch_backend(FakeBackend::failing(FetchError::Network(
        "connection refused".to_string(),
    )));
    run(
        &mut tab,
        "fetch('/x').catch((e) => { globalThis.__caught = e.message; });",
    );
    assert!(
        read_str(&mut tab, "__caught").contains("connection refused"),
        "caught: {}",
        read_str(&mut tab, "__caught")
    );
}

/// Compat round 1 (JS gaps, gap 2): a fetch that fails at the
/// network with NO handler attached must be recorded as an
/// unhandled rejection — a JS-rendered page whose data fetch
/// dies must not fail silently. (The worker-level test
/// `worker_fetch_network_failure_rejects_and_surfaces` proves
/// the same end to end; this one isolates the engine.)
#[test]
fn fetch_backend_error_unhandled_rejection_is_recorded() {
    let mut tab = test_tab();
    tab.set_fetch_backend(FakeBackend::failing(FetchError::Network(
        "connection refused".to_string(),
    )));
    run(&mut tab, "fetch('/x');");
    assert!(
        tab.script_errors()
            .iter()
            .any(|e| e.contains("Uncaught (in promise)") && e.contains("connection refused")),
        "expected an Uncaught (in promise) report naming the failure, got: {:?}",
        tab.script_errors()
    );
}

#[test]
fn response_constructor() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const r = new Response('hi', { status: 201, statusText: 'Created' }); \
         globalThis.__r = [r.status, r.statusText, r.ok].join('|'); \
         r.text().then((t) => { globalThis.__body = t; });",
    );
    assert_eq!(read_str(&mut tab, "__r"), "201|Created|true");
    assert_eq!(read_str(&mut tab, "__body"), "hi");
}

#[test]
fn headers_constructor_and_methods() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const h = new Headers({ 'X-A': '1', 'x-b': '2' }); \
         h.set('X-C', '3'); \
         globalThis.__r = [h.get('x-a'), h.get('X-B'), h.has('x-c'), h.get('missing')].join('|');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "1|2|true|");
}

#[test]
fn fetch_json_parse_error_rejects() {
    let (backend, _) = FakeBackend::ok("not json {");
    let mut tab = test_tab();
    tab.set_fetch_backend(backend);
    run(
        &mut tab,
        "fetch('/x').then((r) => r.json()).catch((e) => { globalThis.__caught = e.name; });",
    );
    assert_eq!(read_str(&mut tab, "__caught"), "SyntaxError");
}

// Stage 9 Rec 1: the realm-side gate compares parsed `Origin`s.
// The backend never sees a rejected fetch.

#[test]
fn fetch_absolute_same_origin_allowed() {
    let (backend, requests) =
        FakeBackend::ok_with_origin("ok", Some(Origin::from_url("https://example.com/page")));
    let mut tab = test_tab();
    tab.set_fetch_backend(backend);
    run(
        &mut tab,
        "fetch('https://example.com/api') \
           .then((r) => r.text()) \
           .then((t) => { globalThis.__body = t; }) \
           .catch((e) => { globalThis.__caught = e.message; });",
    );
    assert_eq!(read_str(&mut tab, "__body"), "ok");
    assert_eq!(requests.lock().unwrap().len(), 1);
}

#[test]
fn fetch_absolute_same_origin_default_port_allowed() {
    // `https://example.com:443` is the same origin as
    // `https://example.com` (default-port normalization) — the
    // gate must not falsely reject it.
    let (backend, requests) =
        FakeBackend::ok_with_origin("ok", Some(Origin::from_url("https://example.com")));
    let mut tab = test_tab();
    tab.set_fetch_backend(backend);
    run(
        &mut tab,
        "fetch('https://example.com:443/api') \
           .then((r) => r.text()) \
           .then((t) => { globalThis.__body = t; });",
    );
    assert_eq!(read_str(&mut tab, "__body"), "ok");
    assert_eq!(requests.lock().unwrap().len(), 1);
}

#[test]
fn fetch_absolute_cross_origin_passes_through_to_backend() {
    // Stage 9 Rec 2 completion: the realm-side gate is a
    // pass-through — cross-origin enforcement lives in the
    // browser-side backend + pluto-net CORS, not in the realm.
    // A default-mode (`cors`) cross-origin fetch therefore
    // reaches the backend; the backend decides (here the fake
    // answers 200, so the promise resolves).
    let (backend, requests) =
        FakeBackend::ok_with_origin("ok", Some(Origin::from_url("https://example.com/page")));
    let mut tab = test_tab();
    tab.set_fetch_backend(backend);
    run(
        &mut tab,
        "fetch('https://evil.example/x') \
           .then((r) => r.text()) \
           .then((t) => { globalThis.__body = t; });",
    );
    assert_eq!(read_str(&mut tab, "__body"), "ok");
    let seen = requests.lock().unwrap();
    assert_eq!(seen.len(), 1, "the backend sees the cross-origin fetch");
    assert_eq!(seen[0].url, "https://evil.example/x");
    assert_eq!(seen[0].mode, RequestMode::Cors, "default mode is cors");
}

#[test]
fn fetch_absolute_cross_origin_port_passes_through_to_backend() {
    // A different port is a different origin, even on the same
    // host — but at the realm the fetch still passes through;
    // the origin distinction is enforced browser-side.
    let (backend, requests) =
        FakeBackend::ok_with_origin("ok", Some(Origin::from_url("https://example.com/")));
    let mut tab = test_tab();
    tab.set_fetch_backend(backend);
    run(
        &mut tab,
        "fetch('https://example.com:8443/x') \
           .then((r) => r.text()) \
           .then((t) => { globalThis.__body = t; });",
    );
    assert_eq!(read_str(&mut tab, "__body"), "ok");
    assert_eq!(
        requests.lock().unwrap().len(),
        1,
        "the backend sees the cross-origin-port fetch"
    );
}

#[test]
fn fetch_relative_allowed_with_origin_tracked() {
    // Relative URLs resolve against the document base browser-side,
    // so the realm-side gate passes them through.
    let (backend, requests) =
        FakeBackend::ok_with_origin("ok", Some(Origin::from_url("https://example.com/page")));
    let mut tab = test_tab();
    tab.set_fetch_backend(backend);
    run(
        &mut tab,
        "fetch('/api/items') \
           .then((r) => r.text()) \
           .then((t) => { globalThis.__body = t; });",
    );
    assert_eq!(read_str(&mut tab, "__body"), "ok");
    assert_eq!(requests.lock().unwrap().len(), 1);
}

// ---------------------------------------------------------------- misc

#[test]
fn document_open_and_close() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const d = document.open(); \
         globalThis.__r = (d === document); \
         document.close();",
    );
    assert!(read_bool(&mut tab, "__r"));
}

#[test]
fn performance_now_advances() {
    let mut tab = test_tab();
    run(&mut tab, "globalThis.__t0 = performance.now();");
    std::thread::sleep(std::time::Duration::from_millis(5));
    let t1 = read_num(&mut tab, "performance.now()");
    assert!(t1 > read_num(&mut tab, "__t0"));
}

#[test]
fn geometry_reads_force_a_flush_and_return_the_box() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const el = document.getElementById('para'); \
         const r = el.getBoundingClientRect(); \
         globalThis.__rect = r.x + ',' + r.y + ',' + r.width + ',' + r.height + ',' + r.right + ',' + r.bottom; \
         globalThis.__ow = el.offsetWidth; \
         globalThis.__oh = el.offsetHeight;",
    );
    // TestHost geometry: 0,0,100x50 for every node.
    assert_eq!(read_str(&mut tab, "__rect"), "0,0,100,50,100,50");
    assert_eq!(read_num(&mut tab, "__ow"), 100.0);
    assert_eq!(read_num(&mut tab, "__oh"), 50.0);
}

// ---------------------------------------------------------------- Record 102: layout metrics / scroll / innerText / onLine / Blob / structuredClone / postMessage

#[test]
fn record102_layout_metrics_read_from_the_host() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const el = document.getElementById('para'); \
         globalThis.__cw = el.clientWidth; \
         globalThis.__ch = el.clientHeight; \
         globalThis.__sw = el.scrollWidth; \
         globalThis.__sh = el.scrollHeight; \
         globalThis.__ot = el.offsetTop; \
         globalThis.__ol = el.offsetLeft; \
         globalThis.__op = el.offsetParent; \
         globalThis.__st = el.scrollTop; \
         globalThis.__sl = el.scrollLeft;",
    );
    // TestHost geometry: 0,0,100x50 for every node, no overflow,
    // no offset parent in the test host's simplified model.
    assert_eq!(read_num(&mut tab, "__cw"), 100.0);
    assert_eq!(read_num(&mut tab, "__ch"), 50.0);
    assert_eq!(read_num(&mut tab, "__sw"), 100.0);
    assert_eq!(read_num(&mut tab, "__sh"), 50.0);
    assert_eq!(read_num(&mut tab, "__ot"), 0.0);
    assert_eq!(read_num(&mut tab, "__ol"), 0.0);
    assert!(read_bool(&mut tab, "__op === null"));
    assert_eq!(read_num(&mut tab, "__st"), 0.0);
    assert_eq!(read_num(&mut tab, "__sl"), 0.0);
}

#[test]
fn record102_scroll_setters_clamp_and_read_back() {
    let host = TestHost::from_html(DOC);
    host.metrics_scroll_size.set(Some((300.0, 200.0)));
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(host));
    run(
        &mut tab,
        "const el = document.getElementById('para'); \
         el.scrollTop = 30; \
         globalThis.__a = el.scrollTop; \
         el.scrollTop = 9999; \
         globalThis.__b = el.scrollTop; \
         el.scrollLeft = 250; \
         globalThis.__c = el.scrollLeft; \
         el.scrollTop = -5; \
         globalThis.__d = el.scrollTop; \
         el.scrollTop = NaN; \
         globalThis.__e = el.scrollTop;",
    );
    // Client 100x50, content 300x200: max scroll is (200, 150).
    assert_eq!(read_num(&mut tab, "__a"), 30.0);
    assert_eq!(read_num(&mut tab, "__b"), 150.0);
    assert_eq!(read_num(&mut tab, "__c"), 200.0);
    assert_eq!(read_num(&mut tab, "__d"), 0.0);
    assert_eq!(read_num(&mut tab, "__e"), 0.0);
}

#[test]
fn record102_scroll_to_and_by() {
    let host = TestHost::from_html(DOC);
    host.metrics_scroll_size.set(Some((300.0, 200.0)));
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(host));
    run(
        &mut tab,
        "const el = document.getElementById('para'); \
         el.scrollTo(10, 20); \
         globalThis.__a = el.scrollTop + ',' + el.scrollLeft; \
         el.scrollBy({ top: 5, left: -3 }); \
         globalThis.__b = el.scrollTop + ',' + el.scrollLeft; \
         el.scrollTo({ top: 9999 }); \
         globalThis.__c = el.scrollTop + ',' + el.scrollLeft;",
    );
    assert_eq!(read_str(&mut tab, "__a"), "20,10");
    assert_eq!(read_str(&mut tab, "__b"), "25,7");
    assert_eq!(read_str(&mut tab, "__c"), "150,7");
}

#[test]
fn record102_window_scroll_to_scrolls_the_viewport() {
    let host = TestHost::from_html(DOC);
    host.metrics_scroll_size.set(Some((300.0, 200.0)));
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(host));
    run(
        &mut tab,
        "window.scrollTo(40, 60); \
         globalThis.__a = document.documentElement.scrollTop + ',' + document.documentElement.scrollLeft;",
    );
    // The document element reads the recorded viewport scroll.
    assert_eq!(read_str(&mut tab, "__a"), "60,40");
}

#[test]
fn record102_scroll_into_view_is_a_noop_when_visible() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const el = document.getElementById('para'); \
         el.scrollIntoView(); \
         el.scrollIntoView({ block: 'center' }); \
         el.scrollIntoView({ block: 'end', inline: 'end' }); \
         globalThis.__ok = el.scrollTop === 0;",
    );
    assert!(read_bool(&mut tab, "__ok"));
}

#[test]
fn record102_inner_text_is_the_rendered_text() {
    let host = TestHost::from_html(
        r#"<!doctype html><html><head><title>t</title></head><body><div id="app"><p id="para">Hello   world</p><script>var x = 1;</script><br><span>tail</span></div></body></html>"#,
    );
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(host));
    run(
        &mut tab,
        "globalThis.__t = document.getElementById('app').innerText; \
         globalThis.__c = document.getElementById('app').textContent;",
    );
    assert_eq!(read_str(&mut tab, "__t"), "Hello world\ntail");
    // textContent keeps the script and the raw whitespace.
    assert!(read_str(&mut tab, "__c").contains("var x = 1;"));
}

#[test]
fn record102_inner_text_skips_display_none() {
    let mut host = TestHost::from_html(DOC);
    // Find #para's key by walking the test host's Dom.
    let mut stack = vec![host.dom.root().unwrap()];
    let mut para_key = None;
    while let Some(id) = stack.pop() {
        let node = host.dom.get(id).unwrap();
        if node.attrs.iter().any(|(k, v)| k == "id" && v == "para") {
            para_key = Some(id);
            break;
        }
        stack.extend(node.children.iter().copied());
    }
    let key = para_key.expect("para in DOC");
    host.computed_styles
        .insert(key, vec![("display".to_string(), "none".to_string())]);
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(host));
    run(
        &mut tab,
        "globalThis.__t = document.getElementById('app').innerText;",
    );
    assert_eq!(read_str(&mut tab, "__t"), "Click");
}

/// Record 116: a `<select>`'s `innerText` is the text of its
/// selected option only — not every option concatenated (the
/// record-102 gap). The default selection is the first
/// option; a `selected` attribute picks another; changing
/// `selectedIndex` moves it live; an empty `<select>` reads
/// empty.
#[test]
fn record116_select_inner_text_is_the_selected_option() {
    let host = TestHost::from_html(
        r#"<!doctype html><html><head><title>t</title></head><body><select id="s"><option>Apple</option><option selected>Banana</option><option>Cherry</option></select><select id="t"><option>One</option><option>Two</option></select><select id="e"></select></body></html>"#,
    );
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(host));
    run(
        &mut tab,
        "globalThis.__s = document.getElementById('s').innerText; \
         globalThis.__t = document.getElementById('t').innerText; \
         globalThis.__e = document.getElementById('e').innerText;",
    );
    assert_eq!(read_str(&mut tab, "__s"), "Banana");
    assert_eq!(read_str(&mut tab, "__t"), "One");
    assert_eq!(read_str(&mut tab, "__e"), "");
    // Moving the selection moves the text with it.
    run(
        &mut tab,
        "document.getElementById('s').selectedIndex = 2; \
         globalThis.__s2 = document.getElementById('s').innerText;",
    );
    assert_eq!(read_str(&mut tab, "__s2"), "Cherry");
}

#[test]
fn record102_navigator_on_line_is_true() {
    let mut tab = test_tab();
    run(&mut tab, "globalThis.__on = navigator.onLine;");
    assert!(read_bool(&mut tab, "__on"));
}

#[test]
fn record102_blob_parts_size_type_and_slice() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const b = new Blob(['hello', ' ', 'world'], { type: 'TEXT/PLAIN; charset=utf-8' }); \
         globalThis.__size = b.size; \
         globalThis.__type = b.type; \
         const s = b.slice(6, 11); \
         globalThis.__ssize = s.size; \
         globalThis.__stype = s.type; \
         const e = b.slice(-5); \
         globalThis.__esize = e.size; \
         const bad = new Blob(['x'], { type: 'not a mime' }); \
         globalThis.__badtype = bad.type; \
         const nl = new Blob(['a\\nb'], { endings: 'native' }); \
         globalThis.__nlsize = nl.size;",
    );
    assert_eq!(read_num(&mut tab, "__size"), 11.0);
    assert_eq!(read_str(&mut tab, "__type"), "text/plain; charset=utf-8");
    assert_eq!(read_num(&mut tab, "__ssize"), 5.0);
    assert_eq!(read_str(&mut tab, "__stype"), "");
    assert_eq!(read_num(&mut tab, "__esize"), 5.0);
    assert_eq!(read_str(&mut tab, "__badtype"), "");
    assert_eq!(read_num(&mut tab, "__nlsize"), 4.0);
}

#[test]
fn record102_blob_text_and_array_buffer() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const b = new Blob(['hello']); \
         b.text().then((t) => { globalThis.__t = t; }); \
         b.arrayBuffer().then((ab) => { globalThis.__n = ab.byteLength; globalThis.__b0 = new Uint8Array(ab)[0]; }); \
         b.bytes().then((u8) => { globalThis.__u = u8.length + ',' + u8[0]; });",
    );
    assert_eq!(read_str(&mut tab, "__t"), "hello");
    assert_eq!(read_num(&mut tab, "__n"), 5.0);
    assert_eq!(read_num(&mut tab, "__b0"), 104.0);
    assert_eq!(read_str(&mut tab, "__u"), "5,104");
}

#[test]
fn record102_create_object_url_round_trips() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const b = new Blob(['x'], { type: 'text/plain' }); \
         const u = URL.createObjectURL(b); \
         globalThis.__u = u; \
         globalThis.__starts = u.startsWith('blob:https://example.com/'); \
         URL.revokeObjectURL(u); \
         globalThis.__ok = true;",
    );
    assert!(read_bool(&mut tab, "__starts"));
    assert!(read_bool(&mut tab, "__ok"));
}

#[test]
fn record102_structured_clone_deep_copies() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const src = { a: [1, { b: 2 }], d: new Date(0), m: new Map([['k', 'v']]), s: new Set([7]) }; \
         src.self = src; \
         const c = structuredClone(src); \
         globalThis.__deep = c.a[1].b === 2 && c.a !== src.a && c.d.getTime() === 0 && c.d !== src.d && c.m.get('k') === 'v' && c.s.has(7) && c.self === c; \
         let threw = false; \
         try { structuredClone(() => 1); } catch (e) { threw = e.name === 'DataCloneError'; } \
         globalThis.__fn = threw; \
         let threwNode = false; \
         try { structuredClone(document.body); } catch (e) { threwNode = e.name === 'DataCloneError'; } \
         globalThis.__node = threwNode;",
    );
    assert!(read_bool(&mut tab, "__deep"));
    assert!(read_bool(&mut tab, "__fn"));
    assert!(read_bool(&mut tab, "__node"));
}

#[test]
fn record102_post_message_arrives_async_with_origin() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__got = null; \
         globalThis.__origin = null; \
         window.addEventListener('message', (ev) => { globalThis.__got = ev.data; globalThis.__origin = ev.origin; }); \
         window.postMessage({ hello: 'world' }, '*'); \
         globalThis.__sync = globalThis.__got;",
    );
    // Not delivered synchronously...
    assert!(read_bool(&mut tab, "__sync === null"));
    // ...but after the loop runs to idle it arrives, cloned.
    assert_eq!(read_str(&mut tab, "__got.hello"), "world");
    assert_eq!(read_str(&mut tab, "__origin"), "https://example.com");
}

#[test]
fn record102_post_message_wrong_origin_is_dropped() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__n = 0; \
         window.addEventListener('message', () => { globalThis.__n++; }); \
         window.postMessage('hi', 'https://other.example/'); \
         window.postMessage('hi', 'https://example.com');",
    );
    assert_eq!(read_num(&mut tab, "__n"), 1.0);
}

#[test]
fn record102_post_message_fires_onmessage() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__got = null; \
         window.onmessage = (ev) => { globalThis.__got = ev.data; }; \
         window.postMessage('ping', '*');",
    );
    assert_eq!(read_str(&mut tab, "__got"), "ping");
}

// ---------------------------------------------------------------- MutationObserver (Stage 8 Rec 7)

#[test]
fn mutation_observer_records_in_order_one_callback_per_turn() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__calls = 0; globalThis.__recs = []; \
         const app = document.getElementById('app'); \
         const obs = new MutationObserver((recs) => { \
           globalThis.__calls++; \
           globalThis.__recs = recs; \
         }); \
         obs.observe(app, { childList: true, attributes: true, characterData: true, \
           subtree: true, attributeOldValue: true, characterDataOldValue: true }); \
         const p = document.createElement('p'); \
         app.appendChild(p); \
         app.setAttribute('class', 'changed'); \
         const para = document.getElementById('para'); \
         para.childNodes[0].data = 'Bye'; \
         globalThis.__sync_calls = globalThis.__calls;",
    );
    // Nothing delivered synchronously, inside the script.
    assert_eq!(read_num(&mut tab, "__sync_calls"), 0.0);
    // One compound callback for the whole turn, with all three
    // record kinds in mutation order.
    assert_eq!(read_num(&mut tab, "__calls"), 1.0);
    assert_eq!(read_num(&mut tab, "__recs.length"), 3.0);
    assert_eq!(
        read_str(&mut tab, "__recs.map(r => r.type).join(',')"),
        "childList,attributes,characterData"
    );
    assert!(read_bool(&mut tab, "__recs[0].target === app"));
    assert_eq!(read_num(&mut tab, "__recs[0].addedNodes.length"), 1.0);
    assert!(read_bool(&mut tab, "__recs[0].addedNodes[0] === p"));
    assert_eq!(read_str(&mut tab, "__recs[1].attributeName"), "class");
    assert_eq!(read_str(&mut tab, "__recs[1].oldValue"), "root");
    assert!(read_bool(
        &mut tab,
        "__recs[2].target === para.childNodes[0]"
    ));
    assert_eq!(read_str(&mut tab, "__recs[2].oldValue"), "Hello");
    assert_eq!(read_str(&mut tab, "para.textContent"), "Bye");
}

#[test]
fn mutation_observer_take_records_drains_and_disconnect_stops_delivery() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__calls = 0; \
         const app = document.getElementById('app'); \
         const obs = new MutationObserver(() => { globalThis.__calls++; }); \
         obs.observe(app, { childList: true }); \
         app.appendChild(document.createElement('span')); \
         globalThis.__taken = obs.takeRecords(); \
         globalThis.__taken_n = __taken.length;",
    );
    // takeRecords drained the queue synchronously: the callback
    // never fires for those records.
    assert_eq!(read_num(&mut tab, "__taken_n"), 1.0);
    assert_eq!(read_num(&mut tab, "__calls"), 0.0);
    run(
        &mut tab,
        "obs.disconnect(); \
         app.appendChild(document.createElement('em')); \
         globalThis.__after_disconnect_taken = obs.takeRecords().length;",
    );
    assert_eq!(read_num(&mut tab, "__calls"), 0.0);
    assert_eq!(read_num(&mut tab, "__after_disconnect_taken"), 0.0);
}

#[test]
fn mutation_observer_attribute_filter_and_options_validation() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const app = document.getElementById('app'); \
         globalThis.__seen = []; \
         const obs = new MutationObserver((recs) => { globalThis.__seen = recs; }); \
         obs.observe(app, { attributes: true, attributeFilter: ['id'] }); \
         app.setAttribute('class', 'nope'); \
         app.setAttribute('id', 'yes'); \
         let err = ''; \
         try { obs.observe(app, {}); } catch (e) { err = e.name; } \
         globalThis.__err = err;",
    );
    // Only the `id` change was recorded.
    assert_eq!(read_num(&mut tab, "__seen.length"), 1.0);
    assert_eq!(read_str(&mut tab, "__seen[0].attributeName"), "id");
    // Observing with no observation type throws TypeError.
    assert_eq!(read_str(&mut tab, "__err"), "TypeError");
}

// ---------------------------------------------------------------- ResizeObserver (Stage 8 Rec 8)

#[test]
fn resize_observer_fires_initial_entry_then_stays_quiet() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__entries = []; \
         const ro = new ResizeObserver((entries) => { \
           for (const e of entries) globalThis.__entries.push(e); \
         }); \
         ro.observe(document.getElementById('app')); \
         globalThis.__sync = globalThis.__entries.length;",
    );
    // No delivery until the rendering step runs.
    assert_eq!(read_num(&mut tab, "__sync"), 0.0);
    let outcome = tab.run_resize_observers();
    assert!(outcome.delivered);
    assert!(!outcome.loop_error);
    assert_eq!(read_num(&mut tab, "__entries.length"), 1.0);
    assert!(read_bool(
        &mut tab,
        "__entries[0].target === document.getElementById('app')"
    ));
    // TestHost geometry: 100×50 for every node.
    assert_eq!(
        read_num(&mut tab, "__entries[0].borderBoxSize[0].inlineSize"),
        100.0
    );
    assert_eq!(
        read_num(&mut tab, "__entries[0].borderBoxSize[0].blockSize"),
        50.0
    );
    assert_eq!(
        read_num(&mut tab, "__entries[0].contentBoxSize[0].inlineSize"),
        100.0
    );
    assert_eq!(read_num(&mut tab, "__entries[0].contentRect.width"), 100.0);
    assert_eq!(read_num(&mut tab, "__entries[0].contentRect.height"), 50.0);
    // A second step with unchanged sizes delivers nothing.
    let outcome2 = tab.run_resize_observers();
    assert!(!outcome2.delivered);
    assert_eq!(read_num(&mut tab, "__entries.length"), 1.0);
}

#[test]
fn resize_observer_unobserve_disconnect_and_bad_options() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__n = 0; \
         const ro = new ResizeObserver(() => { globalThis.__n++; }); \
         const app = document.getElementById('app'); \
         const btn = document.getElementById('btn'); \
         ro.observe(app); \
         ro.observe(btn); \
         ro.unobserve(btn); \
         let box_err = ''; \
         try { ro.observe(app, { box: 'bogus' }); } catch (e) { box_err = e.name; } \
         let el_err = ''; \
         try { ro.observe(document.createTextNode('x')); } catch (e) { el_err = e.name; } \
         globalThis.__box_err = box_err; \
         globalThis.__el_err = el_err;",
    );
    assert_eq!(read_str(&mut tab, "__box_err"), "TypeError");
    assert_eq!(read_str(&mut tab, "__el_err"), "TypeError");
    let outcome = tab.run_resize_observers();
    assert!(outcome.delivered);
    assert_eq!(read_num(&mut tab, "__n"), 1.0, "only app observed");
    run(&mut tab, "ro.disconnect();");
    let outcome2 = tab.run_resize_observers();
    assert!(!outcome2.delivered);
    assert_eq!(read_num(&mut tab, "__n"), 1.0);
}

#[test]
fn resize_observer_loop_error_when_sizes_keep_changing() {
    // A host whose geometry grows on every read: the callback can
    // never settle, so the step must stop with the resize-loop
    // error instead of looping forever.
    let host = TestHost::from_html(DOC);
    host.geometry_growth.set(10.0);
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(host));
    run(
        &mut tab,
        "globalThis.__n = 0; \
         const ro = new ResizeObserver(() => { globalThis.__n++; }); \
         ro.observe(document.getElementById('app'));",
    );
    let outcome = tab.run_resize_observers();
    assert!(outcome.loop_error, "expected the resize-loop error");
    assert_eq!(outcome.rounds, 5);
    assert_eq!(read_num(&mut tab, "__n"), 5.0, "one callback per round");
    assert!(
        tab.script_errors()
            .iter()
            .any(|e| e.contains("ResizeObserver loop completed")),
        "loop error recorded: {:?}",
        tab.script_errors()
    );
}

// ---------------------------------------------------------------- IntersectionObserver (Stage 8 Rec 10)

/// Geometry for one observed target, as the worker step would
/// measure it: a 100×50 target fully inside a 1024×768 viewport root.
fn full_geometry() -> ComputedIntersection {
    ComputedIntersection {
        target_rect: [0.0, 0.0, 100.0, 50.0],
        root_bounds: [0.0, 0.0, 1024.0, 768.0],
        intersection_rect: [0.0, 0.0, 100.0, 50.0],
        ratio: 1.0,
        is_intersecting: true,
    }
}

#[test]
fn intersection_observer_fires_initial_entry_after_paint_then_stays_quiet() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__entries = []; \
         const io = new IntersectionObserver((entries) => { \
           for (const e of entries) globalThis.__entries.push(e); \
         }); \
         io.observe(document.getElementById('app')); \
         globalThis.__sync = globalThis.__entries.length;",
    );
    // No delivery until the rendering step runs.
    assert_eq!(read_num(&mut tab, "__sync"), 0.0);
    let targets = tab.intersection_observation_targets();
    assert_eq!(targets.len(), 1);
    let (id, target, root, _) = targets[0];
    assert!(root.is_none(), "no root option means the viewport");
    let mut geometry = HashMap::new();
    geometry.insert((id, target), full_geometry());
    tab.run_intersection_observers_with_geometry(&geometry, 42.0, (0.0, 0.0));
    // Still nothing delivered: the callback is a queued task, after
    // paint — it must not run inline in the step.
    assert_eq!(read_num(&mut tab, "__entries.length"), 0.0);
    // Drive the loop: the queued task runs.
    tab.run_until_idle().unwrap();
    assert_eq!(read_num(&mut tab, "__entries.length"), 1.0);
    assert!(read_bool(
        &mut tab,
        "__entries[0].target === document.getElementById('app')"
    ));
    assert_eq!(read_num(&mut tab, "__entries[0].intersectionRatio"), 1.0);
    assert!(read_bool(&mut tab, "__entries[0].isIntersecting"));
    // `time` is the computation timestamp, not the delivery time.
    assert_eq!(read_num(&mut tab, "__entries[0].time"), 42.0);
    assert_eq!(
        read_num(&mut tab, "__entries[0].boundingClientRect.width"),
        100.0
    );
    assert_eq!(
        read_num(&mut tab, "__entries[0].boundingClientRect.height"),
        50.0
    );
    assert_eq!(read_num(&mut tab, "__entries[0].rootBounds.width"), 1024.0);
    assert_eq!(
        read_num(&mut tab, "__entries[0].intersectionRect.width"),
        100.0
    );
    // A second step with unchanged geometry delivers nothing.
    tab.run_intersection_observers_with_geometry(&geometry, 58.0, (0.0, 0.0));
    tab.run_until_idle().unwrap();
    assert_eq!(read_num(&mut tab, "__entries.length"), 1.0);
}

#[test]
fn intersection_observer_options_validation_take_records_and_threshold() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__entries = []; \
         const app = document.getElementById('app'); \
         let range_err = ''; \
         try { new IntersectionObserver(() => {}, { threshold: 1.5 }); } catch (e) { range_err = e.name; } \
         let margin_err = ''; \
         try { new IntersectionObserver(() => {}, { rootMargin: '10em' }); } catch (e) { margin_err = e.name; } \
         let el_err = ''; \
         try { new IntersectionObserver(() => {}).observe(document.createTextNode('x')); } catch (e) { el_err = e.name; } \
         globalThis.__range_err = range_err; \
         globalThis.__margin_err = margin_err; \
         globalThis.__el_err = el_err; \
         const io = new IntersectionObserver((entries) => { \
           for (const e of entries) globalThis.__entries.push(e); \
         }, { threshold: [0.5] }); \
         io.observe(app);",
    );
    assert_eq!(read_str(&mut tab, "__range_err"), "RangeError");
    assert_eq!(read_str(&mut tab, "__margin_err"), "TypeError");
    assert_eq!(read_str(&mut tab, "__el_err"), "TypeError");
    let targets = tab.intersection_observation_targets();
    assert_eq!(targets.len(), 1, "only the valid observe() registered");
    let (id, target, _, _) = targets[0];
    // Out of view: the initial entry fires (ratio 0, not intersecting).
    let mut out_of_view = full_geometry();
    out_of_view.intersection_rect = [0.0, 0.0, 0.0, 0.0];
    out_of_view.ratio = 0.0;
    out_of_view.is_intersecting = false;
    let mut geometry = HashMap::new();
    geometry.insert((id, target), out_of_view);
    tab.run_intersection_observers_with_geometry(&geometry, 0.0, (0.0, 0.0));
    // takeRecords() returns the pending entry before the task runs,
    // and the task then has nothing left to deliver. Read through
    // `eval_value` (which drains microtasks but never runs tasks):
    // a `run()` here would drive the loop and the delivery task —
    // DomManipulation outranks Script — would deliver first.
    assert_eq!(
        read_num(&mut tab, "(globalThis.__taken = io.takeRecords()).length"),
        1.0
    );
    assert_eq!(read_num(&mut tab, "__taken[0].intersectionRatio"), 0.0);
    assert!(!read_bool(&mut tab, "__taken[0].isIntersecting"));
    tab.run_until_idle().unwrap();
    assert_eq!(
        read_num(&mut tab, "__entries.length"),
        0.0,
        "taken, not delivered"
    );
    // 25% visible: isIntersecting flips, so an entry fires even
    // though threshold 0.5 was not crossed.
    let mut quarter = full_geometry();
    quarter.intersection_rect = [0.0, 0.0, 100.0, 12.5];
    quarter.ratio = 0.25;
    geometry.insert((id, target), quarter);
    tab.run_intersection_observers_with_geometry(&geometry, 16.0, (0.0, 0.0));
    tab.run_until_idle().unwrap();
    assert_eq!(read_num(&mut tab, "__entries.length"), 1.0);
    assert_eq!(read_num(&mut tab, "__entries[0].intersectionRatio"), 0.25);
    // 40%: same band, still intersecting — quiet.
    let mut forty = full_geometry();
    forty.intersection_rect = [0.0, 0.0, 100.0, 20.0];
    forty.ratio = 0.4;
    geometry.insert((id, target), forty);
    tab.run_intersection_observers_with_geometry(&geometry, 32.0, (0.0, 0.0));
    tab.run_until_idle().unwrap();
    assert_eq!(read_num(&mut tab, "__entries.length"), 1.0);
    // 60%: crosses 0.5 upward — fires.
    let mut sixty = full_geometry();
    sixty.intersection_rect = [0.0, 0.0, 100.0, 30.0];
    sixty.ratio = 0.6;
    geometry.insert((id, target), sixty);
    tab.run_intersection_observers_with_geometry(&geometry, 48.0, (0.0, 0.0));
    tab.run_until_idle().unwrap();
    assert_eq!(read_num(&mut tab, "__entries.length"), 2.0);
    assert_eq!(read_num(&mut tab, "__entries[1].intersectionRatio"), 0.6);
}

// Stage 16 Phase 1, Rec 10: entry rects are viewport-relative
// after scrolling, and the constructor's threshold is the one
// that gates entries.
#[test]
fn intersection_observer_rects_are_viewport_relative_after_scroll() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__entries = []; \
         const io = new IntersectionObserver((entries) => { \
           for (const e of entries) globalThis.__entries.push(e); \
         }, { threshold: [0.5] }); \
         io.observe(document.getElementById('app'));",
    );
    let targets = tab.intersection_observation_targets();
    assert_eq!(targets.len(), 1);
    let (id, target, _, _) = targets[0];
    // Page coordinates, as the layout actor measures them: the
    // target sits at y=200..250 on the page; the viewport is
    // scrolled 100px down, so its viewport-relative rect is
    // y=100..150 and the root bounds start at y=0.
    let mut geo = full_geometry();
    geo.target_rect = [0.0, 200.0, 100.0, 50.0];
    geo.root_bounds = [0.0, 100.0, 1024.0, 768.0];
    geo.intersection_rect = [0.0, 200.0, 100.0, 50.0];
    geo.ratio = 1.0;
    let mut geometry = HashMap::new();
    geometry.insert((id, target), geo);
    tab.run_intersection_observers_with_geometry(&geometry, 0.0, (0.0, 100.0));
    tab.run_until_idle().unwrap();
    assert_eq!(read_num(&mut tab, "__entries.length"), 1.0);
    assert_eq!(
        read_num(&mut tab, "__entries[0].boundingClientRect.y"),
        100.0,
        "page y=200 minus 100px of scroll"
    );
    assert_eq!(
        read_num(&mut tab, "__entries[0].boundingClientRect.top"),
        100.0
    );
    assert_eq!(read_num(&mut tab, "__entries[0].rootBounds.y"), 0.0);
    assert_eq!(read_num(&mut tab, "__entries[0].rootBounds.top"), 0.0);
    assert_eq!(read_num(&mut tab, "__entries[0].intersectionRect.y"), 100.0);
    // A within-band move (1.0 -> 0.75, still above the 0.5
    // threshold) delivers nothing.
    let mut seventy_five = geo;
    seventy_five.intersection_rect = [0.0, 200.0, 100.0, 37.5];
    seventy_five.ratio = 0.75;
    geometry.insert((id, target), seventy_five);
    tab.run_intersection_observers_with_geometry(&geometry, 16.0, (0.0, 100.0));
    tab.run_until_idle().unwrap();
    assert_eq!(read_num(&mut tab, "__entries.length"), 1.0);
}

// Stage 16 Phase 1, Rec 10: `disconnect()` / `unobserve()` drop
// already-queued pending entries — a disconnected observer never
// delivers a stale entry.
#[test]
fn intersection_observer_disconnect_and_unobserve_drop_pending_entries() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__entries = []; \
         const io = new IntersectionObserver((entries) => { \
           for (const e of entries) globalThis.__entries.push(e); \
         }); \
         const io2 = new IntersectionObserver((entries) => { \
           for (const e of entries) globalThis.__entries.push(e); \
         }); \
         io.observe(document.getElementById('app')); \
         io2.observe(document.getElementById('app'));",
    );
    let targets = tab.intersection_observation_targets();
    assert_eq!(targets.len(), 2);
    let mut geometry = HashMap::new();
    for (id, target, _, _) in &targets {
        geometry.insert((*id, *target), full_geometry());
    }
    // Both observers gather an initial entry…
    tab.run_intersection_observers_with_geometry(&geometry, 0.0, (0.0, 0.0));
    // …then one disconnects and the other unobserves, before the
    // delivery task runs. `eval_value` evaluates synchronously
    // (it never runs tasks), so the disconnect lands first — a
    // `run()` here would drive the loop and the queued delivery
    // task (DomManipulation) would outrank the Script task.
    tab.eval_value("(io.disconnect(), io2.unobserve(document.getElementById('app')), 0)")
        .unwrap();
    tab.run_until_idle().unwrap();
    assert_eq!(
        read_num(&mut tab, "__entries.length"),
        0.0,
        "no entry may be delivered after disconnect/unobserve"
    );
    // takeRecords() agrees: the pending entries are gone too.
    assert_eq!(read_num(&mut tab, "io.takeRecords().length"), 0.0);
}

// ---------------------------------------------------------------- Stage 16 Phase 1, Rec 7

#[test]
fn user_activation_and_autoplay_policy() {
    use crate::activation::AutoplayDecision;
    let mut tab = test_tab();
    // Fresh tab: no activation of either kind.
    assert!(!read_bool(&mut tab, "navigator.userActivation.isActive"));
    assert!(!read_bool(
        &mut tab,
        "navigator.userActivation.hasBeenActive"
    ));
    assert!(!tab.user_activation_is_active());
    assert!(!tab.user_activation_has_been_active());
    // No activation: unmuted autoplay is muted-only; muted plays.
    assert_eq!(tab.autoplay_decision(false), AutoplayDecision::MutedOnly);
    assert_eq!(tab.autoplay_decision(true), AutoplayDecision::Allow);
    // A trusted gesture (what the renderer records from a
    // pointerdown / keydown `InputEvent`): both flags go live
    // and sound is unlocked.
    tab.note_user_activation();
    assert!(read_bool(&mut tab, "navigator.userActivation.isActive"));
    assert!(read_bool(
        &mut tab,
        "navigator.userActivation.hasBeenActive"
    ));
    assert!(tab.user_activation_is_active());
    assert!(tab.user_activation_has_been_active());
    assert_eq!(tab.autoplay_decision(false), AutoplayDecision::Allow);
    // Navigation clears transient but keeps sticky (so sound
    // stays unlocked after a same-tab navigation).
    tab.navigate().unwrap();
    assert!(!read_bool(&mut tab, "navigator.userActivation.isActive"));
    assert!(read_bool(
        &mut tab,
        "navigator.userActivation.hasBeenActive"
    ));
    assert_eq!(tab.autoplay_decision(false), AutoplayDecision::Allow);
}

// ---------------------------------------------------------------- Stage 12 Rec 7: binding batch

/// A backend that never answers (for abort tests): records the
/// request and the ids `cancel_fetch` was called for, and sends
/// no completion.
struct NeverBackend {
    requests: Arc<Mutex<Vec<FetchRequest>>>,
    cancelled: Arc<Mutex<Vec<u64>>>,
}

impl FetchBackend for NeverBackend {
    fn start_fetch(&self, request: FetchRequest, _done: mpsc::Sender<FetchCompletion>) {
        self.requests.lock().unwrap().push(request);
    }

    fn cancel_fetch(&self, id: u64) {
        self.cancelled.lock().unwrap().push(id);
    }
}

/// A backend that answers late (for the late-completion test):
/// spawns a thread that sends the canned response after 50 ms.
struct LateBackend {
    response: FetchResponse,
}

impl FetchBackend for LateBackend {
    fn start_fetch(&self, request: FetchRequest, done: mpsc::Sender<FetchCompletion>) {
        let id = request.id;
        let response = self.response.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            let _ = done.send(FetchCompletion {
                id,
                result: Ok(response),
            });
        });
    }
}

#[test]
fn location_parts_and_assign_records_navigation() {
    let log = Arc::new(Mutex::new(TestHostLog::default()));
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(TestHost::from_html_with_log(
        DOC,
        Arc::clone(&log),
    )));
    run(
        &mut tab,
        "globalThis.__r = [location.href, location.protocol, location.host, location.hostname, location.port, location.pathname, location.search, location.hash, location.origin, String(location)].join('|'); \
         location.assign('/page?q=1#frag'); \
         location.replace('/other'); \
         location.reload();",
    );
    assert_eq!(
        read_str(&mut tab, "__r"),
        "https://example.com/|https:|example.com|example.com||/| | |https://example.com|https://example.com/"
            .replace("| | |", "|||")
    );
    assert_eq!(
        log.lock().unwrap().navigation_requests,
        vec![
            ("https://example.com/page?q=1#frag".to_string(), false),
            ("https://example.com/other".to_string(), true),
            ("https://example.com/".to_string(), false),
        ]
    );
}

#[test]
fn url_and_search_params() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const u = new URL('https://example.com:8080/a/b?x=1&x=2#frag'); \
         globalThis.__r = [u.href, u.origin, u.protocol, u.host, u.hostname, u.port, u.pathname, u.search, u.hash].join('|'); \
         globalThis.__p = [u.searchParams.get('x'), u.searchParams.getAll('x').join(','), u.searchParams.has('y')].join('|'); \
         u.searchParams.set('x', '9'); u.searchParams.append('y', 'z'); u.searchParams.delete('x'); \
         globalThis.__p2 = [u.search, u.searchParams.toString()].join('|'); \
         const u2 = new URL('/rel', 'https://example.com/base/'); \
         globalThis.__rel = u2.href; \
         const sp = new URLSearchParams('a=1&b=2'); \
         sp.set('b', '3'); \
         globalThis.__sp = sp.toString(); \
         let threw = ''; try { new URL('::not a url::'); } catch (e) { threw = e.name; } \
         globalThis.__threw = threw;",
    );
    assert_eq!(
        read_str(&mut tab, "__r"),
        "https://example.com:8080/a/b?x=1&x=2#frag|https://example.com:8080|https:|example.com:8080|example.com|8080|/a/b|?x=1&x=2|#frag"
    );
    assert_eq!(read_str(&mut tab, "__p"), "1|1,2|false");
    assert_eq!(read_str(&mut tab, "__p2"), "?y=z|y=z");
    assert_eq!(read_str(&mut tab, "__rel"), "https://example.com/rel");
    assert_eq!(read_str(&mut tab, "__sp"), "a=1&b=3");
    assert_eq!(read_str(&mut tab, "__threw"), "TypeError");
}

#[test]
fn dataset_live_read_write() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const app = document.getElementById('app'); \
         app.dataset.fooBar = 'baz'; \
         globalThis.__r = [app.getAttribute('data-foo-bar'), app.dataset.fooBar].join('|'); \
         app.setAttribute('data-user-name', 'Jo'); \
         globalThis.__r2 = app.dataset.userName; \
         delete app.dataset.fooBar; \
         globalThis.__keys = Object.keys(app.dataset).join(','); \
         globalThis.__r3 = app.hasAttribute('data-foo-bar');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "baz|baz");
    assert_eq!(read_str(&mut tab, "__r2"), "Jo");
    assert_eq!(read_str(&mut tab, "__keys"), "userName");
    assert!(!read_bool(&mut tab, "__r3"));
}

#[test]
fn clone_node_deep_and_shallow() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const app = document.getElementById('app'); \
         const deep = app.cloneNode(true); \
         const shallow = app.cloneNode(false); \
         globalThis.__r = [deep.tagName, deep.childNodes.length, deep.className, deep.textContent, deep.parentNode].join('|'); \
         globalThis.__s = [shallow.tagName, shallow.childNodes.length, shallow.className].join('|');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "DIV|2|root|HelloClick|");
    assert_eq!(read_str(&mut tab, "__s"), "DIV|0|root");
}

#[test]
fn closest_and_matches() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const para = document.getElementById('para'); \
         globalThis.__r = [para.matches('p'), para.matches('.root'), para.matches('#para')].join(','); \
         globalThis.__c = [para.closest('div') === document.getElementById('app'), para.closest('#app') === document.getElementById('app'), para.closest('ul')].join(',');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "true,false,true");
    assert_eq!(read_str(&mut tab, "__c"), "true,true,");
}

#[test]
fn get_elements_by_tag_class_name() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const input = document.createElement('input'); \
         input.setAttribute('name', 'q'); \
         document.body.appendChild(input); \
         globalThis.__r = [document.getElementsByTagName('li').length, document.getElementsByClassName('item').length, document.getElementsByName('q').length, document.getElementById('list').getElementsByTagName('li').length, document.getElementById('list').getElementsByClassName('item').length].join(',');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "3,3,1,3,3");
}

#[test]
fn image_constructor_and_document_images() {
    let log = Arc::new(Mutex::new(TestHostLog::default()));
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(TestHost::from_html_with_log(
        DOC,
        Arc::clone(&log),
    )));
    run(
        &mut tab,
        "const img = new Image(640, 480); \
         img.src = 'https://example.com/pic.png'; \
         globalThis.__r = [img.tagName, img.width, img.height, img.complete, img.src, img instanceof Image].join('|'); \
         const docImg = document.createElement('img'); \
         docImg.setAttribute('src', '/a.png'); \
         document.body.appendChild(docImg); \
         globalThis.__n = document.images.length; \
         globalThis.__t = document.images[0].tagName;",
    );
    assert_eq!(
        read_str(&mut tab, "__r"),
        "IMG|640|480|false|https://example.com/pic.png|true"
    );
    assert_eq!(read_num(&mut tab, "__n"), 1.0);
    assert_eq!(read_str(&mut tab, "__t"), "IMG");
    assert_eq!(
        log.lock().unwrap().image_requests,
        vec![(
            "https://example.com/pic.png".to_string(),
            "https://example.com/".to_string()
        )]
    );
}

/// Record 106: `document.baseURI` reads the effective base URL,
/// and a relative `img.src` resolves against it — while the
/// image request's origin base stays the document URL.
#[test]
fn record106_document_base_uri_and_image_src_use_effective_base() {
    let log = Arc::new(Mutex::new(TestHostLog::default()));
    let mut host = TestHost::from_html_with_log(DOC, Arc::clone(&log));
    host.document_url = "https://example.com/dir/page.html".to_string();
    host.effective_base_url = Some("https://cdn.example/assets/".to_string());
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(host));
    run(
        &mut tab,
        "globalThis.__base = document.baseURI; \
         const img = new Image(); \
         img.src = 'pic.png'; \
         globalThis.__src = img.src;",
    );
    assert_eq!(read_str(&mut tab, "__base"), "https://cdn.example/assets/");
    assert_eq!(
        read_str(&mut tab, "__src"),
        "https://cdn.example/assets/pic.png"
    );
    assert_eq!(
        log.lock().unwrap().image_requests,
        vec![(
            "https://cdn.example/assets/pic.png".to_string(),
            "https://example.com/dir/page.html".to_string()
        )]
    );
    // Without an effective-base override, baseURI is the
    // document URL.
    let mut tab = test_tab();
    run(&mut tab, "globalThis.__base = document.baseURI;");
    assert_eq!(read_str(&mut tab, "__base"), "https://example.com/");
}

/// Record 119: `loading` reflects the content attribute, and a
/// `src` set on a lazy image does NOT ask the host to fetch —
/// the tab thread's lazy sweep owns it from there. Eager
/// (absent / `eager` / garbage) still requests immediately.
#[test]
fn record119_loading_idl_and_lazy_src_defers_fetch() {
    let log = Arc::new(Mutex::new(TestHostLog::default()));
    let mut host = TestHost::from_html_with_log(DOC, Arc::clone(&log));
    host.document_url = "https://example.com/dir/page.html".to_string();
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(host));
    run(
        &mut tab,
        "const img = new Image(); \
         globalThis.__dflt = img.loading; \
         img.loading = 'lazy'; \
         globalThis.__lazy = img.loading; \
         img.src = 'pic.png'; \
         globalThis.__src = img.src; \
         const img2 = new Image(); \
         img2.src = 'other.png'; \
         globalThis.__eager = img2.loading; \
         const img3 = document.createElement('img'); \
         img3.setAttribute('loading', ' LAZY '); \
         globalThis.__attr = img3.loading; \
         img3.src = 'third.png';",
    );
    // Absent attribute reads as the missing-value default.
    assert_eq!(read_str(&mut tab, "__dflt"), "eager");
    assert_eq!(read_str(&mut tab, "__lazy"), "lazy");
    assert_eq!(
        read_str(&mut tab, "__src"),
        "https://example.com/dir/pic.png"
    );
    assert_eq!(read_str(&mut tab, "__eager"), "eager");
    // The attribute form reflects too (case/whitespace tolerant).
    assert_eq!(read_str(&mut tab, "__attr"), "lazy");
    // Only the eager image asked the host for a fetch; neither
    // lazy URL ever reached request_image.
    assert_eq!(
        log.lock().unwrap().image_requests,
        vec![(
            "https://example.com/dir/other.png".to_string(),
            "https://example.com/dir/page.html".to_string()
        )]
    );
}

/// Record 107: `window.open` records a request on the host and
/// returns a `WindowProxy` at once — `closed` false, with the
/// opener link live on the proxy.
#[test]
fn record107_open_records_request_and_returns_proxy() {
    let log = Arc::new(Mutex::new(TestHostLog::default()));
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(TestHost::from_html_with_log(
        DOC,
        Arc::clone(&log),
    )));
    run(
        &mut tab,
        "globalThis.__w = window.open('https://example.com/next', '_blank'); \
         globalThis.__closed = __w.closed; \
         globalThis.__typeof = typeof __w; \
         globalThis.__has_close = typeof __w.close; \
         globalThis.__has_pm = typeof __w.postMessage;",
    );
    assert!(!read_bool(&mut tab, "__closed"));
    assert_eq!(read_str(&mut tab, "__typeof"), "object");
    assert_eq!(read_str(&mut tab, "__has_close"), "function");
    assert_eq!(read_str(&mut tab, "__has_pm"), "function");
    let requests = log.lock().unwrap().window_opens.clone();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].open_id, 1);
    assert_eq!(requests[0].url, "https://example.com/next");
    assert_eq!(requests[0].target, "_blank");
    assert!(!requests[0].noopener);
    assert!(!requests[0].noreferrer);
}

/// Record 107: `window.open()` with no URL opens `about:blank`,
/// and a relative URL resolves against the document URL.
#[test]
fn record107_open_no_url_opens_about_blank() {
    let log = Arc::new(Mutex::new(TestHostLog::default()));
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(TestHost::from_html_with_log(
        DOC,
        Arc::clone(&log),
    )));
    run(
        &mut tab,
        "window.open(); window.open('/rel'); window.open('https://a.example/x', '');",
    );
    let requests = log.lock().unwrap().window_opens.clone();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0].url, "about:blank");
    assert_eq!(requests[0].target, "");
    assert_eq!(requests[1].url, "https://example.com/rel");
    assert_eq!(requests[2].url, "https://a.example/x");
    assert_eq!(requests[2].target, "");
}

/// Record 107: a `_self` (and `_parent` / `_top`) target
/// navigates this tab instead of opening one — no shell open
/// request — and returns a proxy for this window.
#[test]
fn record107_open_self_navigates_current_tab() {
    let log = Arc::new(Mutex::new(TestHostLog::default()));
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(TestHost::from_html_with_log(
        DOC,
        Arc::clone(&log),
    )));
    run(
        &mut tab,
        "globalThis.__w = window.open('https://example.com/self', '_self'); \
         window.open('https://example.com/parent', '_PARENT'); \
         window.open('https://example.com/top', '_top'); \
         globalThis.__closed = __w.closed;",
    );
    assert!(log.lock().unwrap().window_opens.is_empty());
    assert_eq!(
        log.lock().unwrap().navigation_requests,
        vec![
            ("https://example.com/self".to_string(), false),
            ("https://example.com/parent".to_string(), false),
            ("https://example.com/top".to_string(), false),
        ]
    );
    // No tab id is known in the test realm, so the `_self`
    // proxy addresses this window itself — never closed.
    assert!(!read_bool(&mut tab, "__closed"));
}

/// Record 107: the features string honours `noopener` and
/// `noreferrer` (case-insensitive, `name` or `name=value`
/// forms); size / position features are parsed and ignored.
#[test]
fn record107_open_features_noopener_and_noreferrer() {
    let log = Arc::new(Mutex::new(TestHostLog::default()));
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(TestHost::from_html_with_log(
        DOC,
        Arc::clone(&log),
    )));
    run(
        &mut tab,
        "window.open('https://a.example/1', '_blank', 'width=800,height=600,NoOpener'); \
         window.open('https://a.example/2', '_blank', 'noreferrer=1'); \
         window.open('https://a.example/3', '_blank', 'left=10,top=20');",
    );
    let requests = log.lock().unwrap().window_opens.clone();
    assert_eq!(requests.len(), 3);
    assert!(requests[0].noopener);
    assert!(!requests[0].noreferrer);
    assert!(!requests[1].noopener);
    assert!(requests[1].noreferrer);
    assert!(!requests[2].noopener);
    assert!(!requests[2].noreferrer);
}

/// Record 107: a proxy's `close()` and `postMessage()` queue
/// with the host until the shell answers the open — the drain
/// flushes them once the open resolves.
#[test]
fn record107_open_proxy_close_and_postmessage_queue() {
    let log = Arc::new(Mutex::new(TestHostLog::default()));
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(TestHost::from_html_with_log(
        DOC,
        Arc::clone(&log),
    )));
    run(
        &mut tab,
        "globalThis.__w = window.open('https://a.example/x', '_blank'); \
         __w.postMessage({ hello: 'world' }, 'https://a.example'); \
         __w.close();",
    );
    // Nothing flushed yet — the shell has not answered.
    assert!(log.lock().unwrap().window_closes.is_empty());
    assert!(log.lock().unwrap().cross_tab_messages.is_empty());
    // The shell answers: open 1 is tab 7. The queued close and
    // message flush into the log on resolve.
    let host = tab.dom_host().unwrap();
    host.borrow_mut().resolve_window_open(1, 7);
    assert_eq!(log.lock().unwrap().window_closes, vec![Some(7)]);
    let messages = log.lock().unwrap().cross_tab_messages.clone();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].0, 7);
    assert_eq!(messages[0].1, "{\"hello\":\"world\"}");
    assert_eq!(messages[0].2, "https://a.example");
    assert_eq!(messages[0].3, "https://example.com");
}

/// Record 107: a proxy reads `closed` live — false while the
/// open is pending and after it resolves, true once the shell
/// reports that tab closed.
#[test]
fn record107_open_proxy_closed_after_resolve_and_tab_close() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__w = window.open('https://a.example/x', '_blank'); \
         globalThis.__c0 = __w.closed;",
    );
    assert!(!read_bool(&mut tab, "__c0"));
    let host = tab.dom_host().unwrap();
    host.borrow_mut().resolve_window_open(1, 7);
    run(&mut tab, "globalThis.__c1 = __w.closed;");
    assert!(!read_bool(&mut tab, "__c1"));
    host.borrow_mut().mark_tab_closed(7);
    run(&mut tab, "globalThis.__c2 = __w.closed;");
    assert!(read_bool(&mut tab, "__c2"));
}

/// Record 107: `window.opener` is `null` on a user-opened tab,
/// and a live `WindowProxy` for the opener tab once the shell
/// sets it (`SetOpener`); a `noopener` open sets no opener.
#[test]
fn record107_window_opener_null_then_proxy() {
    let mut tab = test_tab();
    run(&mut tab, "globalThis.__o0 = window.opener;");
    assert_eq!(read_str(&mut tab, "String(__o0)"), "null");
    let host = tab.dom_host().unwrap();
    host.borrow_mut().set_opener(Some(42), false);
    run(
        &mut tab,
        "globalThis.__o1 = window.opener; \
         globalThis.__closed = __o1.closed; \
         globalThis.__typeof = typeof __o1;",
    );
    assert_eq!(read_str(&mut tab, "__typeof"), "object");
    assert!(!read_bool(&mut tab, "__closed"));
    // The opener proxy closes a tab by id — a no-op here until
    // the shell answers, but it must record the request.
    host.borrow_mut().set_opener(None, true);
    run(&mut tab, "globalThis.__o2 = window.opener;");
    assert_eq!(read_str(&mut tab, "String(__o2)"), "null");
}

/// Record 116: `window.closed` is a live accessor on the
/// global window — false while the window is open, true once
/// the host knows it closed. The host learns that from the
/// shell's `TabClosed` broadcast (simulated here with
/// `mark_tab_closed`, the same call the worker makes on the
/// real broadcast); `window.close()` itself only asks the
/// shell — the close is queued, never applied locally, so a
/// user-opened tab the shell refuses to close still reads
/// false. The opener proxy for a closed tab flips the same
/// way (it already had `closed` since record 107).
#[test]
fn record116_window_closed_is_live_on_the_global_window() {
    let mut host = TestHost::from_html(DOC);
    host.tab_id = Some(7);
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(host));
    run(&mut tab, "globalThis.__c0 = window.closed;");
    assert!(!read_bool(&mut tab, "__c0"));
    // `window.close()` queues the close; the accessor still
    // reads false until the shell answers with TabClosed.
    run(&mut tab, "window.close(); globalThis.__c1 = window.closed;");
    assert!(!read_bool(&mut tab, "__c1"));
    let host = tab.dom_host().unwrap();
    host.borrow_mut().mark_tab_closed(7);
    run(&mut tab, "globalThis.__c2 = window.closed;");
    assert!(read_bool(&mut tab, "__c2"));
    // The opener proxy for a closed tab flips the same way.
    host.borrow_mut().set_opener(Some(42), false);
    run(&mut tab, "globalThis.__o0 = window.opener.closed;");
    assert!(!read_bool(&mut tab, "__o0"));
    host.borrow_mut().mark_tab_closed(42);
    run(&mut tab, "globalThis.__o1 = window.opener.closed;");
    assert!(read_bool(&mut tab, "__o1"));
}

/// Record 116 (regression): `window.closed` is installed as
/// a configurable global accessor, so a page's top-level
/// `let closed` still declares — the same hazard record 107
/// fixed for `window.name` (a non-configurable accessor made
/// QuickJS reject the whole script at instantiation).
#[test]
fn record116_top_level_let_closed_still_declares() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "let closed = 'local'; \
         globalThis.__r = [closed, window.closed].join('|');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "local|false");
}

/// Record 107: `window.name` reads and writes live — setting
/// it records the name with the host, and an empty name clears
/// it.
#[test]
fn record107_window_name_set_get_and_pending() {
    let log = Arc::new(Mutex::new(TestHostLog::default()));
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(TestHost::from_html_with_log(
        DOC,
        Arc::clone(&log),
    )));
    run(
        &mut tab,
        "window.name = 'chat'; globalThis.__n0 = window.name; \
         window.name = ''; globalThis.__n1 = window.name;",
    );
    assert_eq!(read_str(&mut tab, "__n0"), "chat");
    assert_eq!(read_str(&mut tab, "__n1"), "");
    assert_eq!(
        log.lock().unwrap().window_names,
        vec!["chat".to_string(), "".to_string()]
    );
}

/// Record 107: `window.close()` asks the shell to close this
/// tab (`None` target) — the shell decides whether it may.
#[test]
fn record107_window_close_requests_own_tab() {
    let log = Arc::new(Mutex::new(TestHostLog::default()));
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(TestHost::from_html_with_log(
        DOC,
        Arc::clone(&log),
    )));
    run(&mut tab, "window.close();");
    assert_eq!(log.lock().unwrap().window_closes, vec![None]);
}

/// Record 107 (regression): `window.name` is installed as a
/// configurable global accessor, so a page's top-level
/// `let name` still declares — a non-configurable accessor
/// made QuickJS reject the whole script at instantiation
/// (silently: `eval_script` returned Ok while nothing ran),
/// which broke `wrong_this_throws_type_error` and
/// `stale_keys_read_null_and_setters_throw`. The lexical
/// binding shadows the accessor for bare `name`; `window.name`
/// still reads the accessor.
#[test]
fn record107_top_level_let_name_still_declares() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "window.name = 'ctx'; \
         let name = 'local'; \
         globalThis.__r = [name, window.name].join('|');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "local|ctx");
}

/// Record 107: a cross-tab `message` event dispatches with
/// `data` parsed from JSON and `source` a `WindowProxy` for the
/// sender tab — and a `targetOrigin` mismatch drops it (the
/// receive-side check lives in the worker; the dispatcher
/// itself is exercised here with a matching origin).
#[test]
fn record107_cross_tab_dispatch_delivers_message_event() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__got = null; \
         globalThis.__src = null; \
         window.addEventListener('message', (e) => { \
             __got = e.data; __src = e.source; }); \
         __pluto_dispatch_cross_tab('{\"ping\":1}', 'https://example.com', 9); \
         globalThis.__data = __got.ping; \
         globalThis.__src_closed = __src.closed; \
         globalThis.__src_type = typeof __src;",
    );
    assert_eq!(read_num(&mut tab, "__data"), 1.0);
    assert_eq!(read_str(&mut tab, "__src_type"), "object");
    assert!(!read_bool(&mut tab, "__src_closed"));
}

#[test]
fn image_constructor_no_args() {
    // Stage 12 wiring follow-up: `new Image()` with no arguments
    // used to throw ("converting from js 'undefined' into type
    // 'f64'") — the JS wrapper always passes both slots, and
    // rquickjs's `Opt` only covers *missing* arguments, not
    // explicit `undefined`. The factory now takes `Value`s.
    let mut tab = test_tab();
    run(
        &mut tab,
        "const img = new Image(); \
         globalThis.__r = [img.tagName, img.width, img.height, img.complete, img instanceof Image].join('|'); \
         const one = new Image(320); \
         globalThis.__s = [one.width, one.height].join(',');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "IMG|0|0|false|true");
    assert_eq!(read_str(&mut tab, "__s"), "320,0");
}

#[test]
fn image_load_event_fires_on_shell_report() {
    let mut host = TestHost::from_html(DOC);
    let img_key = host.dom.create_element("img");
    host.dom.set_attribute(img_key, "id", "pic");
    let body = host.body().unwrap();
    host.dom.append_child(body, img_key);
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(host));
    run(
        &mut tab,
        "const pic = document.getElementById('pic'); \
         let loaded = 0, onloaded = 0; \
         pic.addEventListener('load', () => { loaded = 1; }); \
         pic.onload = () => { onloaded = 1; }; \
         globalThis.__loaded = () => loaded; \
         globalThis.__onloaded = () => onloaded; \
         globalThis.__pic = pic;",
    );
    tab.notify_image_loaded(img_key, 640, 480);
    tab.run_until_idle().unwrap();
    assert_eq!(read_num(&mut tab, "__loaded()"), 1.0);
    assert_eq!(read_num(&mut tab, "__onloaded()"), 1.0);
    assert!(read_bool(&mut tab, "__pic.complete"));
    assert_eq!(read_num(&mut tab, "__pic.naturalWidth"), 640.0);
    assert_eq!(read_num(&mut tab, "__pic.naturalHeight"), 480.0);
}

#[test]
fn typed_keyboard_event_dispatch() {
    let host = TestHost::from_html(DOC);
    let btn = host.get_element_by_id("btn").unwrap();
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(host));
    run(
        &mut tab,
        "const seen = []; \
         document.getElementById('btn').addEventListener('keydown', (e) => { seen.push([e.key, e.code, e instanceof KeyboardEvent, e instanceof Event]); }); \
         globalThis.__seen = seen;",
    );
    tab.dispatch_typed_event(
        btn,
        "keydown",
        true,
        TypedEventKind::Keyboard {
            key: "Enter".to_string(),
            code: "Enter".to_string(),
        },
    );
    tab.run_until_idle().unwrap();
    assert_eq!(
        read_str(&mut tab, "__seen[0].join(',')"),
        "Enter,Enter,true,true"
    );
}

#[test]
fn typed_mouse_event_dispatch() {
    let host = TestHost::from_html(DOC);
    let btn = host.get_element_by_id("btn").unwrap();
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(host));
    run(
        &mut tab,
        "const seen = []; \
         document.getElementById('btn').addEventListener('click', (e) => { seen.push([e.clientX, e.clientY, e.button, e instanceof MouseEvent]); }); \
         globalThis.__seen = seen;",
    );
    tab.dispatch_typed_event(
        btn,
        "click",
        true,
        TypedEventKind::Mouse {
            client_x: 10.0,
            client_y: 20.0,
            button: 0,
        },
    );
    tab.run_until_idle().unwrap();
    assert_eq!(read_str(&mut tab, "__seen[0].join(',')"), "10,20,0,true");
}

#[test]
fn typed_input_event_dispatch() {
    let host = TestHost::from_html(DOC);
    let para = host.get_element_by_id("para").unwrap();
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(host));
    run(
        &mut tab,
        "const seen = []; \
         document.getElementById('para').addEventListener('input', (e) => { seen.push([e.data, e instanceof InputEvent, e.target === document.getElementById('para')]); }); \
         globalThis.__seen = seen;",
    );
    tab.dispatch_typed_event(
        para,
        "input",
        true,
        TypedEventKind::Input {
            data: Some("x".to_string()),
        },
    );
    tab.run_until_idle().unwrap();
    assert_eq!(read_str(&mut tab, "__seen[0].join(',')"), "x,true,true");
}

// ---------------------------------------------------------------- Stage 12 Rec 8: fetch surface

#[test]
fn request_round_trip_through_fetch() {
    let (backend, requests) = FakeBackend::ok("ok");
    let mut tab = test_tab();
    tab.set_fetch_backend(backend);
    run(
        &mut tab,
        "const req = new Request('/api', { method: 'POST', headers: { 'x-a': '1' }, body: 'hi' }); \
         globalThis.__r = [req.url, req.method, req.headers.get('x-a')].join('|'); \
         fetch(req).then((r) => r.text()).then((t) => { globalThis.__body = t; });",
    );
    assert_eq!(read_str(&mut tab, "__r"), "https://example.com/api|POST|1");
    assert_eq!(read_str(&mut tab, "__body"), "ok");
    let recorded = requests.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].url, "https://example.com/api");
    assert_eq!(recorded[0].method, "POST");
    assert!(
        recorded[0]
            .headers
            .iter()
            .any(|(n, v)| n == "x-a" && v == "1")
    );
    assert_eq!(recorded[0].body, Some(b"hi".to_vec()));
}

#[test]
fn abort_before_completion_rejects_with_abort_error() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let cancelled = Arc::new(Mutex::new(Vec::new()));
    let backend = Arc::new(NeverBackend {
        requests: Arc::clone(&requests),
        cancelled: Arc::clone(&cancelled),
    });
    let mut tab = test_tab();
    tab.set_fetch_backend(backend);
    run(
        &mut tab,
        "const c = new AbortController(); \
         let onabort = 0; c.signal.onabort = () => { onabort = 1; }; \
         globalThis.__onabort = () => onabort; \
         fetch('/slow', { signal: c.signal }) \
           .then(() => { globalThis.__resolved = 1; }) \
           .catch((e) => { globalThis.__name = e.name; }); \
         c.abort();",
    );
    assert_eq!(read_str(&mut tab, "__name"), "AbortError");
    assert_eq!(read_num(&mut tab, "__onabort()"), 1.0);
    assert_eq!(requests.lock().unwrap().len(), 1);
    assert_eq!(cancelled.lock().unwrap().len(), 1);
    assert_eq!(cancelled.lock().unwrap()[0], requests.lock().unwrap()[0].id);
}

#[test]
fn abort_after_completion_is_a_noop() {
    let (backend, _) = FakeBackend::ok("done");
    let mut tab = test_tab();
    tab.set_fetch_backend(backend);
    run(
        &mut tab,
        "const c = new AbortController(); \
         fetch('/x', { signal: c.signal }) \
           .then((r) => r.text()) \
           .then((t) => { globalThis.__body = t; c.abort(); globalThis.__aborted = c.signal.aborted; });",
    );
    assert_eq!(read_str(&mut tab, "__body"), "done");
    assert!(read_bool(&mut tab, "__aborted"));
}

#[test]
fn abort_of_already_aborted_signal_rejects_immediately() {
    let (backend, requests) = FakeBackend::ok("ok");
    let mut tab = test_tab();
    tab.set_fetch_backend(backend);
    run(
        &mut tab,
        "const c = new AbortController(); \
         c.abort(); \
         fetch('/x', { signal: c.signal }).catch((e) => { globalThis.__name = e.name; });",
    );
    assert_eq!(read_str(&mut tab, "__name"), "AbortError");
    assert_eq!(requests.lock().unwrap().len(), 0);
}

#[test]
fn late_fetch_completion_after_abort_is_ignored() {
    let backend = Arc::new(LateBackend {
        response: FetchResponse {
            status: 200,
            status_text: "OK".to_string(),
            headers: Vec::new(),
            body: b"late".to_vec(),
            response_type: ResponseType::Basic,
        },
    });
    let mut tab = test_tab();
    tab.set_fetch_backend(backend);
    run(
        &mut tab,
        "const c = new AbortController(); \
         globalThis.__resolved = 0; \
         fetch('/slow', { signal: c.signal }) \
           .then(() => { globalThis.__resolved = 1; }) \
           .catch((e) => { globalThis.__name = e.name; }); \
         c.abort(); \
         setTimeout(() => { globalThis.__done = 1; }, 200);",
    );
    assert_eq!(read_str(&mut tab, "__name"), "AbortError");
    assert_eq!(read_num(&mut tab, "__resolved"), 0.0);
    assert_eq!(read_num(&mut tab, "__done"), 1.0);
}

#[test]
fn headers_iteration_order_and_delete() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const h = new Headers([['b', '2'], ['a', '1'], ['b', '3']]); \
         globalThis.__get = h.get('b'); \
         h.delete('a'); \
         globalThis.__entries = h.entries().map(([k, v]) => k + '=' + v).join(';'); \
         globalThis.__keys = h.keys().join(','); \
         const seen = []; h.forEach((v, k) => seen.push(k + ':' + v)); \
         globalThis.__foreach = seen.join(';'); \
         const iterated = []; for (const [k, v] of h) iterated.push(k + '=' + v); \
         globalThis.__iter = iterated.join(';');",
    );
    assert_eq!(read_str(&mut tab, "__get"), "2, 3");
    assert_eq!(read_str(&mut tab, "__entries"), "b=2, 3");
    assert_eq!(read_str(&mut tab, "__keys"), "b");
    assert_eq!(read_str(&mut tab, "__foreach"), "b:2, 3");
    assert_eq!(read_str(&mut tab, "__iter"), "b=2, 3");
}

#[test]
fn response_clone_blob_and_array_buffer() {
    let (backend, _) = FakeBackend::ok("hello");
    let mut tab = test_tab();
    tab.set_fetch_backend(backend);
    run(
        &mut tab,
        "fetch('/x').then((r) => { \
           globalThis.__r = r; \
           const c = r.clone(); \
           globalThis.__c = c; \
           globalThis.__meta = [c.url, c.redirected, c.status, c !== r].join('|'); \
           return Promise.all([r.clone().text(), c.text(), r.clone().blob(), r.clone().arrayBuffer()]); \
         }).then(([t1, t2, blob, ab]) => { \
           globalThis.__texts = [t1, t2].join('|'); \
           globalThis.__blob = blob.size + ':' + blob.type; \
           globalThis.__ab = ab.byteLength + ':' + new Uint8Array(ab)[0]; \
         });",
    );
    assert_eq!(
        read_str(&mut tab, "__meta"),
        "https://example.com/x|false|200|true"
    );
    assert_eq!(read_str(&mut tab, "__texts"), "hello|hello");
    assert_eq!(read_str(&mut tab, "__blob"), "5:application/json");
    assert_eq!(read_str(&mut tab, "__ab"), "5:104");
}

// ---------------------------------------------------------------- Stage 12 Rec 10: console

#[test]
fn console_extended_methods() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "console.trace('tmsg'); \
         console.assert(false, 'must hold'); \
         console.assert(true, 'never shown'); \
         console.count('a'); console.count('a'); console.countReset('a'); console.count('a'); \
         console.time('t'); console.timeLog('t'); console.timeEnd('t'); console.timeEnd('nope'); \
         console.dir({ a: 1 }); \
         console.table([{ a: 1, b: 2 }, { a: 3, b: 4 }]); \
         console.group('g'); console.log('inner'); console.groupEnd(); console.log('outer');",
    );
    let lines = tab.console_lines();
    let messages: Vec<&str> = lines.iter().map(|(_, m)| m.as_str()).collect();
    assert!(
        messages.iter().any(|m| m.starts_with("Trace: tmsg")),
        "trace line missing: {messages:?}"
    );
    assert!(
        messages.contains(&"Assertion failed: must hold"),
        "assert line missing: {messages:?}"
    );
    assert!(
        !messages.iter().any(|m| m.contains("never shown")),
        "passing assert must not log: {messages:?}"
    );
    assert!(messages.contains(&"a: 1"));
    assert!(messages.contains(&"a: 2"));
    assert!(messages.contains(&"a: 0"));
    assert!(
        messages.iter().filter(|m| **m == "a: 1").count() == 2,
        "count sequence wrong: {messages:?}"
    );
    let timed: Vec<&&str> = messages.iter().filter(|m| m.starts_with("t: ")).collect();
    assert_eq!(timed.len(), 2, "timeLog + timeEnd: {messages:?}");
    assert!(timed.iter().all(|m| m.ends_with(" ms")));
    assert!(messages.contains(&"Timer 'nope' does not exist"));
    assert!(
        messages.iter().any(|m| m.contains("\"a\": 1")),
        "dir line missing: {messages:?}"
    );
    let table = messages
        .iter()
        .find(|m| m.contains("(index)"))
        .expect("table line missing");
    assert!(
        table.contains('a') && table.contains('b') && table.contains('4'),
        "{table}"
    );
    assert!(messages.contains(&"g"));
    assert!(messages.contains(&"  inner"));
    assert!(messages.contains(&"outer"));
}

// ------------------------------------------------------------------ Stage 13
// M5 forms: value APIs, FormData, validation, focus, document.forms.

const FORM_DOC: &str = r#"<!doctype html>
<html><head><title>Forms</title></head><body>
<form id="f" action="/search" method="get">
<input id="q" name="q" value="orig" placeholder="Search" maxlength="10">
<input id="cb" type="checkbox" name="cb" value="yes" checked>
<input id="req" name="req" required>
<input id="em" name="em" type="email">
<select id="sel" name="sel"><option value="a">A</option><option value="b" selected>B</option><option value="c">C</option></select>
<textarea id="ta" name="ta">dflt</textarea>
<button id="go" type="submit" name="go" value="Go">Go</button>
</form>
</body></html>"#;

fn form_tab() -> TabJs {
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(TestHost::from_html(FORM_DOC)));
    tab
}

const FORM_SETUP: &str = "const f = document.getElementById('f'); const q = document.getElementById('q'); const cb = document.getElementById('cb'); const req = document.getElementById('req'); const em = document.getElementById('em'); const sel = document.getElementById('sel'); const ta = document.getElementById('ta');";

#[test]
fn form_value_apis_dirty_value_survives_set_attribute() {
    let mut tab = form_tab();
    run(&mut tab, FORM_SETUP);
    run(&mut tab, "q.value = 'typed';");
    assert_eq!(read_str(&mut tab, "q.value"), "typed");
    run(&mut tab, "q.setAttribute('value', 'attr-change');");
    assert_eq!(read_str(&mut tab, "q.value"), "typed");
    assert_eq!(read_str(&mut tab, "q.defaultValue"), "attr-change");
    assert_eq!(read_str(&mut tab, "q.placeholder"), "Search");
    assert_eq!(read_num(&mut tab, "q.maxLength"), 10.0);
    assert_eq!(read_str(&mut tab, "q.type"), "text");
    assert_eq!(read_str(&mut tab, "q.name"), "q");
    assert!(!read_bool(&mut tab, "q.disabled"));
    assert_eq!(read_str(&mut tab, "ta.value"), "dflt");
    assert_eq!(read_str(&mut tab, "ta.type"), "textarea");
}

#[test]
fn form_checked_and_select_apis() {
    let mut tab = form_tab();
    run(&mut tab, FORM_SETUP);
    assert!(read_bool(&mut tab, "cb.checked"));
    assert!(read_bool(&mut tab, "cb.defaultChecked"));
    run(&mut tab, "cb.checked = false;");
    assert!(!read_bool(&mut tab, "cb.checked"));
    assert!(read_bool(&mut tab, "cb.defaultChecked"));
    assert_eq!(read_num(&mut tab, "sel.selectedIndex"), 1.0);
    assert_eq!(read_str(&mut tab, "sel.value"), "b");
    assert_eq!(read_num(&mut tab, "sel.options.length"), 3.0);
    assert_eq!(read_str(&mut tab, "sel.options[2].textContent"), "C");
    assert!(read_bool(&mut tab, "sel.options[1].selected"));
    run(&mut tab, "sel.selectedIndex = 0;");
    assert_eq!(read_str(&mut tab, "sel.value"), "a");
    assert_eq!(
        read_str(&mut tab, "sel.options[0].selected ? 'y' : 'n'"),
        "y"
    );
    assert_eq!(read_str(&mut tab, "q.form.id"), "f");
    assert_eq!(read_num(&mut tab, "document.forms.length"), 1.0);
    assert_eq!(read_num(&mut tab, "f.elements.length"), 7.0);
}

#[test]
fn form_selection_apis() {
    let mut tab = form_tab();
    run(&mut tab, FORM_SETUP);
    run(&mut tab, "q.value = 'hello'; q.setSelectionRange(1, 3);");
    assert_eq!(read_num(&mut tab, "q.selectionStart"), 1.0);
    assert_eq!(read_num(&mut tab, "q.selectionEnd"), 3.0);
    run(&mut tab, "q.select();");
    assert_eq!(read_num(&mut tab, "q.selectionStart"), 0.0);
    assert_eq!(read_num(&mut tab, "q.selectionEnd"), 5.0);
}

#[test]
fn form_data_reads_entry_list() {
    let mut tab = form_tab();
    run(&mut tab, FORM_SETUP);
    run(&mut tab, "q.value = 'typed';");
    assert_eq!(read_str(&mut tab, "new FormData(f).get('q')"), "typed");
    assert_eq!(read_str(&mut tab, "new FormData(f).get('cb')"), "yes");
    assert_eq!(read_str(&mut tab, "new FormData(f).get('sel')"), "b");
    assert_eq!(read_str(&mut tab, "new FormData(f).get('ta')"), "dflt");
    assert!(read_bool(&mut tab, "new FormData(f).has('req')"));
    run(
        &mut tab,
        "var fd = new FormData(f); fd.append('x', '1'); fd.set('q', 'z');",
    );
    assert_eq!(read_str(&mut tab, "fd.get('x')"), "1");
    assert_eq!(read_str(&mut tab, "fd.get('q')"), "z");
    assert_eq!(read_num(&mut tab, "fd.getAll('q').length"), 1.0);
}

#[test]
fn record177_form_elements_live_collection_named_item() {
    // Record 177: `form.elements` is a live
    // HTMLFormControlsCollection — `namedItem`/`item`/named
    // access work (reddit.com's challenge shell died on
    // `elements.namedItem(...)` being undefined), a name shared
    // by several controls is a RadioNodeList, and the
    // collection is live across DOM mutation.
    let mut tab = form_tab();
    run(&mut tab, FORM_SETUP);
    assert!(read_bool(
        &mut tab,
        "f.elements.namedItem('q') === q && f.elements.q === q && f.elements.item(0) === q"
    ));
    assert!(read_bool(
        &mut tab,
        "f.elements.namedItem('nope') === null && f.elements.item(99) === null"
    ));
    assert_eq!(read_num(&mut tab, "f.elements.length"), 7.0);
    // Live: a control added after the collection was read
    // appears in it.
    run(
        &mut tab,
        "window.__els = f.elements;          const extra = document.createElement('input');          extra.name = 'extra'; extra.value = 'x'; f.appendChild(extra);",
    );
    assert_eq!(read_num(&mut tab, "window.__els.length"), 8.0);
    assert_eq!(
        read_str(&mut tab, "window.__els.namedItem('extra').value"),
        "x"
    );
    // Radio group: same name twice -> RadioNodeList with value.
    run(
        &mut tab,
        "for (const v of ['r1', 'r2']) {            const r = document.createElement('input');            r.type = 'radio'; r.name = 'grp'; r.value = v; f.appendChild(r); }          window.__grp = f.elements.namedItem('grp');",
    );
    assert!(read_bool(
        &mut tab,
        "window.__grp instanceof RadioNodeList && window.__grp.length === 2"
    ));
    assert_eq!(read_str(&mut tab, "window.__grp.value"), "");
    run(&mut tab, "window.__grp.value = 'r2';");
    assert_eq!(read_str(&mut tab, "window.__grp.value"), "r2");
    assert!(read_bool(&mut tab, "window.__grp[1].checked === true"));
    // select.options is a live HTMLOptionsCollection too.
    assert_eq!(
        read_str(&mut tab, "typeof sel.options.namedItem"),
        "function"
    );
    assert_eq!(read_num(&mut tab, "sel.options.length"), 3.0);
    assert_eq!(read_str(&mut tab, "sel.options.item(2).value"), "c");
}

#[test]
fn form_validation_required_and_email() {
    let mut tab = form_tab();
    run(&mut tab, FORM_SETUP);
    assert!(!read_bool(&mut tab, "req.checkValidity()"));
    assert!(read_bool(&mut tab, "req.validity.valueMissing"));
    assert!(!read_bool(&mut tab, "req.validity.valid"));
    assert_eq!(
        read_str(&mut tab, "req.validationMessage"),
        "Please fill out this field."
    );
    run(&mut tab, "req.value = 'x';");
    assert!(read_bool(&mut tab, "req.checkValidity()"));
    assert!(read_bool(&mut tab, "em.checkValidity()"));
    run(&mut tab, "em.value = 'not-an-email';");
    assert!(!read_bool(&mut tab, "em.checkValidity()"));
    assert!(read_bool(&mut tab, "em.validity.typeMismatch"));
    run(&mut tab, "em.value = 'a@b.com';");
    assert!(read_bool(&mut tab, "em.checkValidity()"));
    run(&mut tab, "req.setCustomValidity('nope');");
    assert!(!read_bool(&mut tab, "req.checkValidity()"));
    assert!(read_bool(&mut tab, "req.validity.customError"));
    assert_eq!(read_str(&mut tab, "req.validationMessage"), "nope");
    assert!(!read_bool(&mut tab, "f.checkValidity()"));
}

#[test]
fn form_submit_event_and_validation_gate() {
    let mut tab = form_tab();
    run(&mut tab, FORM_SETUP);
    // Invalid form: requestSubmit fires `invalid`, never `submit`.
    run(
        &mut tab,
        "window.__events = []; f.addEventListener('submit', function (e) { window.__events.push('submit'); }); f.addEventListener('invalid', function (e) { window.__events.push('invalid'); }, true); req.value = ''; f.requestSubmit();",
    );
    assert_eq!(read_str(&mut tab, "window.__events.join(',')"), "invalid");
    // Valid form: submit fires (the host queue is the renderer's).
    run(
        &mut tab,
        "req.value = 'x'; em.value = 'a@b.com'; f.requestSubmit();",
    );
    assert_eq!(
        read_str(&mut tab, "window.__events.join(',')"),
        "invalid,submit"
    );
    // preventDefault on submit: the event still fires.
    run(
        &mut tab,
        "f.addEventListener('submit', function (e) { e.preventDefault(); window.__blocked = true; }); f.requestSubmit();",
    );
    assert!(read_bool(&mut tab, "window.__blocked"));
}

#[test]
fn form_reset_restores_defaults() {
    let mut tab = form_tab();
    run(&mut tab, FORM_SETUP);
    run(
        &mut tab,
        "q.value = 'typed'; cb.checked = false; sel.selectedIndex = 2;",
    );
    run(&mut tab, "f.reset();");
    assert_eq!(read_str(&mut tab, "q.value"), "orig");
    assert!(read_bool(&mut tab, "cb.checked"));
    assert_eq!(read_num(&mut tab, "sel.selectedIndex"), 1.0);
}

#[test]
fn form_focus_and_active_element() {
    let mut tab = form_tab();
    run(&mut tab, FORM_SETUP);
    assert_eq!(read_str(&mut tab, "document.activeElement.tagName"), "BODY");
    run(&mut tab, "q.focus();");
    assert_eq!(read_str(&mut tab, "document.activeElement.id"), "q");
    run(
        &mut tab,
        "window.__focus = []; q.addEventListener('blur', function () { window.__focus.push('blur'); }); sel.addEventListener('focus', function () { window.__focus.push('focus'); }); sel.focus();",
    );
    assert_eq!(read_str(&mut tab, "document.activeElement.id"), "sel");
    assert_eq!(read_str(&mut tab, "window.__focus.join(',')"), "blur,focus");
}

// ------------------------------------------------------------------ M6 Phase 3 (Rec 11): computed style + WAAPI

/// A tab whose test host has a seeded computed-style cache for
/// `#app` (the tab thread's `changed_styles` feed, in production).
fn anim_tab() -> (TabJs, Arc<Mutex<TestHostLog>>) {
    let log = Arc::new(Mutex::new(TestHostLog::default()));
    let mut host = TestHost::from_html_with_log(DOC, Arc::clone(&log));
    let root = host.dom.root().unwrap();
    let app = host.find_tag(root, "div").unwrap();
    host.computed_styles.insert(
        app,
        vec![
            ("opacity".to_string(), "0.5".to_string()),
            ("background-color".to_string(), "rgb(255, 0, 0)".to_string()),
        ],
    );
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(host));
    (tab, log)
}

#[test]
fn get_computed_style_reads_host_cache() {
    let (mut tab, _log) = anim_tab();
    run(
        &mut tab,
        "window.__cs = getComputedStyle(document.getElementById('app'));",
    );
    assert_eq!(read_str(&mut tab, "window.__cs.opacity"), "0.5");
    assert_eq!(
        read_str(&mut tab, "window.__cs.backgroundColor"),
        "rgb(255, 0, 0)"
    );
    assert_eq!(
        read_str(&mut tab, "window.__cs.getPropertyValue('background-color')"),
        "rgb(255, 0, 0)"
    );
    assert_eq!(
        read_str(&mut tab, "window.__cs.getPropertyValue('color')"),
        ""
    );
}

#[test]
fn element_animate_returns_animation_with_play_state() {
    let (mut tab, log) = anim_tab();
    run(
        &mut tab,
        "window.__a = document.getElementById('app').animate([{opacity: '0'}, {opacity: '0.5'}, {opacity: '1'}], {duration: 1000});",
    );
    assert_eq!(read_str(&mut tab, "window.__a.playState"), "running");
    assert!(read_num(&mut tab, "window.__a.currentTime") >= 0.0);
    assert_eq!(
        read_num(
            &mut tab,
            "document.getElementById('app').getAnimations().length"
        ),
        1.0
    );
    assert!(read_bool(
        &mut tab,
        "document.getElementById('app').getAnimations()[0] === window.__a"
    ));
    // The host got the request: missing middle offset distributed
    // to 0.5, duration in ms, default easing/direction/fill.
    let logged = log.lock().unwrap();
    assert_eq!(logged.animate_requests.len(), 1);
    let (_, _, spec) = &logged.animate_requests[0];
    assert_eq!(spec.duration_ms, 1000.0);
    assert_eq!(spec.easing, "linear");
    assert_eq!(spec.direction, "normal");
    assert_eq!(spec.fill, "none");
    let offsets: Vec<f32> = spec.steps.iter().map(|(o, _)| *o).collect();
    assert_eq!(offsets, vec![0.0, 0.5, 1.0]);
    assert_eq!(
        spec.steps[1].1,
        vec![("opacity".to_string(), "0.5".to_string())]
    );
}

#[test]
fn animation_pause_play_finish_cancel() {
    use crate::host::WaapiOp;
    let (mut tab, log) = anim_tab();
    run(
        &mut tab,
        "window.__a = document.getElementById('app').animate([{opacity: '0'}, {opacity: '1'}], 500);",
    );
    run(&mut tab, "window.__a.pause();");
    assert_eq!(read_str(&mut tab, "window.__a.playState"), "paused");
    run(&mut tab, "window.__a.play();");
    assert_eq!(read_str(&mut tab, "window.__a.playState"), "running");
    run(&mut tab, "window.__a.finish();");
    assert_eq!(read_str(&mut tab, "window.__a.playState"), "finished");
    run(
        &mut tab,
        "window.__b = document.getElementById('app').animate([{opacity: '0'}, {opacity: '1'}], 500); window.__b.cancel();",
    );
    assert_eq!(read_str(&mut tab, "window.__b.playState"), "idle");
    // Neither is reported: the cancelled one does not
    // resurrect, and a finished fill-none animation is
    // not relevant (round R8 spec shape; persist() or a
    // forwards fill would keep it listed).
    assert_eq!(
        read_num(
            &mut tab,
            "document.getElementById('app').getAnimations().length"
        ),
        0.0
    );
    let logged = log.lock().unwrap();
    let ops: Vec<WaapiOp> = logged.waapi_controls.iter().map(|(_, _, op)| *op).collect();
    assert_eq!(
        ops,
        vec![
            WaapiOp::Pause,
            WaapiOp::Play,
            WaapiOp::Finish,
            WaapiOp::Cancel
        ]
    );
}

#[test]
fn record126_animation_current_time_setter_seeks() {
    // Record 126: `animation.currentTime = t` seeks (the WPT
    // interpolation harness samples midpoints this way); the old
    // getter-only accessor threw "no setter for property".
    let (mut tab, _log) = anim_tab();
    run(
        &mut tab,
        "window.__a = document.getElementById('app').animate([{opacity: '0'}, {opacity: '1'}], 100000);",
    );
    run(&mut tab, "window.__a.pause();");
    run(&mut tab, "window.__a.currentTime = 50000;");
    let t = read_num(&mut tab, "window.__a.currentTime");
    assert!((t - 50000.0).abs() < 50.0, "seek to 50000 read back {t}");
    assert_eq!(read_str(&mut tab, "window.__a.playState"), "paused");
    // Seeking past the end finishes the animation; the
    // seek time itself is kept (round R8: currentTime is
    // not clamped to the end time).
    run(&mut tab, "window.__a.currentTime = 200000;");
    assert_eq!(read_str(&mut tab, "window.__a.playState"), "finished");
    assert!((read_num(&mut tab, "window.__a.currentTime") - 200000.0).abs() < 50.0);
    // `null` clears the start time: the animation becomes idle.
    run(&mut tab, "window.__a.currentTime = null;");
    assert_eq!(read_str(&mut tab, "window.__a.playState"), "idle");
    assert!(read_bool(&mut tab, "window.__a.currentTime === null"));
    // NaN / `undefined` throw (WebIDL restricted double).
    assert!(read_bool(
        &mut tab,
        "(() => { try { window.__a.currentTime = NaN; return false; } \
           catch (e) { return e.name === 'TypeError'; } })()"
    ));
    assert_eq!(read_str(&mut tab, "window.__a.playState"), "idle");
}

#[test]
fn css_animation_in_get_animations() {
    let log = Arc::new(Mutex::new(TestHostLog::default()));
    let mut host = TestHost::from_html_with_log(DOC, Arc::clone(&log));
    let root = host.dom.root().unwrap();
    let app = host.find_tag(root, "div").unwrap();
    host.css_animations.insert(app, vec!["fade".to_string()]);
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(host));
    run(
        &mut tab,
        "window.__anims = document.getElementById('app').getAnimations();",
    );
    assert_eq!(read_num(&mut tab, "window.__anims.length"), 1.0);
    assert_eq!(read_str(&mut tab, "window.__anims[0].playState"), "running");
    // Round R8: adopted as a CSSAnimation with its name;
    // currentTime runs from adoption (host timing is
    // opaque — AnimationInfo carries name + finished).
    assert_eq!(
        read_str(&mut tab, "window.__anims[0].animationName"),
        "fade"
    );
    assert!(read_bool(
        &mut tab,
        "window.__anims[0] instanceof CSSAnimation && \
         typeof window.__anims[0].currentTime === 'number'"
    ));
    run(&mut tab, "window.__anims[0].pause();");
    assert_eq!(read_str(&mut tab, "window.__anims[0].playState"), "paused");
    let logged = log.lock().unwrap();
    assert_eq!(logged.css_controls.len(), 1);
    assert_eq!(logged.css_controls[0].1, "fade");
}

// ---------------------------------------------------------------- Stage 16 Phase 3: history, streams, WebSocket, EventSource

/// A tab whose host records side effects into a shared log the test
/// can read after the host has moved into the tab.
fn test_tab_with_log() -> (TabJs, Arc<Mutex<TestHostLog>>) {
    let log = Arc::new(Mutex::new(TestHostLog::default()));
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(TestHost::from_html_with_log(
        DOC,
        Arc::clone(&log),
    )));
    (tab, log)
}

/// A fake streaming backend: answers every fetch with the same
/// status / headers, then the configured chunks in order, then
/// `Done` — over the chunk channel (`start_stream_fetch` is
/// overridden; `start_fetch` is never called).
struct ChunkedBackend {
    requests: Arc<Mutex<Vec<FetchRequest>>>,
    status: u16,
    headers: Vec<(String, String)>,
    chunks: Vec<Vec<u8>>,
}

impl ChunkedBackend {
    fn new(
        status: u16,
        headers: Vec<(String, String)>,
        chunks: Vec<Vec<u8>>,
    ) -> (Arc<Self>, Arc<Mutex<Vec<FetchRequest>>>) {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let backend = Arc::new(Self {
            requests: Arc::clone(&requests),
            status,
            headers,
            chunks,
        });
        (backend, requests)
    }

    fn json_chunks(chunks: &[&str]) -> (Arc<Self>, Arc<Mutex<Vec<FetchRequest>>>) {
        Self::new(
            200,
            vec![("content-type".to_string(), "application/json".to_string())],
            chunks.iter().map(|c| c.as_bytes().to_vec()).collect(),
        )
    }
}

impl FetchBackend for ChunkedBackend {
    fn start_fetch(&self, request: FetchRequest, done: mpsc::Sender<FetchCompletion>) {
        let _ = done.send(FetchCompletion {
            id: request.id,
            result: Err(FetchError::Network(
                "chunked backend: start_fetch is never called".to_string(),
            )),
        });
    }

    fn start_stream_fetch(&self, request: FetchRequest, stream_tx: mpsc::Sender<FetchStreamEvent>) {
        let id = request.id;
        self.requests.lock().unwrap().push(request);
        let _ = stream_tx.send(FetchStreamEvent::Headers {
            id,
            status: self.status,
            status_text: "OK".to_string(),
            headers: self.headers.clone(),
            response_type: ResponseType::Basic,
        });
        for chunk in &self.chunks {
            let _ = stream_tx.send(FetchStreamEvent::Chunk {
                id,
                bytes: chunk.clone(),
            });
        }
        let _ = stream_tx.send(FetchStreamEvent::Done { id });
    }
}

/// A fake `WebSocket` backend: opens at once (negotiating
/// `"chat"`), echoes every `send()` back as a message, and closes
/// cleanly on `close()`.
/// A recorded `WebSocket.send()` call: connection id, payload, binary flag.
type WsSendRecord = (u64, Vec<u8>, bool);
/// A recorded `WebSocket.close()` call: connection id, code, reason.
type WsCloseRecord = (u64, Option<u16>, String);

struct FakeWsBackend {
    connects: Arc<Mutex<Vec<WsConnectRequest>>>,
    sends: Arc<Mutex<Vec<WsSendRecord>>>,
    closes: Arc<Mutex<Vec<WsCloseRecord>>>,
    senders: Arc<Mutex<HashMap<u64, mpsc::Sender<WsEvent>>>>,
}

impl FakeWsBackend {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            connects: Arc::new(Mutex::new(Vec::new())),
            sends: Arc::new(Mutex::new(Vec::new())),
            closes: Arc::new(Mutex::new(Vec::new())),
            senders: Arc::new(Mutex::new(HashMap::new())),
        })
    }
}

impl WebSocketBackend for FakeWsBackend {
    fn connect(&self, request: WsConnectRequest, events: mpsc::Sender<WsEvent>) {
        self.senders
            .lock()
            .unwrap()
            .insert(request.id, events.clone());
        self.connects.lock().unwrap().push(request.clone());
        let _ = events.send(WsEvent::Opened {
            id: request.id,
            protocol: "chat".to_string(),
        });
    }

    fn send(&self, id: u64, data: Vec<u8>, is_binary: bool) {
        self.sends
            .lock()
            .unwrap()
            .push((id, data.clone(), is_binary));
        if let Some(tx) = self.senders.lock().unwrap().get(&id) {
            let _ = tx.send(WsEvent::Message {
                id,
                data,
                is_binary,
            });
        }
    }

    fn close(&self, id: u64, code: Option<u16>, reason: String) {
        self.closes.lock().unwrap().push((id, code, reason.clone()));
        if let Some(tx) = self.senders.lock().unwrap().get(&id) {
            let _ = tx.send(WsEvent::Closed {
                id,
                code,
                reason,
                clean: true,
            });
        }
    }
}

#[test]
fn history_push_replace_state_length() {
    let (mut tab, log) = test_tab_with_log();
    run(
        &mut tab,
        "globalThis.__before = [history.length, history.state].join('|'); \
         history.pushState({page: 2}, '', '/page2'); \
         globalThis.__after_push = [history.length, JSON.stringify(history.state), location.pathname].join('|'); \
         history.replaceState({page: 3}, '', '/page3'); \
         globalThis.__after_replace = [history.length, JSON.stringify(history.state), location.pathname].join('|'); \
         try { history.pushState(null, '', 'https://other.com/x'); globalThis.__x = 'no-throw'; } \
         catch (e) { globalThis.__x = e.name; }",
    );
    assert_eq!(read_str(&mut tab, "__before"), "1|");
    assert_eq!(read_str(&mut tab, "__after_push"), "2|{\"page\":2}|/page2");
    assert_eq!(
        read_str(&mut tab, "__after_replace"),
        "2|{\"page\":3}|/page3"
    );
    assert_eq!(read_str(&mut tab, "__x"), "SecurityError");
    let log = log.lock().unwrap();
    assert_eq!(
        log.history_pushes,
        vec![(
            "https://example.com/page2".to_string(),
            Some("{\"page\":2}".to_string())
        )]
    );
    assert_eq!(
        log.history_replaces,
        vec![(
            "https://example.com/page3".to_string(),
            Some("{\"page\":3}".to_string())
        )]
    );
    // pushState never fetches: no navigation request was logged.
    assert!(log.navigation_requests.is_empty());
}

#[test]
fn history_back_forward_go_request_traversal() {
    let (mut tab, log) = test_tab_with_log();
    run(
        &mut tab,
        "history.back(); history.forward(); history.go(-2); history.go(0); globalThis.__r = history.length;",
    );
    assert_eq!(read_num(&mut tab, "__r"), 1.0);
    assert_eq!(log.lock().unwrap().history_traversals, vec![-1, 1, -2, 0]);
}

#[test]
fn history_popstate_fires_with_state() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const seen = []; \
         window.addEventListener('popstate', (e) => seen.push(JSON.stringify(e.state))); \
         window.onpopstate = (e) => seen.push('handler:' + JSON.stringify(e.state)); \
         globalThis.__seen = seen;",
    );
    // The renderer calls both after a Back/Forward commit: the
    // realm state first, then the popstate dispatch.
    tab.set_history_state(Some("{\"page\":5}".to_string()));
    tab.dispatch_popstate(Some("{\"page\":5}".to_string()));
    tab.run_until_idle().unwrap();
    assert_eq!(
        read_str(&mut tab, "__seen.join(',')"),
        "{\"page\":5},handler:{\"page\":5}"
    );
    assert_eq!(
        read_str(&mut tab, "JSON.stringify(history.state)"),
        "{\"page\":5}"
    );
}

#[test]
fn hashchange_fires_with_urls() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const seen = []; \
         window.addEventListener('hashchange', (e) => seen.push(e.oldURL + '->' + e.newURL)); \
         window.onhashchange = (e) => seen.push('handler:' + e.newURL); \
         globalThis.__seen = seen;",
    );
    tab.dispatch_hashchange(
        "https://example.com/page".to_string(),
        "https://example.com/page#section".to_string(),
    );
    tab.run_until_idle().unwrap();
    assert_eq!(
        read_str(&mut tab, "__seen.join(',')"),
        "https://example.com/page->https://example.com/page#section,handler:https://example.com/page#section"
    );
}

#[test]
fn window_capture_listener_fires_once() {
    // Regression test for the `propagation_path` fix (Stage 16
    // Phase 3, Rec 9): a window target used to build
    // `[window, window]`, so a capture listener ran twice (capture
    // + target phase) and a bubble listener twice (target + bubble
    // phase). A window event must run each listener exactly once.
    let mut tab = test_tab();
    run(
        &mut tab,
        "let n = 0; let m = 0; \
         window.addEventListener('click', () => n++, true); \
         window.addEventListener('click', () => m++, false); \
         window.dispatchEvent(new Event('click', { bubbles: true })); \
         globalThis.__r = [n, m].join(',');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "1,1");
}

#[test]
fn fetch_stream_delivers_chunks_incrementally() {
    let (backend, _) = ChunkedBackend::json_chunks(&["hel", "lo ", "world"]);
    let mut tab = test_tab();
    tab.set_fetch_backend(backend);
    run(
        &mut tab,
        "fetch('/x').then(async (r) => { \
           const reader = r.body.getReader(); \
           const c1 = await reader.read(); \
           const c2 = await reader.read(); \
           const c3 = await reader.read(); \
           const c4 = await reader.read(); \
           globalThis.__r = [c1.value.length, c1.value[0], c2.value.length, c2.value[0], c3.value.length, c3.value[0], c4.done].join('|'); \
         });",
    );
    assert_eq!(read_str(&mut tab, "__r"), "3|104|3|108|5|119|true");
}

#[test]
fn fetch_text_waits_for_stream_done() {
    let (backend, _) = ChunkedBackend::json_chunks(&["hel", "lo ", "world"]);
    let mut tab = test_tab();
    tab.set_fetch_backend(backend);
    run(
        &mut tab,
        "fetch('/x').then((r) => r.text()).then((t) => { globalThis.__r = t; });",
    );
    assert_eq!(read_str(&mut tab, "__r"), "hello world");
}

#[test]
fn fetch_stream_body_over_cap_rejects() {
    // The 10 MiB cap moved to the buffering point (Stage 16 Phase
    // 3, Rec 12): a body that grows past it while buffering errors
    // the stream, so `.text()` rejects instead of reading a
    // half-filled buffer.
    let big = vec![b'x'; 11 * 1024 * 1024];
    let (backend, _) = ChunkedBackend::new(
        200,
        vec![("content-type".to_string(), "text/plain".to_string())],
        vec![big],
    );
    let mut tab = test_tab();
    tab.set_fetch_backend(backend);
    run(
        &mut tab,
        "fetch('/x').then((r) => r.text()).then(\
           () => { globalThis.__r = 'resolved'; }, \
           (e) => { globalThis.__r = 'rejected:' + e.name; });",
    );
    assert_eq!(read_str(&mut tab, "__r"), "rejected:TypeError");
}

#[test]
fn websocket_echo_round_trip() {
    let backend = FakeWsBackend::new();
    let mut tab = test_tab();
    tab.set_websocket_backend(backend.clone());
    run(
        &mut tab,
        "const ws = new WebSocket('ws://example.com/echo', 'chat'); \
         const log = []; \
         ws.onopen = () => log.push('open:' + ws.protocol + ':' + ws.readyState); \
         ws.onmessage = (e) => log.push(e.data instanceof ArrayBuffer ? 'bin:' + new Uint8Array(e.data)[0] + ',' + new Uint8Array(e.data)[1] : 'msg:' + e.data); \
         ws.onclose = (e) => log.push('close:' + e.code + ':' + e.wasClean + ':' + ws.readyState); \
         ws.onerror = () => log.push('error'); \
         globalThis.__ws = ws; globalThis.__log = log;",
    );
    assert_eq!(read_str(&mut tab, "__log.join(',')"), "open:chat:1");
    assert_eq!(read_num(&mut tab, "__ws.readyState"), 1.0);
    assert_eq!(read_str(&mut tab, "__ws.binaryType"), "arraybuffer");
    tab.eval_value("__ws.send('hi')").unwrap();
    tab.run_until_idle().unwrap();
    assert_eq!(read_str(&mut tab, "__log.join(',')"), "open:chat:1,msg:hi");
    tab.eval_value("__ws.send(new Uint8Array([104, 105]).buffer)")
        .unwrap();
    tab.run_until_idle().unwrap();
    assert_eq!(
        read_str(&mut tab, "__log.join(',')"),
        "open:chat:1,msg:hi,bin:104,105"
    );
    tab.eval_value("__ws.close(1000, 'done')").unwrap();
    tab.run_until_idle().unwrap();
    assert_eq!(
        read_str(&mut tab, "__log.join(',')"),
        "open:chat:1,msg:hi,bin:104,105,close:1000:true:3"
    );
    let connects = backend.connects.lock().unwrap();
    assert_eq!(connects.len(), 1);
    assert_eq!(connects[0].url, "ws://example.com/echo");
    assert_eq!(connects[0].protocols, vec!["chat".to_string()]);
    assert_eq!(connects[0].origin, "https://example.com");
    assert_eq!(backend.sends.lock().unwrap().len(), 2);
    assert_eq!(
        backend.closes.lock().unwrap().clone(),
        vec![(1, Some(1000), "done".to_string())]
    );
}

#[test]
fn websocket_binary_type_blob() {
    let backend = FakeWsBackend::new();
    let mut tab = test_tab();
    tab.set_websocket_backend(backend);
    run(
        &mut tab,
        "const ws = new WebSocket('ws://example.com/echo'); \
         ws.binaryType = 'blob'; \
         ws.onopen = () => ws.send(new Uint8Array([1, 2, 3]).buffer); \
         ws.onmessage = (e) => { globalThis.__r = e.data.size + ':' + e.data.type; };",
    );
    assert_eq!(read_str(&mut tab, "__r"), "3:");
}

#[test]
fn websocket_requires_backend() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "try { new WebSocket('ws://example.com/'); globalThis.__r = 'no-throw'; } \
         catch (e) { globalThis.__r = e.name; }",
    );
    assert_eq!(read_str(&mut tab, "__r"), "TypeError");
}

#[test]
fn event_source_receives_streamed_events() {
    let (backend, requests) = ChunkedBackend::new(
        200,
        vec![("content-type".to_string(), "text/event-stream".to_string())],
        vec![
            b"data: hello\n\n".to_vec(),
            b"event: custom\ndata: world\n\n".to_vec(),
            b"id: 42\ndata: with-id\nretry: 50\n\n".to_vec(),
        ],
    );
    let mut tab = test_tab();
    tab.set_fetch_backend(backend);
    run(
        &mut tab,
        "const es = new EventSource('/sse'); \
         let opens = 0; let errs = 0; const msgs = []; \
         es.onopen = () => opens++; \
         es.onerror = () => errs++; \
         es.onmessage = (e) => msgs.push(e.data + '#' + e.lastEventId); \
         es.addEventListener('custom', (e) => msgs.push('custom:' + e.data)); \
         setTimeout(() => { es.close(); globalThis.__r = opens + '|' + errs + '|' + msgs.slice(0, 3).join(','); }, 400);",
    );
    let report = read_str(&mut tab, "__r");
    let parts: Vec<&str> = report.split('|').collect();
    assert_eq!(parts.len(), 3);
    let opens: u32 = parts[0].parse().unwrap();
    let errs: u32 = parts[1].parse().unwrap();
    assert!(opens >= 2, "expected a reconnect (opens={opens})");
    assert!(errs >= 1, "expected an error event (errs={errs})");
    assert_eq!(parts[2], "hello#,custom:world,with-id#42");
    // The reconnect sends the last event id back.
    let requests = requests.lock().unwrap();
    assert!(requests.len() >= 2, "expected a reconnect fetch");
    let second = &requests[1];
    assert!(
        second
            .headers
            .iter()
            .any(|(n, v)| n == "Last-Event-ID" && v == "42"),
        "reconnect must send Last-Event-ID: 42 (headers: {:?})",
        second.headers
    );
}

#[test]
fn location_hash_setter_requests_navigation() {
    // `#section`: a fragment-only change goes through
    // `request_navigation`; the renderer takes the same-document
    // path for it (in-place entry update, scroll, `hashchange`).
    let (mut tab, log) = test_tab_with_log();
    run(&mut tab, "location.hash = '#section';");
    assert_eq!(
        log.lock().unwrap().navigation_requests,
        vec![("https://example.com/#section".to_string(), false),]
    );
    // No leading `#` — the setter adds it.
    let (mut tab, log) = test_tab_with_log();
    run(&mut tab, "location.hash = 'plain';");
    assert_eq!(
        log.lock().unwrap().navigation_requests,
        vec![("https://example.com/#plain".to_string(), false),]
    );
    // Setting the fragment to its current value is a no-op: the
    // document has no fragment, so `hash = ''` records nothing.
    let (mut tab, log) = test_tab_with_log();
    run(&mut tab, "location.hash = '';");
    assert!(log.lock().unwrap().navigation_requests.is_empty());
}

#[test]
fn location_search_pathname_setters_navigate() {
    let (mut tab, log) = test_tab_with_log();
    run(
        &mut tab,
        "location.search = '?q=1'; location.pathname = '/other';",
    );
    assert_eq!(
        log.lock().unwrap().navigation_requests,
        vec![
            ("https://example.com/?q=1".to_string(), false),
            ("https://example.com/other".to_string(), false),
        ]
    );
    // No-op when nothing changes: no query to remove.
    let (mut tab, log) = test_tab_with_log();
    run(&mut tab, "location.search = '';");
    assert!(log.lock().unwrap().navigation_requests.is_empty());
}

/// Round 3 (record 88): host-boundary benchmark. Times the JS→Rust
/// DOM crossing itself — a tight JS loop over one binding call — so a
/// boundary change can be measured instead of guessed. Pure-JS loop
/// first (engine-only floor), then the three hottest crossings:
/// `getElementById` (index lookup + wrapper cache hit),
/// `getAttribute` (string out of the host), and `textContent`
/// (string out of the host). Timings print to stderr (visible with
/// `--nocapture`); the test asserts only correctness + generous
/// completion bounds, so it stays green on slow CI runners.
#[test]
fn host_boundary_benchmark_reports_timing() {
    use std::time::Instant;
    // Pure JS: the engine-only floor for a 100k-iteration loop.
    let mut tab = test_tab();
    let start = Instant::now();
    run(
        &mut tab,
        "let acc = 0; for (let i = 0; i < 100000; i++) { acc += i; } globalThis.__acc = acc;",
    );
    let pure_ms = start.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(read_num(&mut tab, "__acc"), 4999950000.0);

    // getElementById: full crossing, wrapper identity-cache hit.
    let mut tab = test_tab();
    let start = Instant::now();
    run(
        &mut tab,
        "let el = null; for (let i = 0; i < 100000; i++) { el = document.getElementById('para'); } globalThis.__el = el;",
    );
    let by_id_ms = start.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(read_str(&mut tab, "__el.textContent"), "Hello");
    assert!(read_bool(
        &mut tab,
        "__el === document.getElementById('para')"
    ));

    // getAttribute: string crossing out of the host.
    let mut tab = test_tab();
    let start = Instant::now();
    run(
        &mut tab,
        "const el = document.getElementById('para'); let n = 0; for (let i = 0; i < 100000; i++) { if (el.getAttribute('id') === 'para') n++; } globalThis.__n = n;",
    );
    let attr_ms = start.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(read_num(&mut tab, "__n"), 100000.0);

    // textContent: string crossing out of the host.
    let mut tab = test_tab();
    let start = Instant::now();
    run(
        &mut tab,
        "const el = document.getElementById('para'); let n = 0; for (let i = 0; i < 100000; i++) { if (el.textContent === 'Hello') n++; } globalThis.__n = n;",
    );
    let text_ms = start.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(read_num(&mut tab, "__n"), 100000.0);

    // Probes to attribute the getElementById cost: `document.body`
    // (getter + cached wrap, no string arg, no index lookup),
    // `tagName` (getter, string out, no wrap at all), and a hoisted
    // `getElementById` (method lookup once, `.call` per iteration).
    let mut tab = test_tab();
    let start = Instant::now();
    run(
        &mut tab,
        "let b = null; for (let i = 0; i < 100000; i++) { b = document.body; } globalThis.__b = b;",
    );
    let body_ms = start.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(read_str(&mut tab, "__b.tagName"), "BODY");

    let mut tab = test_tab();
    let start = Instant::now();
    run(
        &mut tab,
        "const el = document.getElementById('para'); let n = 0; for (let i = 0; i < 100000; i++) { if (el.tagName === 'P') n++; } globalThis.__n = n;",
    );
    let tag_ms = start.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(read_num(&mut tab, "__n"), 100000.0);

    let mut tab = test_tab();
    let start = Instant::now();
    run(
        &mut tab,
        "const f = document.getElementById; let el = null; for (let i = 0; i < 100000; i++) { el = f.call(document, 'para'); } globalThis.__el = el;",
    );
    let hoisted_ms = start.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(read_str(&mut tab, "__el.textContent"), "Hello");

    eprintln!(
        "[pluto host-bench] pure-JS 100k loop: {pure_ms:.1}ms; getElementById x100k: {by_id_ms:.1}ms ({:.0}ns/call over pure); getAttribute x100k: {attr_ms:.1}ms; textContent x100k: {text_ms:.1}ms; document.body x100k: {body_ms:.1}ms; tagName x100k: {tag_ms:.1}ms; hoisted getElementById x100k: {hoisted_ms:.1}ms",
        (by_id_ms - pure_ms) * 10.0,
    );

    // JS-side calibration for the wrapper-lookup cost: the cached
    // `wrap_node` path used to go through `Map.prototype.get` via a
    // JS call (`map_get`); it now reads the wrappers object with a
    // single property get (Round 3, record 88). These two probes
    // are the calibration that motivated the switch: in JS the two
    // reads cost the same, so the gap was the Rust-side call
    // machinery around `Map.prototype.get`, not the Map itself.
    let mut tab = test_tab();
    let start = Instant::now();
    run(
        &mut tab,
        "const m = new Map(); m.set(1, {x: 1}); let v = null; for (let i = 0; i < 100000; i++) { v = m.get(1); } globalThis.__v = v.x;",
    );
    let map_get_ms = start.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(read_num(&mut tab, "__v"), 1.0);
    let mut tab = test_tab();
    let start = Instant::now();
    run(
        &mut tab,
        "const o = { '1': {x: 1} }; let v = null; for (let i = 0; i < 100000; i++) { v = o[1]; } globalThis.__v = v.x;",
    );
    let obj_get_ms = start.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(read_num(&mut tab, "__v"), 1.0);
    eprintln!(
        "[pluto host-bench] JS Map.get x100k: {map_get_ms:.1}ms; JS obj[1] x100k: {obj_get_ms:.1}ms",
    );
}

/// Record 91, Bug A: the shape of jQuery 1.9.1's
/// support-detection IIFE — `document.createDocumentFragment`
/// with `appendChild`, deep `cloneNode`, and the `on*` /
/// `attributes[c].expando` event-bubbling check — must run
/// without throwing so `$` gets defined. Before the fix it
/// threw "TypeError: not a function" (no
/// `createDocumentFragment`) and then "cannot read property
/// 'onsubmit' of undefined" (no `Element.attributes`). Small
/// stand-in for the real jQuery file, not a vendored copy.
#[test]
fn jquery_support_shape_defines_dollar_in_hosted_realm() {
    let mut tab = test_tab();
    let shape = r#"(function () {
            var input = document.createElement("input");
            input.setAttribute("type", "radio");
            input.value = "t";
            input.setAttribute("checked", "t");
            input.setAttribute("name", "t");
            var frag = document.createDocumentFragment();
            frag.appendChild(input);
            var checkClone = frag.cloneNode(true).cloneNode(true).lastChild.checked;
            var div = document.createElement("div");
            for (var f in { submit: true, change: true, focusin: true }) {
                var c = "on" + f;
                div.setAttribute(c, "t");
                var bubbles = c in window || div.attributes[c].expando === false;
            }
            void checkClone;
            void bubbles;
            window.$ = function () { return 1; };
        })();"#;
    tab.eval_script(shape, "jquery-support-shape.js").unwrap();
    tab.run_until_idle().unwrap();
    assert!(
        tab.script_errors().is_empty(),
        "support shape must not throw: {:?}",
        tab.script_errors()
    );
    assert_eq!(read_str(&mut tab, "typeof $"), "function");
}

/// Record 91, Bug A: `document.createDocumentFragment` and
/// `Element.attributes` were unimplemented, which made jQuery
/// 1.9.1 throw at init. Pins the API shapes jQuery needs: a
/// nodeType-11 fragment with working `appendChild` /
/// `cloneNode`, and a NamedNodeMap-shaped `attributes` with
/// named + indexed access, `item` / `getNamedItem`, and
/// Attr-shaped entries.
#[test]
fn document_create_document_fragment_and_attributes() {
    let mut tab = test_tab();
    assert_eq!(
        read_str(&mut tab, "typeof document.createDocumentFragment"),
        "function"
    );
    assert_eq!(
        read_num(
            &mut tab,
            "(function(){var f=document.createDocumentFragment();return f.nodeType;})()"
        ),
        11.0
    );
    assert_eq!(
        read_str(
            &mut tab,
            "(function(){try{var f=document.createDocumentFragment();var d=document.createElement('div');f.appendChild(d);var c=f.cloneNode(true);return typeof c;}catch(e){return 'THREW:'+String(e);}})()"
        ),
        "object"
    );
    assert_eq!(
        read_str(
            &mut tab,
            "(function(){var d=document.createElement('div');return typeof d.attributes;})()"
        ),
        "object"
    );
    assert_eq!(
        read_str(
            &mut tab,
            "(function(){var d=document.createElement('div');d.setAttribute('onsubmit','t');return d.attributes['onsubmit'].value;})()"
        ),
        "t"
    );
    assert_eq!(
        read_str(
            &mut tab,
            "(function(){var d=document.createElement('div');d.setAttribute('onsubmit','t');return typeof d.attributes['onsubmit'].expando;})()"
        ),
        "undefined"
    );
    assert_eq!(
        read_num(
            &mut tab,
            "(function(){var d=document.createElement('div');d.setAttribute('id','a');d.setAttribute('class','b');return d.attributes.length;})()"
        ),
        2.0
    );
    assert_eq!(
        read_str(
            &mut tab,
            "(function(){var d=document.createElement('div');d.setAttribute('id','a');return d.attributes.item(0).name;})()"
        ),
        "id"
    );
    assert_eq!(
        read_str(
            &mut tab,
            "(function(){var d=document.createElement('div');d.setAttribute('id','a');return d.attributes.getNamedItem('id').value;})()"
        ),
        "a"
    );
    assert!(
        tab.script_errors().is_empty(),
        "fragment/attributes probes must not throw: {:?}",
        tab.script_errors()
    );
}

// ------------------------------------------------------------------ record 101
//
// JS round: the mutation + tree-position DOM family, per-origin
// `navigator.userAgent`, and `XMLHttpRequest` on the fetch stream
// backend. Audit: `Element.remove()` (11 uses), `contains()` /
// `compareDocumentPosition()` (12), `createComment` (needed by
// jQuery's support shape alongside `createDocumentFragment`), and
// XHR (14 — the single most-called missing API in the audit
// sample, used by jQuery's `$.ajax` on every legacy page).

/// Record 101: `Element.remove()` detaches the node; removing a
/// detached node is a no-op, not a throw.
#[test]
fn record101_remove_detaches_node() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "var p = document.getElementById('para'); \
         p.remove(); \
         globalThis.__connected = p.isConnected; \
         globalThis.__appKids = document.getElementById('app').childNodes.length; \
         var d = document.createElement('span'); d.remove(); \
         globalThis.__ok = true;",
    );
    assert!(!read_bool(&mut tab, "__connected"));
    assert_eq!(read_num(&mut tab, "__appKids"), 1.0);
    assert!(read_bool(&mut tab, "__ok"));
}

/// Record 101: `append` / `before` / `after` / `replaceWith`
/// accept nodes and strings, and splice in document order.
#[test]
fn record101_append_before_after_replace_with() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "var list = document.getElementById('list'); \
         var zero = document.createElement('li'); zero.textContent = 'zero'; \
         list.append(zero); \
         var mid = document.createElement('li'); mid.textContent = 'mid'; \
         list.childNodes[1].before(mid); \
         var after = document.createElement('li'); after.textContent = 'after'; \
         list.childNodes[1].after(after); \
         var rep = document.createElement('li'); rep.textContent = 'REP'; \
         list.childNodes[3].replaceWith(rep); \
         list.childNodes[0].before('X'); \
         globalThis.__t = list.textContent; \
         globalThis.__n = list.childNodes.length;",
    );
    assert_eq!(read_str(&mut tab, "__t"), "XonemidafterREPthreezero");
    assert_eq!(read_num(&mut tab, "__n"), 7.0);
}

/// Record 101: `insertAdjacentElement` / `insertAdjacentText` at
/// all four positions; an empty text is a no-op; a bad position is
/// a `SyntaxError`.
#[test]
fn record101_insert_adjacent_element_and_text() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "var app = document.getElementById('app'); \
         var s = document.createElement('span'); s.textContent = 'S'; \
         app.insertAdjacentElement('beforeend', s); \
         app.insertAdjacentText('afterbegin', 'T'); \
         app.insertAdjacentText('beforeend', ''); \
         var bad = null; \
         try { app.insertAdjacentElement('sideways', s); } catch (e) { bad = e.name; } \
         globalThis.__t = app.textContent; \
         globalThis.__bad = bad; \
         globalThis.__n = app.childNodes.length;",
    );
    assert_eq!(read_str(&mut tab, "__t"), "THelloClickS");
    assert_eq!(read_str(&mut tab, "__bad"), "SyntaxError");
    // afterbegin text + p + button + beforeend span: 4 child nodes.
    assert_eq!(read_num(&mut tab, "__n"), 4.0);

    let mut tab = test_tab();
    run(
        &mut tab,
        "var p = document.getElementById('para'); \
         var x = document.createElement('b'); x.textContent = 'X'; \
         p.insertAdjacentElement('beforebegin', x); \
         var y = document.createElement('b'); y.textContent = 'Y'; \
         p.insertAdjacentElement('afterend', y); \
         globalThis.__t = document.getElementById('app').textContent;",
    );
    assert_eq!(read_str(&mut tab, "__t"), "XHelloYClick");
}

/// Record 101: `contains()` and `compareDocumentPosition()` with
/// the Chrome bit values (disconnected = 35).
#[test]
fn record101_contains_and_compare_document_position() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "var app = document.getElementById('app'); \
         var para = document.getElementById('para'); \
         var btn = document.getElementById('btn'); \
         var list = document.getElementById('list'); \
         globalThis.__r = [ \
           app.contains(para), app.contains(app), para.contains(app), app.contains(null), \
           app.compareDocumentPosition(para), para.compareDocumentPosition(app), \
           para.compareDocumentPosition(btn), btn.compareDocumentPosition(para), \
           para.compareDocumentPosition(para), \
           para.compareDocumentPosition(list), \
           app.compareDocumentPosition(document.createElement('div')), \
         ].join('|');",
    );
    assert_eq!(
        read_str(&mut tab, "__r"),
        "true|true|false|false|20|10|4|2|0|4|35"
    );
}

/// Record 101: `isConnected` and `getRootNode()` (document for
/// in-tree nodes, the node itself when detached), plus
/// `hasChildNodes()`.
#[test]
fn record101_is_connected_and_get_root_node() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "var para = document.getElementById('para'); \
         var d = document.createElement('div'); \
         globalThis.__r = [ \
           para.isConnected, d.isConnected, \
           para.getRootNode().nodeType, d.getRootNode() === d, \
           para.hasChildNodes(), d.hasChildNodes(), \
         ].join('|');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "true|false|9|true|true|false");
}

/// Record 101: `normalize()` merges adjacent text nodes and
/// drops empty ones, recursively.
#[test]
fn record101_normalize_merges_text() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "var d = document.createElement('div'); \
         d.appendChild(document.createTextNode('he')); \
         d.appendChild(document.createTextNode('llo')); \
         d.appendChild(document.createTextNode('')); \
         d.appendChild(document.createTextNode(' world')); \
         d.normalize(); \
         globalThis.__n = d.childNodes.length; \
         globalThis.__t = d.textContent;",
    );
    assert_eq!(read_num(&mut tab, "__n"), 1.0);
    assert_eq!(read_str(&mut tab, "__t"), "hello world");
}

/// Record 101: `document.createComment()` (nodeType 8),
/// `getAttributeNames()` in document order, and
/// `toggleAttribute()` (plain and forced).
#[test]
fn record101_create_comment_and_attribute_names() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "var c = document.createComment('note'); \
         var app = document.getElementById('app'); \
         globalThis.__r = [c.nodeType, c.nodeName, c.data, c.isConnected].join('|'); \
         globalThis.__names = app.getAttributeNames().join(','); \
         globalThis.__t1 = app.toggleAttribute('hidden'); \
         globalThis.__t2 = app.toggleAttribute('hidden'); \
         globalThis.__t3 = app.toggleAttribute('hidden', true); \
         globalThis.__has = app.hasAttribute('hidden');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "8|#comment|note|false");
    assert_eq!(read_str(&mut tab, "__names"), "id,class");
    assert!(read_bool(&mut tab, "__t1"));
    assert!(!read_bool(&mut tab, "__t2"));
    assert!(read_bool(&mut tab, "__t3"));
    assert!(read_bool(&mut tab, "__has"));
}

/// Record 101: `navigator.userAgent` is a live getter that follows
/// the document URL — the catalog Chrome claim on google.com (the
/// record-95 wire-UA scope; derived from `pluto_net` below, not a
/// hardcoded version, so a catalog bump cannot stale this test),
/// `Pluto/<version>` everywhere else. Before the fix
/// it was a frozen constant, so Google's JS saw the Pluto string
/// even while the wire carried Chrome's.
#[test]
fn record101_navigator_user_agent_per_origin() {
    let mut tab = test_tab();
    assert_eq!(
        read_str(&mut tab, "navigator.userAgent"),
        format!("Pluto/{}", env!("CARGO_PKG_VERSION"))
    );
    let host = tab.dom_host().expect("test tab has a host");
    host.borrow_mut()
        .set_document_url("https://www.google.com/search?q=rust");
    assert_eq!(
        read_str(&mut tab, "navigator.userAgent"),
        pluto_net::user_agent_for_url(
            "https://www.google.com/search?q=rust"
        )
    );
    host.borrow_mut().set_document_url("https://example.com/");
    assert_eq!(
        read_str(&mut tab, "navigator.userAgent"),
        format!("Pluto/{}", env!("CARGO_PKG_VERSION"))
    );
}

/// Stage 1D: JS identity coherence, derived from the
/// claimed UA string itself so it holds under EVERY UA
/// profile/mode (run it with `PLUTO_UA_PROFILE=linux-firefox`
/// or `PLUTO_UA_MODE=firefox` to pin the Firefox shape):
/// `userAgentData` exists exactly for Chrome/Edge/Pluto
/// claims and reads `undefined` for Firefox/Safari/CriOS/
/// FxiOS; brands + `uaFullVersion`/`fullVersionList` carry
/// the real version from the UA (never `0.0.0.0`); `vendor`
/// matches the claim; language matches the wire
/// `Accept-Language` source; `plugins`/`mimeTypes` are
/// empty PluginArray/MimeTypeArray shapes (no throw, no
/// fake PDF plugins) with `pdfViewerEnabled === false`.
/// Re-checked after a per-origin flip to google.com, where
/// the Pluto profile claims Chrome.
#[test]
fn stage1d_navigator_identity_coherence() {
    let mut tab = test_tab();
    run(
        &mut tab,
        r#"
        window.__coherence = function () {
          var ua = navigator.userAgent, fails = [];
          function check(cond, label) {
            if (!cond) fails.push(label);
          }
          var chrome = /Chrome\/([\d.]+)/.exec(ua);
          var edge = /Edg\/([\d.]+)/.exec(ua);
          var pluto = /Pluto\/([\d.]+)/.exec(ua);
          var hasUad = !!(chrome || edge || pluto);
          check('userAgentData' in navigator, 'uad-in');
          check(hasUad ? !!navigator.userAgentData
            : navigator.userAgentData === undefined,
            'uad-presence:' + ua);
          var vendor = (chrome || edge || /CriOS\//.test(ua))
            ? 'Google Inc.'
            : (/Firefox\/|FxiOS\/|Pluto\//.test(ua)
              ? '' : 'Apple Computer, Inc.');
          check(navigator.vendor === vendor,
            'vendor:' + navigator.vendor + ' ua:' + ua);
          check(navigator.language === 'en-US' &&
            navigator.languages.join(',') === 'en-US,en',
            'language');
          check(navigator.pdfViewerEnabled === false, 'pdf');
          check(!!navigator.plugins &&
            navigator.plugins.length === 0 &&
            navigator.plugins.item(0) === null &&
            navigator.plugins.namedItem('x') === null &&
            typeof navigator.plugins.refresh === 'function',
            'plugins');
          check(Object.prototype.toString.call(
              navigator.plugins) === '[object PluginArray]',
            'plugins-tag');
          check(navigator.plugins instanceof PluginArray,
            'plugins-instanceof');
          check(!!navigator.mimeTypes &&
            navigator.mimeTypes.length === 0 &&
            navigator.mimeTypes.item(0) === null &&
            navigator.mimeTypes.namedItem('text/html') === null,
            'mimeTypes');
          check(Object.prototype.toString.call(
              navigator.mimeTypes) === '[object MimeTypeArray]',
            'mime-tag');
          check(navigator.mimeTypes instanceof MimeTypeArray,
            'mime-instanceof');
          check([...navigator.plugins].length === 0 &&
            [...navigator.mimeTypes].length === 0, 'iterable');
          if (hasUad) {
            var full = (edge || chrome || pluto)[1];
            var brands = navigator.userAgentData.brands;
            check(brands.some(function (b) {
              return b.version === full.split('.')[0];
            }), 'brand-major:' + JSON.stringify(brands));
            check(!brands.some(function (b) {
              return /Firefox|Safari/.test(b.brand);
            }), 'brand-family');
            window.__full = 'pending';
            window.__expectedFull = full;
            navigator.userAgentData.getHighEntropyValues(
              ['uaFullVersion', 'fullVersionList']
            ).then(function (v) {
              window.__full = v.uaFullVersion + '|' +
                v.fullVersionList.map(function (b) {
                  return b.brand + '=' + b.version;
                }).join(',');
            });
          } else {
            window.__full = 'none';
            window.__expectedFull = '';
          }
          return fails.length ? fails.join(';') : 'ok';
        };
        "#,
    );
    for url in [
        None,
        Some("https://www.google.com/search?q=rust"),
        Some("https://example.com/"),
    ] {
        if let Some(url) = url {
            let host = tab.dom_host().expect("test tab has a host");
            host.borrow_mut().set_document_url(url);
        }
        assert_eq!(
            read_str(&mut tab, "window.__coherence()"),
            "ok",
            "identity coherence at {url:?}"
        );
        run(&mut tab, "");
        let full = read_str(&mut tab, "window.__full");
        let expected = read_str(&mut tab, "window.__expectedFull");
        if expected.is_empty() {
            assert_eq!(full, "none", "no UA-CH at {url:?}");
        } else {
            assert!(
                full.starts_with(&format!("{expected}|")),
                "uaFullVersion is the real claimed version at {url:?}: {full}"
            );
            assert!(
                !full.contains("=0.0.0.0"),
                "fullVersionList never fabricates 0.0.0.0 at {url:?}: {full}"
            );
        }
    }
}

/// Record 101: XHR GET round trip — readyState sequence 1,2,3,4,
/// `load` + `loadend` (no `error`), status, headers, response
/// text, JSON `response`, and the resolved `responseURL`. The
/// `timeout = 1000` also pins the timer cancellation: if the
/// timer were not cancelled on completion, `run_until_idle`
/// would sleep the full second instead of returning at once.
#[test]
fn record101_xhr_get_round_trip() {
    let (backend, requests) = FakeBackend::ok(r#"{"ok":true}"#);
    let mut tab = test_tab();
    tab.set_fetch_backend(backend);
    run(
        &mut tab,
        "window.__states = []; window.__events = []; \
         var xhr = new XMLHttpRequest(); window.__xhr = xhr; \
         xhr.onreadystatechange = function () { window.__states.push(xhr.readyState); }; \
         xhr.onload = function () { window.__events.push('load'); }; \
         xhr.onerror = function () { window.__events.push('error'); }; \
         xhr.onloadend = function () { window.__events.push('loadend'); }; \
         xhr.timeout = 1000; \
         xhr.open('GET', '/api/data'); \
         xhr.setRequestHeader('X-Custom', 'yes'); \
         xhr.responseType = 'json'; \
         xhr.send();",
    );
    assert_eq!(read_str(&mut tab, "__states.join(',')"), "1,2,3,4");
    assert_eq!(read_str(&mut tab, "__events.join(',')"), "load,loadend");
    assert_eq!(read_num(&mut tab, "__xhr.status"), 200.0);
    assert_eq!(read_str(&mut tab, "__xhr.statusText"), "OK");
    assert_eq!(
        read_str(
            &mut tab,
            "(function () { try { return __xhr.responseText; } catch (e) { return e.name; } })()"
        ),
        "InvalidStateError"
    );
    assert!(read_bool(&mut tab, "__xhr.response.ok"));
    assert_eq!(
        read_str(&mut tab, "__xhr.responseURL"),
        "https://example.com/api/data"
    );
    assert_eq!(
        read_str(&mut tab, "__xhr.getResponseHeader('x-test')"),
        "yes"
    );
    assert_eq!(
        read_str(&mut tab, "__xhr.getAllResponseHeaders()"),
        "content-type: application/json\r\nx-test: yes\r\n"
    );
    assert_eq!(read_num(&mut tab, "XMLHttpRequest.DONE"), 4.0);
    assert!(read_bool(
        &mut tab,
        "window.__xhr instanceof XMLHttpRequest"
    ));
    let reqs = requests.lock().unwrap();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].url, "https://example.com/api/data");
    assert_eq!(reqs[0].method, "GET");
    assert!(
        reqs[0]
            .headers
            .iter()
            .any(|(n, v)| n.eq_ignore_ascii_case("x-custom") && v == "yes")
    );
}

/// Record 101: XHR POST with a `FormData` body — the body is
/// multipart/form-data (R1 REST round; was URL-encoded) and the
/// content type is set for the caller.
#[test]
fn record101_xhr_post_form_data() {
    let (backend, requests) = FakeBackend::ok("ok");
    let mut tab = test_tab();
    tab.set_fetch_backend(backend);
    run(
        &mut tab,
        "var fd = new FormData(); \
         fd.append('a', '1'); fd.append('b', 'two words'); \
         var xhr = new XMLHttpRequest(); window.__xhr = xhr; \
         xhr.open('POST', '/submit'); \
         xhr.send(fd);",
    );
    assert_eq!(read_num(&mut tab, "__xhr.status"), 200.0);
    let reqs = requests.lock().unwrap();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].method, "POST");
    assert_eq!(
        reqs[0]
            .body
            .as_ref()
            .map(|b| String::from_utf8_lossy(b).into_owned()),
        Some(
            "------plutoFormBoundary7MA4YWxkTrZu0gW\r\n\
             Content-Disposition: form-data; name=\"a\"\r\n\r\n1\r\n\
             ------plutoFormBoundary7MA4YWxkTrZu0gW\r\n\
             Content-Disposition: form-data; name=\"b\"\r\n\r\n\
             two words\r\n\
             ------plutoFormBoundary7MA4YWxkTrZu0gW--\r\n"
                .to_string(),
        )
    );
    assert!(
        reqs[0]
            .headers
            .iter()
            .any(|(n, v)| n.eq_ignore_ascii_case("content-type")
                && v == "multipart/form-data; boundary=----plutoFormBoundary7MA4YWxkTrZu0gW")
    );
}

/// Record 101: a network failure fires `error` + `loadend` (no
/// `load`), leaves status 0 and readyState 4.
#[test]
fn record101_xhr_network_error_fires_error() {
    let mut tab = test_tab();
    tab.set_fetch_backend(FakeBackend::failing(FetchError::Network(
        "connection refused".to_string(),
    )));
    run(
        &mut tab,
        "window.__states = []; window.__events = []; \
         var xhr = new XMLHttpRequest(); window.__xhr = xhr; \
         xhr.onreadystatechange = function () { window.__states.push(xhr.readyState); }; \
         xhr.onload = function () { window.__events.push('load'); }; \
         xhr.onerror = function () { window.__events.push('error'); }; \
         xhr.onloadend = function () { window.__events.push('loadend'); }; \
         xhr.open('GET', '/down'); \
         xhr.send();",
    );
    assert_eq!(read_str(&mut tab, "__states.join(',')"), "1,4");
    assert_eq!(read_str(&mut tab, "__events.join(',')"), "error,loadend");
    assert_eq!(read_num(&mut tab, "__xhr.status"), 0.0);
    assert_eq!(read_num(&mut tab, "__xhr.readyState"), 4.0);
}

/// Record 101: `abort()` after `send()` resets readyState to 0,
/// fires `abort` + `loadend`, and the late stream events are
/// dropped — no `load`, no state 4.
#[test]
fn record101_xhr_abort_resets_and_fires() {
    let (backend, _) = FakeBackend::ok("hello");
    let mut tab = test_tab();
    tab.set_fetch_backend(backend);
    run(
        &mut tab,
        "window.__states = []; window.__events = []; \
         var xhr = new XMLHttpRequest(); window.__xhr = xhr; \
         xhr.onreadystatechange = function () { window.__states.push(xhr.readyState); }; \
         xhr.onabort = function () { window.__events.push('abort'); }; \
         xhr.onload = function () { window.__events.push('load'); }; \
         xhr.onloadend = function () { window.__events.push('loadend'); }; \
         xhr.open('GET', '/slow'); \
         xhr.send(); \
         xhr.abort();",
    );
    assert_eq!(read_str(&mut tab, "__states.join(',')"), "1,0");
    assert_eq!(read_str(&mut tab, "__events.join(',')"), "abort,loadend");
    assert_eq!(read_num(&mut tab, "__xhr.readyState"), 0.0);
}

/// A backend that records the request and never answers — the
/// XHR timeout is the only way the request ever finishes.
struct HangingBackend;

impl FetchBackend for HangingBackend {
    fn document_origin(&self) -> Option<Origin> {
        None
    }

    fn start_fetch(&self, _request: FetchRequest, _done: mpsc::Sender<FetchCompletion>) {
        // Never sends: the request hangs until the XHR timeout fires.
    }
}

/// Record 101: a 1 ms timeout on a hanging request fires
/// `timeout` + `loadend` and finishes the request (readyState 4,
/// status 0). Before the fix there was no timeout at all — the
/// request would hang until the tab died.
#[test]
fn record101_xhr_timeout_fires_and_finishes() {
    let mut tab = test_tab();
    tab.set_fetch_backend(std::sync::Arc::new(HangingBackend));
    run(
        &mut tab,
        "window.__events = []; \
         var xhr = new XMLHttpRequest(); window.__xhr = xhr; \
         xhr.timeout = 1; \
         xhr.ontimeout = function () { window.__events.push('timeout'); }; \
         xhr.onloadend = function () { window.__events.push('loadend'); }; \
         xhr.open('GET', '/hang'); \
         xhr.send();",
    );
    assert_eq!(read_num(&mut tab, "__xhr.readyState"), 4.0);
    assert_eq!(read_str(&mut tab, "__events.join(',')"), "timeout,loadend");
    assert_eq!(read_num(&mut tab, "__xhr.status"), 0.0);
}

/// Record 101: the invalid-state throws — send / setRequestHeader
/// before `open()`, sync `open()`, a document responseType
/// (accepted since R1; responseXML null until the R2 parser),
/// a bad method, a forbidden method. Failed opens leave the
/// request in its previous state (OPENED here).
#[test]
fn record101_xhr_invalid_states_throw() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "var xhr = new XMLHttpRequest(); \
         function attempt(fn) { try { fn(); return 'no-throw'; } catch (e) { return e.name; } } \
         window.__r = [ \
           attempt(function () { xhr.send(); }), \
           attempt(function () { xhr.setRequestHeader('X-A', 'b'); }), \
           attempt(function () { xhr.open('GET', '/x', false); }), \
         ]; \
         xhr.open('GET', '/x'); \
         window.__r.push(attempt(function () { xhr.responseType = 'document'; })); \
         window.__r.push(attempt(function () { xhr.open('BAD METHOD!', '/x'); })); \
         window.__r.push(attempt(function () { xhr.open('TRACE', '/x'); })); \
         window.__r.push(String(xhr.readyState));",
    );
    assert_eq!(
        read_str(&mut tab, "__r.join('|')"),
        "InvalidStateError|InvalidStateError|InvalidAccessError|no-throw|SyntaxError|SecurityError|1"
    );
}

/// Record 101, probe (ignored — the real jQuery bytes live
/// outside the repo, under `PLUTO_RECORD101_DIR`, defaulting to
/// the record-91 archive): the real jQuery 1.9.1 `$.ajax` drives
/// Pluto's XHR end to end — `onreadystatechange` + `status` +
/// `getAllResponseHeaders` + `responseText` + `JSON.parse` — the
/// exact call pattern every legacy page uses. Before this round
/// there was no `XMLHttpRequest` at all, so `$.ajax` could not
/// run.
#[test]
#[ignore]
fn record101_jquery_ajax_probe() {
    let dir = std::env::var("PLUTO_RECORD101_DIR").unwrap_or_else(|_| {
        let home = std::env::var("HOME").unwrap_or_default();
        format!("{home}/workspace/pluto-archives/record91")
    });
    let Ok(jquery) = std::fs::read_to_string(format!("{dir}/jquery.js")) else {
        return;
    };
    let (backend, requests) = FakeBackend::ok(r#"{"items":[1,2,3]}"#);
    let mut tab = test_tab();
    tab.set_fetch_backend(backend);
    tab.eval_script(&jquery, "jquery-1.9.1.js").unwrap();
    tab.run_until_idle().unwrap();
    assert!(
        tab.script_errors().is_empty(),
        "jquery init must not throw: {:?}",
        tab.script_errors()
    );
    assert_eq!(read_str(&mut tab, "typeof $"), "function");
    run(
        &mut tab,
        "window.__ajax = null; \
         $.ajax({ \
           url: '/api/items', \
           dataType: 'json', \
           success: function (data) { window.__ajax = data.items.length; }, \
           error: function () { window.__ajax = -1; }, \
         });",
    );
    assert_eq!(read_str(&mut tab, "String(window.__ajax)"), "3");
    assert_eq!(requests.lock().unwrap().len(), 1);
    assert!(tab.script_errors().is_empty());
}

/// Record 102 audit probe (ignored): print the typeof / presence of
/// every API candidate in the hosted realm, so the round can verify
/// each gap is real before fixing it. Run with `-- --ignored`.
#[test]
#[ignore]
fn record102_audit_probe() {
    let mut tab = test_tab();
    let probe = r#"
            const d = document.createElement('div');
            const names = [
                ['div.clientWidth', typeof d.clientWidth],
                ['div.clientHeight', typeof d.clientHeight],
                ['div.scrollWidth', typeof d.scrollWidth],
                ['div.scrollHeight', typeof d.scrollHeight],
                ['div.scrollTop', typeof d.scrollTop],
                ['div.scrollLeft', typeof d.scrollLeft],
                ['div.offsetTop', typeof d.offsetTop],
                ['div.offsetLeft', typeof d.offsetLeft],
                ['div.offsetParent', typeof d.offsetParent],
                ['div.offsetWidth', typeof d.offsetWidth],
                ['div.innerText', typeof d.innerText],
                ['div.scrollTo', typeof d.scrollTo],
                ['div.scrollIntoView', typeof d.scrollIntoView],
                ['window.scrollTo', typeof window.scrollTo],
                ['window.postMessage', typeof window.postMessage],
                ['window.open', typeof window.open],
                ['navigator.onLine', typeof navigator.onLine],
                ['Blob', typeof Blob],
                ['structuredClone', typeof structuredClone],
                ['document.getSelection', typeof document.getSelection],
                ['document.createRange', typeof document.createRange],
                ['URL.createObjectURL', typeof URL.createObjectURL],
            ];
            names.map(([n, t]) => n + '=' + t).join('\n')
        "#;
    let out = read_str(&mut tab, probe);
    eprintln!("RECORD102 AUDIT:\n{out}");
}

/// Record 108: a fresh range is collapsed at the document.
#[test]
fn record108_range_defaults() {
    let mut tab = test_tab();
    run(
        &mut tab,
        r#"
            const r = document.createRange();
            window.__a = (r.startContainer === document) + '|' + r.startOffset + '|' + r.endOffset + '|' + r.collapsed + '|' + r.toString() + '|' + (r.commonAncestorContainer === document);
        "#,
    );
    assert_eq!(read_str(&mut tab, "window.__a"), "true|0|0|true||true");
}

/// Record 108: setStart / setEnd + toString on one text node.
#[test]
fn record108_range_set_and_to_string() {
    let mut tab = test_tab();
    run(
        &mut tab,
        r#"
            const text = document.getElementById('para').firstChild;
            const r = document.createRange();
            r.setStart(text, 1);
            r.setEnd(text, 4);
            window.__a = r.toString() + '|' + r.startOffset + '|' + r.endOffset + '|' + r.collapsed + '|' + (r.startContainer === text);
        "#,
    );
    assert_eq!(read_str(&mut tab, "window.__a"), "ell|1|4|false|true");
}

/// Record 108: a range spanning two text nodes, and the
/// normalisation when a new boundary crosses the other end.
#[test]
fn record108_range_spanning_text() {
    let mut tab = test_tab();
    run(
        &mut tab,
        r#"
            const div = document.createElement('div');
            const t1 = document.createTextNode('Hello ');
            const t2 = document.createTextNode('world');
            div.appendChild(t1);
            div.appendChild(t2);
            document.body.appendChild(div);
            const r = document.createRange();
            r.setStart(t1, 0);
            r.setEnd(t2, 5);
            window.__a = r.toString();
            r.setStart(t2, 3);
            window.__b = r.startOffset + '|' + r.endOffset + '|' + r.collapsed + '|' + r.toString();
            r.setEnd(t1, 2);
            window.__c = r.collapsed + '|' + r.toString();
        "#,
    );
    assert_eq!(read_str(&mut tab, "window.__a"), "Hello world");
    assert_eq!(read_str(&mut tab, "window.__b"), "3|5|false|ld");
    assert_eq!(read_str(&mut tab, "window.__c"), "true|");
}

/// Record 108: commonAncestorContainer inside one text node
/// and across two elements.
#[test]
fn record108_range_common_ancestor() {
    let mut tab = test_tab();
    run(
        &mut tab,
        r#"
            const para = document.getElementById('para');
            const text = para.firstChild;
            const r1 = document.createRange();
            r1.setStart(text, 1);
            r1.setEnd(text, 3);
            window.__a = (r1.commonAncestorContainer === text);
            const btn = document.getElementById('btn');
            const r2 = document.createRange();
            r2.setStart(text, 0);
            r2.setEnd(btn.firstChild, 2);
            window.__b = (r2.commonAncestorContainer === document.getElementById('app'));
        "#,
    );
    assert!(read_bool(&mut tab, "window.__a"));
    assert!(read_bool(&mut tab, "window.__b"));
}

/// Record 108: cloneContents leaves the original alone,
/// deleteContents removes the text, extractContents moves it.
#[test]
fn record108_range_clone_delete_extract() {
    let mut tab = test_tab();
    run(
        &mut tab,
        r#"
            const para = document.getElementById('para');
            const text = para.firstChild;
            const r = document.createRange();
            r.setStart(text, 1);
            r.setEnd(text, 4);
            const frag = r.cloneContents();
            window.__a = frag.textContent + '|' + para.textContent;
            r.deleteContents();
            window.__b = para.textContent;
            const r2 = document.createRange();
            r2.setStart(para.firstChild, 0);
            r2.setEnd(para.firstChild, 1);
            const frag2 = r2.extractContents();
            window.__c = frag2.textContent + '|' + para.textContent;
        "#,
    );
    assert_eq!(read_str(&mut tab, "window.__a"), "ell|Hello");
    assert_eq!(read_str(&mut tab, "window.__b"), "Ho");
    assert_eq!(read_str(&mut tab, "window.__c"), "H|o");
}

/// Record 108: insertNode splits the text at the boundary;
/// surroundContents wraps the selection; a partially
/// selected non-text node throws BadBoundaryPointsError.
#[test]
fn record108_range_insert_surround() {
    let mut tab = test_tab();
    run(
        &mut tab,
        r#"
            const para = document.getElementById('para');
            const text = para.firstChild;
            const r = document.createRange();
            r.setStart(text, 2);
            r.setEnd(text, 2);
            const b = document.createElement('b');
            b.textContent = 'X';
            r.insertNode(b);
            window.__a = para.textContent;
            window.__b = para.childNodes.length + '|' + para.childNodes[1].nodeName;
            const r2 = document.createRange();
            r2.setStart(para.childNodes[2], 0);
            r2.setEnd(para.childNodes[2], 2);
            const i = document.createElement('i');
            r2.surroundContents(i);
            window.__c = para.textContent;
            window.__d = para.childNodes[2].nodeName + '|' + para.childNodes[2].textContent;
            const r3 = document.createRange();
            r3.setStart(b.firstChild, 0);
            r3.setEnd(para.childNodes[3], 1);
            try { r3.surroundContents(document.createElement('u')); window.__e = 'no-throw'; } catch (e) { window.__e = e.name; }
        "#,
    );
    assert_eq!(read_str(&mut tab, "window.__a"), "HeXllo");
    assert_eq!(read_str(&mut tab, "window.__b"), "3|B");
    assert_eq!(read_str(&mut tab, "window.__c"), "HeXllo");
    assert_eq!(read_str(&mut tab, "window.__d"), "I|ll");
    assert_eq!(read_str(&mut tab, "window.__e"), "BadBoundaryPointsError");
}

/// Record 108: compareBoundaryPoints + the Range constants.
#[test]
fn record108_range_compare_boundary_points() {
    let mut tab = test_tab();
    run(
        &mut tab,
        r#"
            const text = document.getElementById('para').firstChild;
            const r1 = document.createRange();
            r1.setStart(text, 1);
            r1.setEnd(text, 4);
            const r2 = document.createRange();
            r2.setStart(text, 2);
            r2.setEnd(text, 3);
            window.__a = [Range.START_TO_START, Range.START_TO_END, Range.END_TO_END, Range.END_TO_START].join(',');
            window.__b = [r1.compareBoundaryPoints(0, r2), r1.compareBoundaryPoints(1, r2), r1.compareBoundaryPoints(2, r2), r1.compareBoundaryPoints(3, r2)].join(',');
            window.__c = [r2.compareBoundaryPoints(0, r1), r1.compareBoundaryPoints(0, r1)].join(',');
        "#,
    );
    assert_eq!(read_str(&mut tab, "window.__a"), "0,1,2,3");
    assert_eq!(read_str(&mut tab, "window.__b"), "-1,-1,1,1");
    assert_eq!(read_str(&mut tab, "window.__c"), "1,0");
}

/// Record 108: selectNode / selectNodeContents.
#[test]
fn record108_range_select_node() {
    let mut tab = test_tab();
    run(
        &mut tab,
        r#"
            const para = document.getElementById('para');
            const app = document.getElementById('app');
            const r = document.createRange();
            r.selectNode(para);
            window.__a = (r.startContainer === app) + '|' + r.startOffset + '|' + r.endOffset;
            r.selectNodeContents(para);
            window.__b = (r.startContainer === para) + '|' + r.startOffset + '|' + r.endOffset + '|' + r.toString();
        "#,
    );
    assert_eq!(read_str(&mut tab, "window.__a"), "true|0|1");
    assert_eq!(read_str(&mut tab, "window.__b"), "true|0|1|Hello");
}

/// Record 108: collapse + cloneRange independence.
#[test]
fn record108_range_collapse_clone() {
    let mut tab = test_tab();
    run(
        &mut tab,
        r#"
            const text = document.getElementById('para').firstChild;
            const r = document.createRange();
            r.setStart(text, 1);
            r.setEnd(text, 4);
            const c = r.cloneRange();
            window.__a = (c !== r) + '|' + c.toString() + '|' + (c.startContainer === text);
            c.collapse(true);
            window.__b = c.collapsed + '|' + c.toString() + '|' + r.toString();
            r.collapse(false);
            window.__c = r.startOffset + '|' + r.endOffset;
        "#,
    );
    assert_eq!(read_str(&mut tab, "window.__a"), "true|ell|true");
    assert_eq!(read_str(&mut tab, "window.__b"), "true||ell");
    assert_eq!(read_str(&mut tab, "window.__c"), "4|4");
}

/// Record 108: out-of-range offsets and non-nodes throw the
/// right DOMException names.
#[test]
fn record108_range_invalid_boundary() {
    let mut tab = test_tab();
    run(
        &mut tab,
        r#"
            const text = document.getElementById('para').firstChild;
            const r = document.createRange();
            const names = [];
            try { r.setStart(text, 99); } catch (e) { names.push(e.name); }
            try { r.setStart({}, 0); } catch (e) { names.push(e.name); }
            try { r.setStart(text, -1); } catch (e) { names.push(e.name); }
            try { r.selectNode(document); } catch (e) { names.push(e.name); }
            window.__a = names.join(',');
        "#,
    );
    assert_eq!(
        read_str(&mut tab, "window.__a"),
        "IndexSizeError,TypeError,IndexSizeError,InvalidNodeTypeError"
    );
}

/// Record 108: the selection is a singleton, empty at first.
#[test]
fn record108_selection_basics() {
    let mut tab = test_tab();
    run(
        &mut tab,
        r#"
            const s1 = window.getSelection();
            const s2 = document.getSelection();
            const s3 = window.getSelection();
            window.__a = (s1 === s2) + '|' + (s1 === s3) + '|' + s1.rangeCount + '|' + s1.type + '|' + s1.isCollapsed + '|' + s1.toString() + '|' + (s1.anchorNode === null);
        "#,
    );
    assert_eq!(
        read_str(&mut tab, "window.__a"),
        "true|true|0|None|true||true"
    );
}

/// Record 108: collapse / extend, direction, collapseToEnd.
#[test]
fn record108_selection_collapse_extend() {
    let mut tab = test_tab();
    run(
        &mut tab,
        r#"
            const s = window.getSelection();
            const text = document.getElementById('para').firstChild;
            s.collapse(text, 1);
            s.extend(text, 4);
            window.__a = s.toString() + '|' + s.rangeCount + '|' + s.anchorOffset + '|' + s.focusOffset + '|' + s.type + '|' + s.direction + '|' + s.isCollapsed;
            s.extend(text, 0);
            window.__b = s.toString() + '|' + s.direction + '|' + s.anchorOffset + '|' + s.focusOffset;
            s.collapseToEnd();
            window.__c = s.anchorOffset + '|' + s.isCollapsed + '|' + s.type;
        "#,
    );
    assert_eq!(
        read_str(&mut tab, "window.__a"),
        "ell|1|1|4|Range|forward|false"
    );
    assert_eq!(read_str(&mut tab, "window.__b"), "H|backward|1|0");
    assert_eq!(read_str(&mut tab, "window.__c"), "1|true|Caret");
}

/// Record 108: addRange / getRangeAt identity / removeRange /
/// removeAllRanges.
#[test]
fn record108_selection_add_remove_ranges() {
    let mut tab = test_tab();
    run(
        &mut tab,
        r#"
            const s = window.getSelection();
            const text = document.getElementById('para').firstChild;
            const r1 = document.createRange();
            r1.setStart(text, 0);
            r1.setEnd(text, 2);
            const r2 = document.createRange();
            r2.setStart(text, 2);
            r2.setEnd(text, 5);
            s.addRange(r1);
            window.__a = s.rangeCount + '|' + (s.getRangeAt(0) === r1) + '|' + s.toString();
            s.addRange(r2);
            window.__b = s.rangeCount + '|' + (s.getRangeAt(1) === r2) + '|' + s.toString();
            s.removeRange(r1);
            window.__c = s.rangeCount + '|' + (s.getRangeAt(0) === r2) + '|' + s.toString();
            try { s.getRangeAt(5); window.__d = 'no-throw'; } catch (e) { window.__d = e.name; }
            s.removeAllRanges();
            window.__e = s.rangeCount + '|' + s.type;
        "#,
    );
    assert_eq!(read_str(&mut tab, "window.__a"), "1|true|He");
    assert_eq!(read_str(&mut tab, "window.__b"), "2|true|Hello");
    assert_eq!(read_str(&mut tab, "window.__c"), "1|true|llo");
    assert_eq!(read_str(&mut tab, "window.__d"), "IndexSizeError");
    assert_eq!(read_str(&mut tab, "window.__e"), "0|None");
}

/// Record 108: selectAllChildren + containsNode (full and
/// partial).
#[test]
fn record108_selection_select_all_children_contains() {
    let mut tab = test_tab();
    run(
        &mut tab,
        r#"
            const s = window.getSelection();
            const para = document.getElementById('para');
            const btn = document.getElementById('btn');
            s.selectAllChildren(para);
            window.__a = s.toString() + '|' + s.rangeCount;
            window.__b = [s.containsNode(para), s.containsNode(para.firstChild), s.containsNode(btn), s.containsNode(document.getElementById('list'))].join(',');
            window.__c = s.containsNode(document.getElementById('app'));
            window.__d = s.containsNode(document.getElementById('app'), true);
        "#,
    );
    assert_eq!(read_str(&mut tab, "window.__a"), "Hello|1");
    assert_eq!(read_str(&mut tab, "window.__b"), "true,true,false,false");
    assert!(!read_bool(&mut tab, "window.__c"));
    assert!(read_bool(&mut tab, "window.__d"));
}

/// Record 108: deleteFromDocument removes the selected text
/// and collapses the selection to the start.
#[test]
fn record108_selection_delete_from_document() {
    let mut tab = test_tab();
    run(
        &mut tab,
        r#"
            const s = window.getSelection();
            const para = document.getElementById('para');
            const text = para.firstChild;
            const r = document.createRange();
            r.setStart(text, 1);
            r.setEnd(text, 4);
            s.addRange(r);
            s.deleteFromDocument();
            window.__a = para.textContent + '|' + s.isCollapsed + '|' + s.anchorOffset;
        "#,
    );
    assert_eq!(read_str(&mut tab, "window.__a"), "Ho|true|1");
}

/// Record 108: range rects come back through the geometry
/// path (the test host reports a 100x50 box per node).
#[test]
fn record108_range_rects() {
    let mut tab = test_tab();
    run(
        &mut tab,
        r#"
            const text = document.getElementById('para').firstChild;
            const r = document.createRange();
            r.setStart(text, 0);
            r.setEnd(text, 5);
            const rect = r.getBoundingClientRect();
            window.__a = [typeof rect.x, typeof rect.width, rect.width, rect.height].join(',');
            const rects = r.getClientRects();
            window.__b = rects.length + '|' + rects[0].width;
        "#,
    );
    assert_eq!(read_str(&mut tab, "window.__a"), "number,number,100,50");
    assert_eq!(read_str(&mut tab, "window.__b"), "1|100");
}

/// Record 108: setStartBefore / setEndAfter + setBaseAndExtent
/// (backward direction).
#[test]
fn record108_range_set_before_after() {
    let mut tab = test_tab();
    run(
        &mut tab,
        r#"
            const para = document.getElementById('para');
            const app = document.getElementById('app');
            const r = document.createRange();
            r.setStartBefore(para);
            r.setEndAfter(para);
            window.__a = (r.startContainer === app) + '|' + r.startOffset + '|' + r.endOffset + '|' + r.toString();
            const s = window.getSelection();
            s.setBaseAndExtent(para.firstChild, 4, para.firstChild, 1);
            window.__b = s.toString() + '|' + s.direction + '|' + s.anchorOffset + '|' + s.focusOffset;
        "#,
    );
    assert_eq!(read_str(&mut tab, "window.__a"), "true|0|1|Hello");
    assert_eq!(read_str(&mut tab, "window.__b"), "ell|backward|4|1");
}

/// Record 108: a rangy-style "select the word at the offset"
/// helper, then wrap the word — the shape real libraries use.
#[test]
fn record108_real_script_select_word() {
    let mut tab = test_tab();
    run(
        &mut tab,
        r#"
            function selectWord(node, offset) {
              const text = node.data;
              let s = offset, e = offset;
              while (s > 0 && /\S/.test(text[s - 1])) s--;
              while (e < text.length && /\S/.test(text[e])) e++;
              const r = document.createRange();
              r.setStart(node, s);
              r.setEnd(node, e);
              return r;
            }
            const text = document.getElementById('para').firstChild;
            const r = selectWord(text, 2);
            const sel = window.getSelection();
            sel.addRange(r);
            window.__a = sel.toString() + '|' + r.startOffset + '|' + r.endOffset;
            const b = document.createElement('b');
            r.surroundContents(b);
            window.__b = document.getElementById('para').innerHTML;
        "#,
    );
    assert_eq!(read_str(&mut tab, "window.__a"), "Hello|0|5");
    assert_eq!(read_str(&mut tab, "window.__b"), "<b>Hello</b>");
}

#[test]
fn record129_onclick_handler_runs_and_blocks_activation() {
    // Record 129: `el.onclick = fn` must register a listener, so
    // the handler's preventDefault / type morph is seen by click
    // activation; a disabled checkbox has no activation at all.
    let mut tab = test_tab();
    tab.eval_script(
        "const cb = document.createElement('input'); \
         document.body.appendChild(cb); \
         cb.type = 'checkbox'; \
         globalThis.__handlerRan = false; \
         cb.onclick = (ev) => { globalThis.__handlerRan = true; cb.type = 'date'; ev.preventDefault(); }; \
         cb.dispatchEvent(new MouseEvent('click', { cancelable: true })); \
         const morphed = (__handlerRan === true && cb.checked === false && cb.type === 'date'); \
         const dis = document.createElement('input'); \
         document.body.appendChild(dis); \
         dis.type = 'checkbox'; dis.disabled = true; dis.click(); \
         globalThis.__r = morphed + '|' + (dis.checked === false);",
        "test.js",
    ).unwrap();
    tab.run_until_idle().unwrap();
    assert_eq!(
        tab.eval_value("globalThis.__r").unwrap(),
        JsValue::String("true|true".to_string())
    );
}

#[test]
fn record129_window_event_replaceable_survives_dispatch() {
    // Record 129: a script-replaced `window.event` must not be
    // taken over by a dispatch, during or after.
    let mut tab = test_tab();
    tab.eval_script(
        "window.event = 'foo'; \
         const target = document.createElement('div'); \
         document.body.appendChild(target); \
         globalThis.__during = 'unset'; globalThis.__fired = false; \
         target.addEventListener('click', () => { globalThis.__during = window.event; globalThis.__fired = true; }); \
         target.dispatchEvent(new Event('click')); \
         globalThis.__r = (__during === 'foo') + '|' + (__fired === true) + '|' + (window.event === 'foo');",
        "test.js",
    ).unwrap();
    tab.run_until_idle().unwrap();
    assert_eq!(
        tab.eval_value("globalThis.__r").unwrap(),
        JsValue::String("true|true|true".to_string())
    );
}

#[test]
fn record129_legacy_canceled_microtask_sees_restored_state() {
    // Record 129: a microtask queued by a click handler must run
    // AFTER the dispatch completes — so after the canceled-activation
    // steps restore the pre-click state. No microtask checkpoint
    // runs between listeners (DOM "inner invoke").
    let mut tab = test_tab();
    tab.eval_script(
        "const input = document.createElement('input'); \
         input.type = 'checkbox'; input.disabled = true; \
         globalThis.__order = []; \
         input.onclick = (ev) => { __order.push('handler:' + input.checked); ev.preventDefault(); queueMicrotask(() => { __order.push('microtask:' + input.checked); }); }; \
         input.dispatchEvent(new MouseEvent('click', { cancelable: true })); \
         __order.push('after:' + input.checked);",
        "test.js",
    ).unwrap();
    tab.run_until_idle().unwrap();
    assert_eq!(
        tab.eval_value("globalThis.__order.join(',')").unwrap(),
        JsValue::String("handler:true,after:false,microtask:false".to_string())
    );
}

#[test]
fn record129_text_and_comment_constructors() {
    // Record 129: `new Text(data)` / `new Comment(data)` are
    // real constructors (the WPT click tests use `new Text(...)`
    // as a dispatch target); called without `new` they throw.
    let mut tab = test_tab();
    tab.eval_script(
        "const t = new Text('hello'); \
         const c = new Comment('note'); \
         const e = document.createElement('div'); e.appendChild(t); \
         let threw = false; try { Text('x'); } catch (err) { threw = err instanceof TypeError; } \
         globalThis.__r = (t.nodeType === 3 && t.data === 'hello' && t instanceof Text \
           && c.nodeType === 8 && c.data === 'note' && c instanceof Comment \
           && e.textContent === 'hello' && threw);",
        "test.js",
    )
    .unwrap();
    tab.run_until_idle().unwrap();
    assert!(read_bool(&mut tab, "__r"));
}

#[test]
fn record155_crypto_get_random_values() {
    // Record 155: `crypto.getRandomValues` fills integer typed
    // arrays from the OS RNG, returns the same array, rejects
    // float/DataView/plain arguments with TypeMismatchError and
    // oversize arrays with QuotaExceededError. `randomUUID` is a
    // well-formed v4 UUID. Two fills differ (32 random bytes
    // colliding is not a plausible flake).
    let mut tab = test_tab();
    run(
        &mut tab,
        "const a = new Uint8Array(32); const r = crypto.getRandomValues(a); \
         const b = new Uint8Array(32); crypto.getRandomValues(b); \
         const i32 = new Int32Array(4); crypto.getRandomValues(i32); \
         const sub = new Uint8Array(new ArrayBuffer(8), 2, 4); crypto.getRandomValues(sub); \
         let typeErr = ''; try { crypto.getRandomValues(new Float64Array(2)); } catch (e) { typeErr = e.name; } \
         let viewErr = ''; try { crypto.getRandomValues(new DataView(new ArrayBuffer(4))); } catch (e) { viewErr = e.name; } \
         let quotaErr = ''; try { crypto.getRandomValues(new Uint8Array(65537)); } catch (e) { quotaErr = e.name; } \
         const uuid = crypto.randomUUID(); \
         globalThis.__r = [r === a, a.some((x) => x !== 0), a.join() !== b.join(), \
           typeErr, viewErr, quotaErr, \
           /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(uuid), \
           typeof crypto.subtle].join('|');",
    );
    assert_eq!(
        read_str(&mut tab, "__r"),
        "true|true|true|TypeMismatchError|TypeMismatchError|QuotaExceededError|true|object"
    );
}

/// Hex helper + async runner shared by the record 164 tests:
/// the script is an async IIFE storing its result (or the
/// rejection name) in `__r`.
const SUBTLE_HELPERS: &str = "const hex = (buf) => [...new Uint8Array(buf)] \
     .map((b) => b.toString(16).padStart(2, '0')).join(''); \
   const unhex = (s) => new Uint8Array(s.match(/../g).map((h) => parseInt(h, 16))); \
   const enc = { encode: (s) => new Uint8Array([...s].map((c) => c.charCodeAt(0))) }; ";

#[test]
fn record164_subtle_digest_vectors() {
    // Record 164: `crypto.subtle.digest` matches the published
    // SHA-1/SHA-256 digests of "abc"; an unknown algorithm
    // rejects NotSupportedError (promise rejection, not a
    // synchronous throw).
    let mut tab = test_tab();
    run(
        &mut tab,
        &format!(
            "{SUBTLE_HELPERS} \
             (async () => {{ \
               const sha256 = await crypto.subtle.digest('SHA-256', enc.encode('abc')); \
               const sha1 = await crypto.subtle.digest({{ name: 'sha-1' }}, enc.encode('abc')); \
               let err = ''; \
               try {{ await crypto.subtle.digest('MD5', enc.encode('abc')); }} \
               catch (e) {{ err = e.name; }} \
               globalThis.__r = [hex(sha256), hex(sha1), err, \
                 sha256 instanceof ArrayBuffer].join('|'); \
             }})().catch((e) => {{ globalThis.__r = 'ERR:' + e.name + ':' + e.message; }});"
        ),
    );
    assert_eq!(
        read_str(&mut tab, "__r"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad|\
         a9993e364706816aba3e25717850c26c9cd0d89d|NotSupportedError|true"
    );
}

#[test]
fn record164_subtle_aes_gcm_and_cbc() {
    // Record 164: AES-GCM matches the NIST zero-key vector,
    // decrypts back, and a tampered ciphertext rejects
    // OperationError. AES-CBC matches SP 800-38A's first block
    // (plus PKCS#7 padding block) and round-trips. A key
    // without the decrypt usage rejects InvalidAccessError; a
    // non-extractable key refuses export.
    let mut tab = test_tab();
    run(
        &mut tab,
        &format!(
            "{SUBTLE_HELPERS} \
             (async () => {{ \
               const zero = new Uint8Array(16); const iv12 = new Uint8Array(12); \
               const gcm = await crypto.subtle.importKey('raw', zero, \
                 {{ name: 'AES-GCM' }}, false, ['encrypt', 'decrypt']); \
               const ct = await crypto.subtle.encrypt( \
                 {{ name: 'AES-GCM', iv: iv12 }}, gcm, zero); \
               const pt = await crypto.subtle.decrypt( \
                 {{ name: 'AES-GCM', iv: iv12 }}, gcm, ct); \
               const bad = new Uint8Array(ct.slice(0)); bad[0] ^= 1; \
               let tamper = ''; \
               try {{ await crypto.subtle.decrypt({{ name: 'AES-GCM', iv: iv12 }}, gcm, bad); }} \
               catch (e) {{ tamper = e.name; }} \
               const encOnly = await crypto.subtle.importKey('raw', zero, \
                 {{ name: 'AES-GCM' }}, false, ['encrypt']); \
               let usage = ''; \
               try {{ await crypto.subtle.decrypt({{ name: 'AES-GCM', iv: iv12 }}, encOnly, ct); }} \
               catch (e) {{ usage = e.name; }} \
               let exportErr = ''; \
               try {{ await crypto.subtle.exportKey('raw', gcm); }} \
               catch (e) {{ exportErr = e.name; }} \
               const cbcKey = await crypto.subtle.importKey('raw', \
                 unhex('2b7e151628aed2a6abf7158809cf4f3c'), \
                 {{ name: 'AES-CBC' }}, true, ['encrypt', 'decrypt']); \
               const cbcIv = unhex('000102030405060708090a0b0c0d0e0f'); \
               const cbcCt = await crypto.subtle.encrypt( \
                 {{ name: 'AES-CBC', iv: cbcIv }}, cbcKey, \
                 unhex('6bc1bee22e409f96e93d7e117393172a')); \
               const cbcPt = await crypto.subtle.decrypt( \
                 {{ name: 'AES-CBC', iv: cbcIv }}, cbcKey, cbcCt); \
               globalThis.__r = [hex(ct), hex(pt), tamper, usage, exportErr, \
                 hex(cbcCt).slice(0, 32), cbcCt.byteLength, hex(cbcPt), \
                 gcm.type, gcm.extractable, gcm.algorithm.name, \
                 gcm.algorithm.length, gcm.usages.join(',')].join('|'); \
             }})().catch((e) => {{ globalThis.__r = 'ERR:' + e.name + ':' + e.message; }});"
        ),
    );
    assert_eq!(
        read_str(&mut tab, "__r"),
        "0388dace60b6a392f328c2b971b2fe78ab6e47d42cec13bdf53a67b21257bddf|\
         00000000000000000000000000000000|OperationError|InvalidAccessError|\
         InvalidAccessError|7649abac8119b246cee98e9b12e9197d|32|\
         6bc1bee22e409f96e93d7e117393172a|secret|false|AES-GCM|128|encrypt,decrypt"
    );
}

#[test]
fn record164_subtle_hmac_and_jwk() {
    // Record 164: HMAC-SHA-256 matches RFC 4231 test case 1,
    // verify accepts the real signature and rejects a flipped
    // one. generateKey + JWK export/import round-trips an
    // AES-GCM key (same ciphertext from the re-imported key);
    // spki export of a symmetric key rejects NotSupportedError.
    let mut tab = test_tab();
    run(
        &mut tab,
        &format!(
            "{SUBTLE_HELPERS} \
             (async () => {{ \
               const hmac = await crypto.subtle.importKey('raw', \
                 new Uint8Array(20).fill(0x0b), \
                 {{ name: 'HMAC', hash: 'SHA-256' }}, false, ['sign', 'verify']); \
               const sig = await crypto.subtle.sign('HMAC', hmac, enc.encode('Hi There')); \
               const good = await crypto.subtle.verify('HMAC', hmac, sig, enc.encode('Hi There')); \
               const flipped = new Uint8Array(sig.slice(0)); flipped[0] ^= 1; \
               const bad = await crypto.subtle.verify('HMAC', hmac, flipped, enc.encode('Hi There')); \
               const gen = await crypto.subtle.generateKey( \
                 {{ name: 'AES-GCM', length: 256 }}, true, ['encrypt', 'decrypt']); \
               const jwk = await crypto.subtle.exportKey('jwk', gen); \
               const re = await crypto.subtle.importKey('jwk', jwk, \
                 {{ name: 'AES-GCM' }}, false, ['encrypt', 'decrypt']); \
               const iv = new Uint8Array(12).fill(7); \
               const a = await crypto.subtle.encrypt({{ name: 'AES-GCM', iv }}, gen, enc.encode('hello')); \
               const b = await crypto.subtle.encrypt({{ name: 'AES-GCM', iv }}, re, enc.encode('hello')); \
               let spki = ''; \
               try {{ await crypto.subtle.exportKey('spki', gen); }} \
               catch (e) {{ spki = e.name; }} \
               globalThis.__r = [hex(sig), good, bad, jwk.kty, jwk.alg, \
                 hex(a) === hex(b), spki, gen.algorithm.length].join('|'); \
             }})().catch((e) => {{ globalThis.__r = 'ERR:' + e.name + ':' + e.message; }});"
        ),
    );
    assert_eq!(
        read_str(&mut tab, "__r"),
        "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7|\
         true|false|oct|A256GCM|true|NotSupportedError|256"
    );
}

#[test]
fn record164_subtle_derive() {
    // Record 164: HKDF matches RFC 5869 test case 1, PBKDF2
    // matches the published HMAC-SHA-256 vector, and
    // deriveKey produces a working AES-GCM key.
    let mut tab = test_tab();
    run(
        &mut tab,
        &format!(
            "{SUBTLE_HELPERS} \
             (async () => {{ \
               const ikm = await crypto.subtle.importKey('raw', \
                 new Uint8Array(22).fill(0x0b), 'HKDF', false, ['deriveBits']); \
               const okm = await crypto.subtle.deriveBits( \
                 {{ name: 'HKDF', hash: 'SHA-256', \
                    salt: unhex('000102030405060708090a0b0c'), \
                    info: unhex('f0f1f2f3f4f5f6f7f8f9') }}, ikm, 336); \
               const pw = await crypto.subtle.importKey('raw', \
                 enc.encode('password'), 'PBKDF2', false, ['deriveBits', 'deriveKey']); \
               const dk = await crypto.subtle.deriveBits( \
                 {{ name: 'PBKDF2', hash: 'SHA-256', \
                    salt: enc.encode('salt'), iterations: 1 }}, pw, 256); \
               const aes = await crypto.subtle.deriveKey( \
                 {{ name: 'PBKDF2', hash: 'SHA-256', \
                    salt: enc.encode('salt'), iterations: 1000 }}, pw, \
                 {{ name: 'AES-GCM', length: 128 }}, false, ['encrypt', 'decrypt']); \
               const iv = new Uint8Array(12); \
               const ct = await crypto.subtle.encrypt({{ name: 'AES-GCM', iv }}, aes, enc.encode('x')); \
               const pt = await crypto.subtle.decrypt({{ name: 'AES-GCM', iv }}, aes, ct); \
               globalThis.__r = [hex(okm), hex(dk), \
                 String.fromCharCode(...new Uint8Array(pt)), aes.algorithm.name].join('|'); \
             }})().catch((e) => {{ globalThis.__r = 'ERR:' + e.name + ':' + e.message; }});"
        ),
    );
    assert_eq!(
        read_str(&mut tab, "__r"),
        "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865|\
         120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b|x|AES-GCM"
    );
}

#[test]
fn record164_subtle_errors() {
    // Record 164 + round R14: ECDSA generateKey now
    // succeeds (asymmetric depth), wrapKey with fake keys
    // rejects TypeError, empty usages reject SyntaxError, a
    // fake CryptoKey rejects TypeError, and `new CryptoKey()`
    // throws.
    let mut tab = test_tab();
    run(
        &mut tab,
        &format!(
            "{SUBTLE_HELPERS} \
             (async () => {{ \
               const names = []; \
               const attempt = async (p) => {{ \
                 try {{ await p; names.push('ok'); }} catch (e) {{ names.push(e.name); }} \
               }}; \
               await attempt(crypto.subtle.generateKey( \
                 {{ name: 'ECDSA', namedCurve: 'P-256' }}, true, ['sign'])); \
               await attempt(crypto.subtle.wrapKey('raw', {{}}, {{}}, 'AES-GCM')); \
               await attempt(crypto.subtle.generateKey( \
                 {{ name: 'AES-GCM', length: 128 }}, true, [])); \
               await attempt(crypto.subtle.encrypt( \
                 {{ name: 'AES-GCM', iv: new Uint8Array(12) }}, {{}}, enc.encode('x'))); \
               let ctor = ''; \
               try {{ new CryptoKey(); }} catch (e) {{ ctor = e.name; }} \
               globalThis.__r = [...names, ctor, \
                 typeof crypto.subtle.digest].join('|'); \
             }})().catch((e) => {{ globalThis.__r = 'ERR:' + e.name + ':' + e.message; }});"
        ),
    );
    assert_eq!(
        read_str(&mut tab, "__r"),
        "ok|TypeError|SyntaxError|TypeError|TypeError|function"
    );
}

#[test]
fn record155_device_pixel_ratio() {
    // Record 155: `window.devicePixelRatio` exists, defaults to
    // 1, and tracks the ratio the worker writes (page zoom).
    let mut tab = test_tab();
    assert_eq!(read_num(&mut tab, "window.devicePixelRatio"), 1.0);
    tab.set_device_pixel_ratio(1.5);
    assert_eq!(read_num(&mut tab, "devicePixelRatio"), 1.5);
    tab.set_device_pixel_ratio(0.0);
    assert_eq!(read_num(&mut tab, "devicePixelRatio"), 1.5);
}

#[test]
fn record155_create_html_document() {
    // Record 155: `document.implementation.createHTMLDocument`
    // returns a real detached document: its own
    // html/head/body/title, usable as a scratch tree, and the
    // tab's document is untouched by writes to it.
    let mut tab = test_tab();
    run(
        &mut tab,
        "const doc = document.implementation.createHTMLDocument('Scratch'); \
         const bare = document.implementation.createHTMLDocument(); \
         doc.body.innerHTML = '<p id=\"x\">hi</p>'; \
         const el = doc.createElement('span'); el.textContent = 'yo'; doc.body.appendChild(el); \
         doc.title = 'Changed'; \
         globalThis.__r = [doc.nodeType, doc.documentElement.tagName, doc.head.tagName, \
           doc.body.tagName, bare.title, doc.title, document.title, \
           doc.getElementById('x').textContent, doc.body.textContent, \
           doc !== document, doc.body !== document.body, \
           document.implementation === document.implementation, \
           doc.implementation !== document.implementation, \
           document.implementation.hasFeature('HTML', '2.0')].join('|');",
    );
    assert_eq!(
        read_str(&mut tab, "__r"),
        "9|HTML|HEAD|BODY||Changed|Test Page|hi|hiyo|true|true|true|true|true"
    );
}

#[test]
fn record155_owner_document_and_log_sweep() {
    // Record 155: `Node.ownerDocument` (was `undefined`), plus
    // the log-named gaps verified already present:
    // `location.protocol`, `String/Array.prototype.includes`
    // (QuickJS ES2020) — asserted so the sweep is evidence, not
    // assumption.
    let mut tab = test_tab();
    run(
        &mut tab,
        "const doc = document.implementation.createHTMLDocument(); \
         const inDoc = doc.createElement('div'); \
         const loose = document.createElement('div'); \
         globalThis.__r = [document.ownerDocument, \
           document.body.ownerDocument === document, \
           doc.ownerDocument, doc.body.ownerDocument === doc, \
           inDoc.ownerDocument === doc, loose.ownerDocument === document, \
           location.protocol, 'abc'.includes('b'), [1,2].includes(2)].join('|');",
    );
    assert_eq!(
        read_str(&mut tab, "__r"),
        "|true||true|true|true|https:|true|true"
    );
}

// ---------------------------------------------------------- record 165

/// A per-URL fake backend for worker tests: exact-URL routes
/// answer `(status, body)`; anything else is a 404. Records
/// every request (worker script/import/fetch traffic included).
struct RouteBackend {
    routes: HashMap<String, (u16, String)>,
    requests: Arc<Mutex<Vec<FetchRequest>>>,
}

impl RouteBackend {
    fn new(routes: &[(&str, u16, &str)]) -> (Arc<Self>, Arc<Mutex<Vec<FetchRequest>>>) {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let backend = Arc::new(Self {
            routes: routes
                .iter()
                .map(|(url, status, body)| (url.to_string(), (*status, body.to_string())))
                .collect(),
            requests: Arc::clone(&requests),
        });
        (backend, requests)
    }
}

impl FetchBackend for RouteBackend {
    fn document_origin(&self) -> Option<Origin> {
        Some(Origin::from_url("https://example.com/"))
    }

    fn start_fetch(&self, request: FetchRequest, done: mpsc::Sender<FetchCompletion>) {
        let id = request.id;
        let (status, body) = self
            .routes
            .get(&request.url)
            .cloned()
            .unwrap_or((404, "not found".to_string()));
        self.requests.lock().unwrap().push(request);
        let _ = done.send(FetchCompletion {
            id,
            result: Ok(FetchResponse {
                status,
                status_text: if status == 200 { "OK" } else { "Not Found" }.to_string(),
                headers: vec![("content-type".to_string(), "text/javascript".to_string())],
                body: body.into_bytes(),
                response_type: ResponseType::Basic,
            }),
        });
    }
}

fn worker_tab(routes: &[(&str, u16, &str)]) -> (TabJs, Arc<Mutex<Vec<FetchRequest>>>) {
    let mut tab = test_tab();
    let (backend, requests) = RouteBackend::new(routes);
    tab.set_fetch_backend(backend);
    (tab, requests)
}

/// Drive the loop until `expr` (a JS boolean) holds, or panic
/// with the page's `__r` / `__err` for diagnosis.
fn wait_for(tab: &mut TabJs, expr: &str, what: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        tab.run_until_idle().unwrap();
        if read_bool(tab, expr) {
            return;
        }
        if std::time::Instant::now() > deadline {
            panic!(
                "timed out waiting for {what}: __r={:?} __err={:?}",
                tab.eval_value("String(globalThis.__r)").ok(),
                tab.eval_value("String(globalThis.__err)").ok(),
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[test]
fn record165_worker_round_trip_object_and_arraybuffer() {
    // The brief's core proof: spawn from a (fake) network
    // script, round-trip structured data (object + ArrayBuffer,
    // transferred), worker computes and replies.
    let (mut tab, requests) = worker_tab(&[(
        "https://example.com/worker.js",
        200,
        "onmessage = (e) => { \
           const bytes = new Uint8Array(e.data.buf); \
           postMessage({ sum: e.data.n * 2, bytes: Array.from(bytes), \
                         tag: e.data.tag, origin: e.origin }); \
         };",
    )]);
    run(
        &mut tab,
        "globalThis.__r = 'pending'; globalThis.__err = ''; \
         const w = new Worker('/worker.js'); \
         w.onerror = (e) => { globalThis.__err = e.message; }; \
         w.onmessage = (e) => { \
           globalThis.__r = [e.data.sum, e.data.bytes.join('-'), e.data.tag, \
                             e.origin, e instanceof MessageEvent, e.type].join('|'); \
         }; \
         const buf = new Uint8Array([1, 2, 3]).buffer; \
         w.postMessage({ n: 21, tag: 'hi', buf }, [buf]); \
         globalThis.__detached = buf.byteLength;",
    );
    wait_for(&mut tab, "__r !== 'pending'", "worker reply");
    assert_eq!(
        read_str(&mut tab, "__r"),
        "42|1-2-3|hi|https://example.com|true|message"
    );
    assert_eq!(read_num(&mut tab, "__detached"), 0.0, "transfer detaches");
    assert_eq!(read_str(&mut tab, "__err"), "");
    // The script rode the fetch backend as a same-origin GET.
    let reqs = requests.lock().unwrap();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].url, "https://example.com/worker.js");
    assert_eq!(reqs[0].mode, RequestMode::SameOrigin);
}

#[test]
fn record165_worker_queued_message_and_globals() {
    // A message posted before the worker sets its handler
    // queues and is delivered once the handler exists. The
    // worker scope reports itself honestly: self/location/
    // navigator/name, no document/window.
    let (mut tab, _requests) = worker_tab(&[(
        "https://example.com/slow.js",
        200,
        "setTimeout(() => { \
           onmessage = (e) => postMessage([ \
             e.data, name, location.href, location.origin, \
             navigator.userAgent.includes('Pluto/'), \
             typeof document, typeof window, self === globalThis, \
             typeof DedicatedWorkerGlobalScope, typeof Worker, \
             typeof crypto.subtle.digest, typeof structuredClone, \
           ].join('|')); \
         }, 50);",
    )]);
    run(
        &mut tab,
        "globalThis.__r = 'pending'; \
         const w = new Worker('/slow.js', { name: 'greeter' }); \
         w.onmessage = (e) => { globalThis.__r = e.data; }; \
         w.postMessage('early');",
    );
    wait_for(&mut tab, "__r !== 'pending'", "queued message reply");
    assert_eq!(
        read_str(&mut tab, "__r"),
        "early|greeter|https://example.com/slow.js|https://example.com|\
         true|undefined|undefined|true|function|undefined|function|function"
    );
}

#[test]
fn record165_module_worker() {
    let (mut tab, _requests) = worker_tab(&[
        (
            "https://example.com/mod.js",
            200,
            "import { triple } from './dep.js'; \
             addEventListener('message', (e) => postMessage(triple(e.data)));",
        ),
        (
            "https://example.com/dep.js",
            200,
            "export function triple(n) { return n * 3; }",
        ),
    ]);
    run(
        &mut tab,
        "globalThis.__r = 'pending'; globalThis.__err = ''; \
         const w = new Worker('/mod.js', { type: 'module' }); \
         w.onerror = (e) => { globalThis.__err = e.message; }; \
         w.onmessage = (e) => { globalThis.__r = String(e.data); }; \
         w.postMessage(14);",
    );
    wait_for(&mut tab, "__r !== 'pending'", "module worker reply");
    assert_eq!(read_str(&mut tab, "__r"), "42");
    assert_eq!(read_str(&mut tab, "__err"), "");
}

#[test]
fn record165_cross_origin_blocked_blob_and_data_workers() {
    let (mut tab, _requests) = worker_tab(&[]);
    run(
        &mut tab,
        "globalThis.__r = ''; \
         try { new Worker('https://evil.example/w.js'); globalThis.__r += 'no-throw|'; } \
         catch (e) { globalThis.__r += e.name + '|'; } \
         try { new Worker('/w.js', { type: 'weird' }); globalThis.__r += 'no-throw|'; } \
         catch (e) { globalThis.__r += e.name + '|'; } \
         globalThis.__replies = []; \
         const blobUrl = URL.createObjectURL(new Blob( \
           ['onmessage = (e) => postMessage(e.data + 1);'], \
           { type: 'text/javascript' })); \
         const bw = new Worker(blobUrl); \
         bw.onmessage = (e) => { __replies.push('blob:' + e.data); }; \
         bw.postMessage(1); \
         const dw = new Worker('data:text/javascript,' + \
           encodeURIComponent('onmessage = (e) => postMessage(e.data + 2);')); \
         dw.onmessage = (e) => { __replies.push('data:' + e.data); }; \
         dw.postMessage(2);",
    );
    assert_eq!(read_str(&mut tab, "__r"), "SecurityError|TypeError|");
    wait_for(&mut tab, "__replies.length === 2", "blob+data replies");
    assert_eq!(
        read_str(&mut tab, "__replies.sort().join(',')"),
        "blob:2,data:4"
    );
}

#[test]
fn record165_worker_error_events() {
    // Load failure, top-level throw, and handler throw all
    // surface as `error` events; after a handler throw the
    // worker stays alive and answers the next message.
    let (mut tab, _requests) = worker_tab(&[
        (
            "https://example.com/boom.js",
            200,
            "throw new Error('top-level boom');",
        ),
        (
            "https://example.com/flaky.js",
            200,
            "let first = true; \
             onmessage = (e) => { \
               if (first) { first = false; throw new Error('handler boom'); } \
               postMessage('recovered:' + e.data); \
             };",
        ),
    ]);
    run(
        &mut tab,
        "globalThis.__errs = []; globalThis.__r = 'pending'; \
         const missing = new Worker('/missing.js'); \
         missing.onerror = (e) => { __errs.push('missing:' + e.message); }; \
         const boom = new Worker('/boom.js'); \
         boom.onerror = (e) => { __errs.push('boom:' + e.message); }; \
         const flaky = new Worker('/flaky.js'); \
         flaky.onerror = (e) => { __errs.push('flaky:' + e.message); }; \
         flaky.onmessage = (e) => { globalThis.__r = e.data; }; \
         flaky.postMessage('one'); \
         setTimeout(() => flaky.postMessage('two'), 100);",
    );
    wait_for(&mut tab, "__r !== 'pending'", "flaky recovery reply");
    assert_eq!(read_str(&mut tab, "__r"), "recovered:two");
    wait_for(&mut tab, "__errs.length === 3", "three error events");
    let errs = read_str(&mut tab, "__errs.sort().join(';;')");
    assert!(errs.contains("HTTP 404"), "load failure named: {errs}");
    assert!(errs.contains("top-level boom"), "top-level: {errs}");
    assert!(errs.contains("handler boom"), "handler: {errs}");
}

#[test]
fn record165_terminate_stops_busy_worker_tab_responsive() {
    // A worker in an infinite loop must not wedge the tab,
    // and terminate() must actually stop its thread (the
    // interrupt flag aborts the VM mid-loop).
    let (mut tab, _requests) = worker_tab(&[(
        "https://example.com/busy.js",
        200,
        "onmessage = () => { postMessage('spinning'); while (true) {} };",
    )]);
    run(
        &mut tab,
        "globalThis.__r = 'pending'; \
         globalThis.__w = new Worker('/busy.js'); \
         __w.onmessage = (e) => { globalThis.__r = e.data; }; \
         __w.postMessage('go');",
    );
    wait_for(&mut tab, "__r === 'spinning'", "busy worker started");
    assert_eq!(tab.live_worker_count(), 1);
    // The tab realm stays responsive while the worker spins.
    assert_eq!(read_num(&mut tab, "6 * 7"), 42.0);
    run(&mut tab, "__w.terminate();");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while tab.live_worker_count() != 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "terminate did not stop the busy worker thread"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // And the tab still works afterwards.
    assert_eq!(read_num(&mut tab, "1 + 1"), 2.0);
}

#[test]
fn record165_worker_fetch_importscripts_and_close() {
    let (mut tab, _requests) = worker_tab(&[
        (
            "https://example.com/main.js",
            200,
            "importScripts('/lib.js'); \
             onmessage = async (e) => { \
               const resp = await fetch('/data.json'); \
               const data = await resp.json(); \
               postMessage([libValue, resp.status, resp.ok, data.answer].join('|')); \
               close(); \
             };",
        ),
        (
            "https://example.com/lib.js",
            200,
            "globalThis.libValue = 'from-lib';",
        ),
        ("https://example.com/data.json", 200, "{\"answer\": 42}"),
    ]);
    run(
        &mut tab,
        "globalThis.__r = 'pending'; globalThis.__err = ''; \
         const w = new Worker('/main.js'); \
         w.onerror = (e) => { globalThis.__err = e.message; }; \
         w.onmessage = (e) => { globalThis.__r = e.data; }; \
         w.postMessage('go');",
    );
    wait_for(&mut tab, "__r !== 'pending'", "fetch+importScripts reply");
    assert_eq!(read_str(&mut tab, "__r"), "from-lib|200|true|42");
    assert_eq!(read_str(&mut tab, "__err"), "");
    // close() inside the worker ends its thread.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while tab.live_worker_count() != 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "close() did not end the worker thread"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[test]
fn record165_navigation_terminates_workers() {
    let (mut tab, _requests) = worker_tab(&[(
        "https://example.com/busy.js",
        200,
        "onmessage = () => { while (true) {} };",
    )]);
    run(
        &mut tab,
        "const w = new Worker('/busy.js'); w.postMessage('go');",
    );
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert_eq!(tab.live_worker_count(), 1);
    tab.navigate().unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while tab.live_worker_count() != 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "navigation did not terminate the worker"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // The fresh realm has Worker again.
    assert_eq!(read_str(&mut tab, "typeof Worker"), "function");
}

// ---------------------------------------------------------- record 166

use crate::bindings::service_worker::{MemorySwBackend, SwBackend, SwFetchOutcome, SwManager};

/// A mutable per-URL backend for service worker tests: routes
/// carry headers (Service-Worker-Allowed) and can change
/// mid-test (update flow, offline simulation).
type SwRoute = (u16, Vec<(String, String)>, String);
type SwRouteMap = Arc<Mutex<HashMap<String, SwRoute>>>;

struct SwRouteBackend {
    routes: SwRouteMap,
}

impl SwRouteBackend {
    fn new(routes: &[(&str, u16, &str)]) -> (Arc<Self>, SwRouteMap) {
        let map: HashMap<String, SwRoute> = routes
            .iter()
            .map(|(url, status, body)| {
                (
                    url.to_string(),
                    (
                        *status,
                        vec![("content-type".to_string(), "text/javascript".to_string())],
                        body.to_string(),
                    ),
                )
            })
            .collect();
        let routes = Arc::new(Mutex::new(map));
        (
            Arc::new(Self {
                routes: Arc::clone(&routes),
            }),
            routes,
        )
    }
}

impl FetchBackend for SwRouteBackend {
    fn document_origin(&self) -> Option<Origin> {
        Some(Origin::from_url("https://example.com/"))
    }

    fn start_fetch(&self, request: FetchRequest, done: mpsc::Sender<FetchCompletion>) {
        let id = request.id;
        let (status, headers, body) = self
            .routes
            .lock()
            .unwrap()
            .get(&request.url)
            .cloned()
            .unwrap_or((404, Vec::new(), "not found".to_string()));
        let _ = done.send(FetchCompletion {
            id,
            result: Ok(FetchResponse {
                status,
                status_text: if status == 200 { "OK" } else { "Not Found" }.to_string(),
                headers,
                body: body.into_bytes(),
                response_type: ResponseType::Basic,
            }),
        });
    }
}

type SwRoutes = Arc<Mutex<HashMap<String, (u16, Vec<(String, String)>, String)>>>;

/// A tab with a fresh service worker manager (memory backend)
/// and client id 7 at https://example.com/.
fn sw_tab(routes: &[(&str, u16, &str)]) -> (TabJs, Arc<SwManager>, SwRoutes, Arc<MemorySwBackend>) {
    let mut tab = test_tab();
    let (backend, routes) = SwRouteBackend::new(routes);
    tab.set_fetch_backend(backend);
    let memory = Arc::new(MemorySwBackend::new());
    let manager = SwManager::new(Arc::clone(&memory) as Arc<dyn SwBackend>);
    tab.set_service_worker_manager(Arc::clone(&manager));
    tab.set_sw_client(7);
    manager.note_navigation(7, "https://example.com/", None);
    (tab, manager, routes, memory)
}

fn set_route(routes: &SwRoutes, url: &str, status: u16, body: &str) {
    routes.lock().unwrap().insert(
        url.to_string(),
        (
            status,
            vec![("content-type".to_string(), "text/javascript".to_string())],
            body.to_string(),
        ),
    );
}

/// Drive one intercepted fetch through the manager directly
/// (the engine's FetchSource does exactly this).
fn sw_intercept(
    manager: &Arc<SwManager>,
    url: &str,
    destination: pluto_ipc::Destination,
) -> SwFetchOutcome {
    let mut request = pluto_ipc::ResourceRequest::navigate(1, 7, 0, url);
    request.destination = destination;
    let (tx, rx) = mpsc::channel();
    let dispatched = manager.intercept(
        &request,
        Box::new(move |outcome| {
            let _ = tx.send(outcome);
        }),
    );
    if !dispatched {
        return SwFetchOutcome::Fallthrough;
    }
    rx.recv_timeout(std::time::Duration::from_secs(15))
        .expect("service worker replies")
}

#[test]
fn record166_register_install_claim_ready_and_cache() {
    let (mut tab, _manager, _routes, _memory) = sw_tab(&[
        (
            "https://example.com/sw.js",
            200,
            "self.addEventListener('install', (e) => { \
               e.waitUntil(caches.open('v1').then((c) => \
                 c.addAll(['/data.txt', '/page.html']))); \
             }); \
             self.addEventListener('activate', (e) => { \
               e.waitUntil(clients.claim()); \
             });",
        ),
        ("https://example.com/data.txt", 200, "cached-data"),
        ("https://example.com/page.html", 200, "<p>cached page</p>"),
    ]);
    run(
        &mut tab,
        "globalThis.__r = 'pending'; globalThis.__err = ''; \
         globalThis.__states = []; \
         navigator.serviceWorker.addEventListener('controllerchange', () => { \
           globalThis.__states.push('controllerchange'); \
         }); \
         navigator.serviceWorker.register('/sw.js').then(async (reg) => { \
           const ready = await navigator.serviceWorker.ready; \
           const cache = await caches.open('v1'); \
           const hit = await cache.match('/data.txt'); \
           const text = hit ? await hit.text() : 'miss'; \
           const found = await navigator.serviceWorker.getRegistration(); \
           globalThis.__r = [reg.scope, reg.active && reg.active.state, \
             reg.active && reg.active.scriptURL, \
             navigator.serviceWorker.controller && \
               navigator.serviceWorker.controller.state, \
             ready.scope === reg.scope, text, \
             found && found.scope === reg.scope, \
             globalThis.__states.join(',')].join('|'); \
         }).catch((e) => { globalThis.__err = e.name + ':' + e.message; });",
    );
    wait_for(&mut tab, "__r !== 'pending' || __err !== ''", "register");
    assert_eq!(read_str(&mut tab, "__err"), "");
    assert_eq!(
        read_str(&mut tab, "__r"),
        "https://example.com/|activated|https://example.com/sw.js|\
         activated|true|cached-data|true|controllerchange"
    );
}

#[test]
fn record166_fetch_interception_synthetic_cache_fallthrough() {
    let (mut tab, manager, routes, _memory) = sw_tab(&[
        (
            "https://example.com/sw.js",
            200,
            "self.addEventListener('install', (e) => { \
               e.waitUntil(caches.open('v1').then((c) => c.add('/data.txt'))); \
             }); \
             self.addEventListener('activate', (e) => e.waitUntil(clients.claim())); \
             self.addEventListener('fetch', (e) => { \
               const url = new URL(e.request.url); \
               if (url.pathname === '/api') { \
                 e.respondWith(new Response('synthetic', { \
                   status: 201, headers: { 'x-sw': 'yes' } })); \
               } else if (url.pathname === '/data.txt') { \
                 e.respondWith(caches.match(e.request).then((hit) => \
                   hit || fetch(e.request))); \
               } else if (url.pathname === '/boom') { \
                 e.respondWith(Promise.reject(new Error('nope'))); \
               } \
             });",
        ),
        ("https://example.com/data.txt", 200, "cached-data"),
    ]);
    run(
        &mut tab,
        "globalThis.__r = 'pending'; \
         navigator.serviceWorker.register('/sw.js') \
           .then(() => { globalThis.__r = 'registered'; }) \
           .catch((e) => { globalThis.__r = 'err:' + e.message; });",
    );
    wait_for(&mut tab, "__r !== 'pending'", "register");
    assert_eq!(read_str(&mut tab, "__r"), "registered");

    // Synthetic respondWith.
    match sw_intercept(
        &manager,
        "https://example.com/api",
        pluto_ipc::Destination::Fetch,
    ) {
        SwFetchOutcome::Response {
            status,
            headers,
            body,
            ..
        } => {
            assert_eq!(status, 201);
            assert_eq!(String::from_utf8_lossy(&body), "synthetic");
            assert!(headers.iter().any(|(k, v)| k == "x-sw" && v == "yes"));
        }
        other => panic!("expected synthetic response, got {other:?}"),
    }
    // Offline: the network route changes, cache still serves.
    set_route(&routes, "https://example.com/data.txt", 500, "server gone");
    match sw_intercept(
        &manager,
        "https://example.com/data.txt",
        pluto_ipc::Destination::Fetch,
    ) {
        SwFetchOutcome::Response { body, .. } => {
            assert_eq!(String::from_utf8_lossy(&body), "cached-data");
        }
        other => panic!("expected cached response, got {other:?}"),
    }
    // No respondWith: fall through to the network.
    assert!(matches!(
        sw_intercept(
            &manager,
            "https://example.com/other",
            pluto_ipc::Destination::Fetch
        ),
        SwFetchOutcome::Fallthrough
    ));
    // Rejected respondWith: network error.
    assert!(matches!(
        sw_intercept(
            &manager,
            "https://example.com/boom",
            pluto_ipc::Destination::Fetch
        ),
        SwFetchOutcome::Error(_)
    ));
    // Navigation under scope is intercepted too.
    assert!(matches!(
        sw_intercept(
            &manager,
            "https://example.com/api",
            pluto_ipc::Destination::Document
        ),
        SwFetchOutcome::Response { .. }
    ));
}

#[test]
fn record166_update_waits_then_skip_waiting_activates() {
    let v1 = "self.addEventListener('activate', (e) => e.waitUntil(clients.claim())); \
              self.addEventListener('fetch', (e) => { \
                if (new URL(e.request.url).pathname === '/version') \
                  e.respondWith(new Response('v1')); \
              });";
    let v2 = "self.addEventListener('message', (e) => { \
                if (e.data === 'skip') self.skipWaiting(); \
              }); \
              self.addEventListener('fetch', (e) => { \
                if (new URL(e.request.url).pathname === '/version') \
                  e.respondWith(new Response('v2')); \
              });";
    let (mut tab, manager, routes, _memory) = sw_tab(&[("https://example.com/sw.js", 200, v1)]);
    run(
        &mut tab,
        "globalThis.__r = 'pending'; globalThis.__events = []; \
         navigator.serviceWorker.register('/sw.js').then((reg) => { \
           globalThis.__reg = reg; \
           reg.addEventListener('updatefound', () => \
             globalThis.__events.push('updatefound')); \
           navigator.serviceWorker.addEventListener('controllerchange', () => \
             globalThis.__events.push('controllerchange')); \
           globalThis.__r = 'registered'; \
         }).catch((e) => { globalThis.__r = 'err:' + e.message; });",
    );
    wait_for(&mut tab, "__r !== 'pending'", "register v1");
    assert_eq!(read_str(&mut tab, "__r"), "registered");

    // Publish v2 and update: it installs and WAITS (v1 still
    // controls this client).
    set_route(&routes, "https://example.com/sw.js", 200, v2);
    run(
        &mut tab,
        "globalThis.__r = 'pending'; \
         globalThis.__reg.update().then((reg) => { \
           globalThis.__r = [reg.waiting && reg.waiting.state, \
             reg.active && reg.active.state].join('|'); \
         }).catch((e) => { globalThis.__r = 'err:' + e.message; });",
    );
    wait_for(&mut tab, "__r !== 'pending'", "update to v2");
    assert_eq!(read_str(&mut tab, "__r"), "installed|activated");
    match sw_intercept(
        &manager,
        "https://example.com/version",
        pluto_ipc::Destination::Fetch,
    ) {
        SwFetchOutcome::Response { body, .. } => {
            assert_eq!(String::from_utf8_lossy(&body), "v1", "v1 still controls");
        }
        other => panic!("expected v1, got {other:?}"),
    }

    // Tell the waiting worker to skipWaiting: it activates,
    // controllerchange fires, v2 serves.
    run(&mut tab, "globalThis.__reg.waiting.postMessage('skip');");
    wait_for(
        &mut tab,
        "__events.includes('controllerchange')",
        "v2 activation",
    );
    match sw_intercept(
        &manager,
        "https://example.com/version",
        pluto_ipc::Destination::Fetch,
    ) {
        SwFetchOutcome::Response { body, .. } => {
            assert_eq!(String::from_utf8_lossy(&body), "v2");
        }
        other => panic!("expected v2, got {other:?}"),
    }
    assert!(read_bool(&mut tab, "__events.includes('updatefound')"));
}

#[test]
fn record166_unregister_removes_control() {
    let (mut tab, manager, _routes, _memory) = sw_tab(&[(
        "https://example.com/sw.js",
        200,
        "self.addEventListener('activate', (e) => e.waitUntil(clients.claim())); \
         self.addEventListener('fetch', (e) => \
           e.respondWith(new Response('sw')));",
    )]);
    run(
        &mut tab,
        "globalThis.__r = 'pending'; \
         navigator.serviceWorker.register('/sw.js').then(async (reg) => { \
           const before = !!navigator.serviceWorker.controller; \
           const removed = await reg.unregister(); \
           const found = await navigator.serviceWorker.getRegistration(); \
           globalThis.__r = [before, removed, \
             navigator.serviceWorker.controller === null, \
             found === undefined].join('|'); \
         }).catch((e) => { globalThis.__r = 'err:' + e.message; });",
    );
    wait_for(&mut tab, "__r !== 'pending'", "unregister");
    assert_eq!(read_str(&mut tab, "__r"), "true|true|true|true");
    // No interception after unregister, document included.
    assert!(matches!(
        sw_intercept(
            &manager,
            "https://example.com/",
            pluto_ipc::Destination::Document
        ),
        SwFetchOutcome::Fallthrough
    ));
}

#[test]
fn record166_cross_origin_and_scope_rules() {
    let (mut tab, _manager, routes, _memory) = sw_tab(&[
        (
            "https://example.com/app/sw.js",
            200,
            "self.addEventListener('fetch', () => {});",
        ),
        (
            "https://example.com/wide/sw.js",
            200,
            "self.addEventListener('fetch', () => {});",
        ),
    ]);
    // Cross-origin script rejects with SecurityError.
    run(
        &mut tab,
        "globalThis.__r = 'pending'; \
         navigator.serviceWorker.register('https://other.example/sw.js') \
           .then(() => { globalThis.__r = 'registered?!'; }) \
           .catch((e) => { globalThis.__r = e.name; });",
    );
    wait_for(&mut tab, "__r !== 'pending'", "cross-origin register");
    assert_eq!(read_str(&mut tab, "__r"), "SecurityError");

    // Default scope is the script's directory.
    run(
        &mut tab,
        "globalThis.__r = 'pending'; \
         navigator.serviceWorker.register('/app/sw.js') \
           .then((reg) => { globalThis.__r = reg.scope; }) \
           .catch((e) => { globalThis.__r = 'err:' + e.name; });",
    );
    wait_for(&mut tab, "__r !== 'pending'", "default scope");
    assert_eq!(read_str(&mut tab, "__r"), "https://example.com/app/");

    // A scope broader than the script directory rejects...
    run(
        &mut tab,
        "globalThis.__r = 'pending'; \
         navigator.serviceWorker.register('/wide/sw.js', { scope: '/' }) \
           .then(() => { globalThis.__r = 'registered?!'; }) \
           .catch((e) => { globalThis.__r = e.name; });",
    );
    wait_for(&mut tab, "__r !== 'pending'", "broad scope");
    assert_eq!(read_str(&mut tab, "__r"), "SecurityError");

    // ...unless Service-Worker-Allowed widens it.
    routes.lock().unwrap().insert(
        "https://example.com/wide/sw.js".to_string(),
        (
            200,
            vec![
                ("content-type".to_string(), "text/javascript".to_string()),
                ("service-worker-allowed".to_string(), "/".to_string()),
            ],
            "self.addEventListener('fetch', () => {});".to_string(),
        ),
    );
    run(
        &mut tab,
        "globalThis.__r = 'pending'; \
         navigator.serviceWorker.register('/wide/sw.js', { scope: '/' }) \
           .then((reg) => { globalThis.__r = reg.scope; }) \
           .catch((e) => { globalThis.__r = 'err:' + e.name + ':' + e.message; });",
    );
    wait_for(&mut tab, "__r !== 'pending'", "allowed broad scope");
    assert_eq!(read_str(&mut tab, "__r"), "https://example.com/");
}

#[test]
fn record166_cache_storage_page_api() {
    let (mut tab, _manager, _routes, _memory) =
        sw_tab(&[("https://example.com/data.txt", 200, "from-network")]);
    run(
        &mut tab,
        "globalThis.__r = 'pending'; globalThis.__err = ''; \
         (async () => { \
           const cache = await caches.open('pages'); \
           await cache.put('/a.txt', new Response('alpha')); \
           await cache.put('/b.txt?x=1', new Response('beta')); \
           await cache.add('/data.txt'); \
           const a = await (await cache.match('/a.txt')).text(); \
           const b = await (await cache.match('/b.txt', \
             { ignoreSearch: true })).text(); \
           const d = await (await caches.match('/data.txt')).text(); \
           const keys = (await cache.keys()).map((r) => \
             new URL(r.url).pathname).sort().join(','); \
           const all = (await cache.matchAll()).length; \
           const has = await caches.has('pages'); \
           const names = (await caches.keys()).join(','); \
           const deleted = await cache.delete('/a.txt'); \
           const gone = await cache.match('/a.txt'); \
           let putError = ''; \
           try { \
             await cache.put(new Request('/x', { method: 'POST' }), \
               new Response('x')); \
           } catch (e) { putError = e.name; } \
           const dropped = await caches.delete('pages'); \
           globalThis.__r = [a, b, d, keys, all, has, names, deleted, \
             gone === undefined, putError, dropped, \
             await caches.has('pages')].join('|'); \
         })().catch((e) => { globalThis.__err = e.name + ':' + e.message; });",
    );
    wait_for(&mut tab, "__r !== 'pending' || __err !== ''", "cache api");
    assert_eq!(read_str(&mut tab, "__err"), "");
    assert_eq!(
        read_str(&mut tab, "__r"),
        "alpha|beta|from-network|/a.txt,/b.txt,/data.txt|3|true|pages|\
         true|true|TypeError|true|false"
    );
}

#[test]
fn record166_cache_quota_bound() {
    let backend = MemorySwBackend::new();
    let big = vec![0u8; crate::bindings::service_worker::CACHE_QUOTA_BYTES];
    backend
        .cache_put(
            "https://example.com",
            "c",
            crate::bindings::service_worker::CachedResponseData {
                url: "https://example.com/big".to_string(),
                request_headers: Vec::new(),
                status: 200,
                status_text: "OK".to_string(),
                headers: Vec::new(),
                body: big,
            },
        )
        .expect("exactly at quota fits");
    let err = backend.cache_put(
        "https://example.com",
        "c",
        crate::bindings::service_worker::CachedResponseData {
            url: "https://example.com/one-more".to_string(),
            request_headers: Vec::new(),
            status: 200,
            status_text: "OK".to_string(),
            headers: Vec::new(),
            body: vec![1],
        },
    );
    assert_eq!(
        err,
        Err(crate::bindings::service_worker::CacheError::QuotaExceeded)
    );
    // A different origin has its own bound.
    backend
        .cache_put(
            "https://other.example",
            "c",
            crate::bindings::service_worker::CachedResponseData {
                url: "https://other.example/x".to_string(),
                request_headers: Vec::new(),
                status: 200,
                status_text: "OK".to_string(),
                headers: Vec::new(),
                body: vec![1],
            },
        )
        .expect("other origin unaffected");
}

#[test]
fn record166_registration_persists_and_respawns() {
    let (mut tab, _manager, _routes, memory) = sw_tab(&[(
        "https://example.com/sw.js",
        200,
        "self.addEventListener('fetch', (e) => { \
           if (new URL(e.request.url).pathname === '/offline') \
             e.respondWith(new Response('from-persisted-sw')); \
         });",
    )]);
    run(
        &mut tab,
        "globalThis.__r = 'pending'; \
         navigator.serviceWorker.register('/sw.js') \
           .then(() => { globalThis.__r = 'registered'; }) \
           .catch((e) => { globalThis.__r = 'err:' + e.message; });",
    );
    wait_for(&mut tab, "__r !== 'pending'", "register");
    assert_eq!(read_str(&mut tab, "__r"), "registered");
    // The registration persisted with its script source.
    let persisted = memory.load_registrations();
    assert_eq!(persisted.len(), 1);
    assert_eq!(persisted[0].scope, "https://example.com/");
    assert!(persisted[0].active_source.is_some());

    // A fresh manager over the same backend (browser restart)
    // respawns the realm from the persisted source and serves
    // the navigation fetch event.
    let manager2 = SwManager::new(Arc::clone(&memory) as Arc<dyn SwBackend>);
    manager2.note_navigation(9, "https://example.com/offline", None);
    let mut request = pluto_ipc::ResourceRequest::navigate(1, 9, 0, "https://example.com/offline");
    request.destination = pluto_ipc::Destination::Document;
    let (tx, rx) = mpsc::channel();
    assert!(manager2.intercept(
        &request,
        Box::new(move |outcome| {
            let _ = tx.send(outcome);
        })
    ));
    match rx
        .recv_timeout(std::time::Duration::from_secs(15))
        .expect("respawned worker replies")
    {
        SwFetchOutcome::Response { body, .. } => {
            assert_eq!(String::from_utf8_lossy(&body), "from-persisted-sw");
        }
        other => panic!("expected persisted response, got {other:?}"),
    }
}

#[test]
fn record166_client_post_message_round_trip() {
    let (mut tab, _manager, _routes, _memory) = sw_tab(&[(
        "https://example.com/sw.js",
        200,
        "self.addEventListener('activate', (e) => e.waitUntil(clients.claim())); \
         self.addEventListener('message', async (e) => { \
           const all = await clients.matchAll(); \
           e.source.postMessage({ echo: e.data, clients: all.length, \
             url: all[0] && all[0].url }); \
         });",
    )]);
    run(
        &mut tab,
        "globalThis.__r = 'pending'; \
         navigator.serviceWorker.addEventListener('message', (e) => { \
           globalThis.__r = [e.data.echo, e.data.clients, e.data.url, \
             !!e.source].join('|'); \
         }); \
         navigator.serviceWorker.register('/sw.js').then((reg) => { \
           reg.active.postMessage('hello-sw'); \
         }).catch((e) => { globalThis.__r = 'err:' + e.message; });",
    );
    wait_for(&mut tab, "__r !== 'pending'", "message round trip");
    assert_eq!(
        read_str(&mut tab, "__r"),
        "hello-sw|1|https://example.com/|true"
    );
}

#[test]
fn record166_install_failure_rejects_registration() {
    let (mut tab, _manager, _routes, _memory) = sw_tab(&[(
        "https://example.com/sw.js",
        200,
        "self.addEventListener('install', (e) => { \
           e.waitUntil(Promise.reject(new Error('cache fill failed'))); \
         });",
    )]);
    run(
        &mut tab,
        "globalThis.__r = 'pending'; \
         navigator.serviceWorker.register('/sw.js') \
           .then(() => { globalThis.__r = 'registered?!'; }) \
           .catch(async (e) => { \
             const found = await navigator.serviceWorker.getRegistration(); \
             globalThis.__r = e.name + '|' + (found === undefined); \
           });",
    );
    wait_for(&mut tab, "__r !== 'pending'", "install failure");
    assert_eq!(read_str(&mut tab, "__r"), "TypeError|true");
}

// ---------------------------------------------------------- record 169

/// A tab with a document origin and a fresh in-memory
/// IndexedDB backend (shared with the caller so a second tab
/// can model another realm over the same profile).
fn idb_tab(backend: &Arc<crate::bindings::indexed_db::MemoryIdbBackend>) -> TabJs {
    let mut tab = test_tab();
    let (fetch, _requests) =
        FakeBackend::ok_with_origin("{}", Some(Origin::from_url("https://example.com/")));
    tab.set_fetch_backend(fetch);
    tab.set_idb_backend(Arc::clone(backend) as Arc<dyn crate::bindings::indexed_db::IdbBackend>);
    tab
}

const IDB_HELPERS: &str = "\
  const reqP = (req) => new Promise((resolve, reject) => { \
    req.onsuccess = () => resolve(req.result); \
    req.onerror = () => reject(req.error); \
  }); \
  const txP = (tx) => new Promise((resolve, reject) => { \
    tx.oncomplete = () => resolve(); \
    tx.onerror = () => reject(tx.error); \
    tx.onabort = () => reject(tx.error || new Error('abort')); \
  }); ";

#[test]
fn record169_indexeddb_open_upgrade_put_get_cursor_index() {
    let backend = Arc::new(crate::bindings::indexed_db::MemoryIdbBackend::new());
    let mut tab = idb_tab(&backend);
    run(
        &mut tab,
        &format!(
            "globalThis.__r = 'pending'; globalThis.__err = ''; \
             (async () => {{ {IDB_HELPERS} \
               const out = []; \
               const req = indexedDB.open('testdb', 1); \
               req.onupgradeneeded = (e) => {{ \
                 out.push('upgrade:' + e.oldVersion + '->' + e.newVersion); \
                 const store = req.result.createObjectStore('items', \
                   {{ keyPath: 'id', autoIncrement: true }}); \
                 store.createIndex('byName', 'name', {{ unique: true }}); \
                 store.createIndex('byTag', 'tags', {{ multiEntry: true }}); \
                 req.result.createObjectStore('kv'); \
               }}; \
               const db = await reqP(req); \
               out.push('opened:' + db.version + ':' + \
                 [...db.objectStoreNames].join(',')); \
               let tx = db.transaction(['items', 'kv'], 'readwrite'); \
               const items = tx.objectStore('items'); \
               const k1 = await reqP(items.add({{ name: 'alpha', tags: ['x', 'y'], \
                 when: new Date(1000), buf: new Uint8Array([1, 2, 3]), \
                 m: new Map([['a', 1]]) }})); \
               const k2 = await reqP(items.add({{ name: 'beta', tags: ['y'] }})); \
               await reqP(tx.objectStore('kv').put({{ nested: [1, 'two', null] }}, 'k')); \
               await txP(tx); \
               out.push('keys:' + k1 + ',' + k2); \
               tx = db.transaction('items', 'readonly'); \
               const ro = tx.objectStore('items'); \
               const got = await reqP(ro.get(k1)); \
               out.push('got:' + got.name + ':' + got.id + ':' + \
                 got.when.getTime() + ':' + [...got.buf].join('-') + ':' + \
                 got.m.get('a')); \
               out.push('byName:' + (await reqP(ro.index('byName').get('beta'))).id); \
               out.push('byTag:' + \
                 (await reqP(ro.index('byTag').getAll('y'))).map(r => r.name).join(',')); \
               out.push('range:' + \
                 (await reqP(ro.getAllKeys(IDBKeyRange.bound(1, 2)))).join(',')); \
               out.push('count:' + await reqP(ro.count())); \
               const seen = []; \
               await new Promise((resolve, reject) => {{ \
                 const creq = ro.openCursor(null, 'prev'); \
                 creq.onsuccess = () => {{ \
                   const cursor = creq.result; \
                   if (!cursor) return resolve(); \
                   seen.push(cursor.key + '=' + cursor.value.name); \
                   cursor.continue(); \
                 }}; \
                 creq.onerror = () => reject(creq.error); \
               }}); \
               out.push('cursor:' + seen.join(',')); \
               await txP(tx); \
               db.close(); \
               globalThis.__r = out.join('|'); \
             }})().catch(e => {{ globalThis.__err = e.name + ':' + e.message; \
               globalThis.__r = 'error'; }});"
        ),
    );
    wait_for(&mut tab, "__r !== 'pending'", "indexeddb round trip");
    assert_eq!(read_str(&mut tab, "__err"), "");
    assert_eq!(
        read_str(&mut tab, "__r"),
        "upgrade:0->1|opened:1:items,kv|keys:1,2|\
         got:alpha:1:1000:1-2-3:1|byName:2|byTag:alpha,beta|\
         range:1,2|count:2|cursor:2=beta,1=alpha"
    );
}

#[test]
fn record169_indexeddb_persists_across_realms_and_deletes() {
    let backend = Arc::new(crate::bindings::indexed_db::MemoryIdbBackend::new());
    let mut tab = idb_tab(&backend);
    run(
        &mut tab,
        &format!(
            "globalThis.__r = 'pending'; globalThis.__err = ''; \
             (async () => {{ {IDB_HELPERS} \
               const req = indexedDB.open('persist', 1); \
               req.onupgradeneeded = () => \
                 req.result.createObjectStore('s', {{ keyPath: 'id' }}); \
               const db = await reqP(req); \
               const tx = db.transaction('s', 'readwrite'); \
               await reqP(tx.objectStore('s').put({{ id: 7, v: 'kept' }})); \
               await txP(tx); \
               db.close(); \
               globalThis.__r = 'written'; \
             }})().catch(e => {{ globalThis.__err = e.name; globalThis.__r = 'error'; }});"
        ),
    );
    wait_for(&mut tab, "__r !== 'pending'", "indexeddb write");
    assert_eq!(read_str(&mut tab, "__r"), "written");

    // A second realm over the same backend reads it back,
    // bumps the version, then deletes the database.
    let mut tab2 = idb_tab(&backend);
    run(
        &mut tab2,
        &format!(
            "globalThis.__r = 'pending'; globalThis.__err = ''; \
             (async () => {{ {IDB_HELPERS} \
               const out = []; \
               out.push('dbs:' + JSON.stringify(await indexedDB.databases())); \
               const req = indexedDB.open('persist', 2); \
               req.onupgradeneeded = (e) => {{ \
                 out.push('upgrade:' + e.oldVersion + '->' + e.newVersion); \
                 req.result.createObjectStore('extra'); \
               }}; \
               const db = await reqP(req); \
               const tx = db.transaction('s', 'readonly'); \
               out.push('read:' + \
                 (await reqP(tx.objectStore('s').get(7))).v); \
               await txP(tx); \
               db.close(); \
               await reqP(indexedDB.deleteDatabase('persist')); \
               out.push('after:' + JSON.stringify(await indexedDB.databases())); \
               globalThis.__r = out.join('|'); \
             }})().catch(e => {{ globalThis.__err = e.name + ':' + e.message; \
               globalThis.__r = 'error'; }});"
        ),
    );
    wait_for(&mut tab2, "__r !== 'pending'", "indexeddb reopen");
    assert_eq!(read_str(&mut tab2, "__err"), "");
    assert_eq!(
        read_str(&mut tab2, "__r"),
        "dbs:[{\"name\":\"persist\",\"version\":1}]|upgrade:1->2|read:kept|after:[]"
    );
}

#[test]
fn record169_indexeddb_error_names_and_abort() {
    let backend = Arc::new(crate::bindings::indexed_db::MemoryIdbBackend::new());
    let mut tab = idb_tab(&backend);
    run(
        &mut tab,
        &format!(
            "globalThis.__r = 'pending'; globalThis.__err = ''; \
             (async () => {{ {IDB_HELPERS} \
               const out = []; \
               const req = indexedDB.open('errdb', 1); \
               req.onupgradeneeded = () => {{ \
                 const store = req.result.createObjectStore('s', {{ keyPath: 'id' }}); \
                 store.createIndex('byName', 'name', {{ unique: true }}); \
               }}; \
               const db = await reqP(req); \
               let tx = db.transaction('s', 'readwrite'); \
               await reqP(tx.objectStore('s').add({{ id: 1, name: 'a' }})); \
               await txP(tx); \
               tx = db.transaction('s', 'readwrite'); \
               const bad = tx.objectStore('s').add({{ id: 2, name: 'a' }}); \
               out.push('unique:' + await new Promise((resolve) => {{ \
                 bad.onerror = (e) => {{ e.preventDefault(); resolve(bad.error.name); }}; \
               }})); \
               await reqP(tx.objectStore('s').add({{ id: 2, name: 'b' }})); \
               await txP(tx); \
               tx = db.transaction('s', 'readwrite'); \
               const txDone = txP(tx).catch(e => 'aborted:' + e.name); \
               await reqP(tx.objectStore('s').add({{ id: 3, name: 'c' }})); \
               const dup = tx.objectStore('s').add({{ id: 1, name: 'd' }}); \
               out.push('dup:' + await new Promise((resolve) => {{ \
                 dup.onerror = () => resolve(dup.error.name); \
               }})); \
               out.push(await txDone); \
               tx = db.transaction('s', 'readonly'); \
               out.push('rolled-back:' + \
                 String(await reqP(tx.objectStore('s').get(3)))); \
               await txP(tx); \
               const sync = []; \
               try {{ db.transaction('nope'); }} catch (e) {{ sync.push(e.name); }} \
               try {{ db.createObjectStore('x'); }} catch (e) {{ sync.push(e.name); }} \
               try {{ indexedDB.cmp(NaN, 1); }} catch (e) {{ sync.push(e.name); }} \
               tx = db.transaction('s', 'readonly'); \
               try {{ tx.objectStore('s').put({{ id: 9 }}); }} \
               catch (e) {{ sync.push(e.name); }} \
               await txP(tx); \
               try {{ tx.objectStore('s').get(1); }} catch (e) {{ sync.push(e.name); }} \
               out.push('sync:' + sync.join(',')); \
               out.push('cmp:' + [indexedDB.cmp(1, 'a'), \
                 indexedDB.cmp('a', new Date(0)), \
                 indexedDB.cmp([1, 2], [1, 3])].join(',')); \
               db.close(); \
               try {{ indexedDB.open('errdb', 0); out.push('version:none'); }} \
               catch (e) {{ out.push('version:' + e.name); }} \
               globalThis.__r = out.join('|'); \
             }})().catch(e => {{ globalThis.__err = e.name + ':' + e.message; \
               globalThis.__r = 'error'; }});"
        ),
    );
    wait_for(&mut tab, "__r !== 'pending'", "indexeddb errors");
    assert_eq!(read_str(&mut tab, "__err"), "");
    // Note: open(name, 0) is a TypeError per spec (version
    // must be positive), checked before VersionError.
    assert_eq!(
        read_str(&mut tab, "__r"),
        "unique:ConstraintError|dup:ConstraintError|\
         aborted:ConstraintError|rolled-back:undefined|\
         sync:NotFoundError,InvalidStateError,DataError,ReadOnlyError,\
         TransactionInactiveError|cmp:-1,1,-1|version:TypeError"
    );
}

#[test]
fn record169_indexeddb_blocked_until_other_connection_closes() {
    let backend = Arc::new(crate::bindings::indexed_db::MemoryIdbBackend::new());
    let mut tab = idb_tab(&backend);
    run(
        &mut tab,
        &format!(
            "globalThis.__r = 'pending'; globalThis.__err = ''; \
             (async () => {{ {IDB_HELPERS} \
               const out = []; \
               const req1 = indexedDB.open('blockdb', 1); \
               req1.onupgradeneeded = () => \
                 req1.result.createObjectStore('s'); \
               const db1 = await reqP(req1); \
               db1.onversionchange = () => {{ \
                 out.push('versionchange'); \
                 setTimeout(() => db1.close(), 10); \
               }}; \
               const req2 = indexedDB.open('blockdb', 2); \
               req2.onblocked = () => out.push('blocked'); \
               req2.onupgradeneeded = () => out.push('upgraded'); \
               const db2 = await reqP(req2); \
               out.push('opened:' + db2.version); \
               db2.close(); \
               globalThis.__r = out.join('|'); \
             }})().catch(e => {{ globalThis.__err = e.name + ':' + e.message; \
               globalThis.__r = 'error'; }});"
        ),
    );
    wait_for(&mut tab, "__r !== 'pending'", "indexeddb blocked");
    assert_eq!(read_str(&mut tab, "__err"), "");
    assert_eq!(
        read_str(&mut tab, "__r"),
        "versionchange|blocked|upgraded|opened:2"
    );
}

#[test]
fn record169_indexeddb_in_dedicated_worker() {
    // The worker realm gets IndexedDB keyed by the creator
    // origin, sharing the process-global backend with the page.
    let (mut tab, _requests) = worker_tab(&[(
        "https://example.com/idb-worker.js",
        200,
        "const reqP = (r) => new Promise((res, rej) => { \
           r.onsuccess = () => res(r.result); \
           r.onerror = () => rej(r.error); }); \
         (async () => { \
           const req = indexedDB.open('worker-db-169', 1); \
           req.onupgradeneeded = () => \
             req.result.createObjectStore('s', { keyPath: 'id' }); \
           const db = await reqP(req); \
           const tx = db.transaction('s', 'readwrite'); \
           await reqP(tx.objectStore('s').put({ id: 1, v: 'from-worker' })); \
           await new Promise((res) => { tx.oncomplete = res; }); \
           db.close(); \
           await reqP(indexedDB.deleteDatabase('worker-db-169')); \
           postMessage('worker-idb-ok'); \
         })().catch((e) => postMessage('worker-idb-error:' + e.name));",
    )]);
    run(
        &mut tab,
        "globalThis.__r = 'pending'; globalThis.__err = ''; \
         const w = new Worker('/idb-worker.js'); \
         w.onerror = (e) => { globalThis.__err = e.message; }; \
         w.onmessage = (e) => { globalThis.__r = e.data; };",
    );
    wait_for(&mut tab, "__r !== 'pending'", "worker indexeddb");
    assert_eq!(read_str(&mut tab, "__err"), "");
    assert_eq!(read_str(&mut tab, "__r"), "worker-idb-ok");
}

// ---------------------------------------------------------------- Record 173: TextEncoder / TextDecoder

#[test]
fn record173_text_encoder_decoder_round_trip_and_labels() {
    let mut tab = test_tab();
    // Round-trip incl. astral + lone surrogate → U+FFFD.
    assert_eq!(
        read_str(
            &mut tab,
            "(() => { const e = new TextEncoder(); const d = new TextDecoder(); \
             return d.decode(e.encode('héllo \\u{1F600}')) + '|' + e.encoding + '|' + d.encoding; })()",
        ),
        "héllo \u{1F600}|utf-8|utf-8"
    );
    assert_eq!(
        read_str(
            &mut tab,
            "Array.from(new TextEncoder().encode('\\uD800x')).join(',')",
        ),
        "239,191,189,120"
    );
    assert_eq!(read_num(&mut tab, "new TextEncoder().encode().length"), 0.0);
    // encodeInto: partial fit never splits a code point.
    assert_eq!(
        read_str(
            &mut tab,
            "(() => { const dest = new Uint8Array(4); \
             const r = new TextEncoder().encodeInto('a\\u{1F600}b', dest); \
             return r.read + '/' + r.written + '/' + Array.from(dest).join(','); })()",
        ),
        "1/1/97,0,0,0"
    );
    // Labels: utf-16le/be, windows-1252, canonical names.
    assert_eq!(
        read_str(
            &mut tab,
            "new TextDecoder('utf-16le').decode(new Uint8Array([0x68,0,0x69,0]))",
        ),
        "hi"
    );
    assert_eq!(
        read_str(
            &mut tab,
            "new TextDecoder('utf-16be').decode(new Uint8Array([0,0x68,0,0x69])) + '|' + \
             new TextDecoder('latin1').encoding",
        ),
        "hi|windows-1252"
    );
    assert_eq!(
        read_str(
            &mut tab,
            "new TextDecoder('windows-1252').decode(new Uint8Array([0x93,0x94]))",
        ),
        "\u{201C}\u{201D}"
    );
    // Unknown + replacement labels throw RangeError.
    assert_eq!(
        read_str(
            &mut tab,
            "(() => { try { new TextDecoder('bogus-xyz'); return 'no-throw'; } \
             catch (e) { return e.name; } })()",
        ),
        "RangeError"
    );
    assert_eq!(
        read_str(
            &mut tab,
            "(() => { try { new TextDecoder('iso-2022-cn'); return 'no-throw'; } \
             catch (e) { return e.name; } })()",
        ),
        "RangeError"
    );
}

#[test]
fn record173_text_decoder_fatal_bom_and_streaming() {
    let mut tab = test_tab();
    // Non-fatal: invalid bytes become U+FFFD.
    assert_eq!(
        read_str(
            &mut tab,
            "new TextDecoder().decode(new Uint8Array([0x61, 0xFF, 0x62]))",
        ),
        "a\u{FFFD}b"
    );
    // Fatal: throws TypeError.
    assert_eq!(
        read_str(
            &mut tab,
            "(() => { try { new TextDecoder('utf-8', {fatal: true}) \
             .decode(new Uint8Array([0xFF])); return 'no-throw'; } \
             catch (e) { return e.name; } })()",
        ),
        "TypeError"
    );
    // BOM removed by default, kept with ignoreBOM.
    assert_eq!(
        read_str(
            &mut tab,
            "new TextDecoder().decode(new Uint8Array([0xEF,0xBB,0xBF,0x61]))",
        ),
        "a"
    );
    assert_eq!(
        read_num(
            &mut tab,
            "new TextDecoder('utf-8', {ignoreBOM: true}) \
             .decode(new Uint8Array([0xEF,0xBB,0xBF,0x61])).charCodeAt(0)",
        ),
        65279.0
    );
    // Streaming: a split multi-byte sequence reassembles.
    assert_eq!(
        read_str(
            &mut tab,
            "(() => { const d = new TextDecoder(); \
             const a = d.decode(new Uint8Array([0xE2, 0x82]), {stream: true}); \
             const b = d.decode(new Uint8Array([0xAC])); \
             return a + '|' + b; })()",
        ),
        "|\u{20AC}"
    );
    // Views with offsets decode only their window.
    assert_eq!(
        read_str(
            &mut tab,
            "new TextDecoder().decode(new Uint8Array([0x61,0x62,0x63]).subarray(1))",
        ),
        "bc"
    );
}

#[test]
fn record173_text_encoding_in_worker_realm() {
    let (mut tab, _requests) = worker_tab(&[(
        "https://example.com/enc-worker.js",
        200,
        "const e = new TextEncoder(); const d = new TextDecoder('utf-16le'); \
         postMessage(d.decode(new Uint8Array([0x6F,0,0x6B,0])) + ':' + \
           Array.from(e.encode('é')).join(','));",
    )]);
    run(
        &mut tab,
        "globalThis.__r = 'pending'; globalThis.__err = ''; \
         const w = new Worker('/enc-worker.js'); \
         w.onerror = (e) => { globalThis.__err = e.message; }; \
         w.onmessage = (e) => { globalThis.__r = e.data; };",
    );
    wait_for(&mut tab, "__r !== 'pending'", "worker text encoding");
    assert_eq!(read_str(&mut tab, "__err"), "");
    assert_eq!(read_str(&mut tab, "__r"), "ok:195,169");
}

#[test]
fn record178_api_surface_in_worker_realm() {
    // The 178 shim installs in worker realms too: Intl,
    // AbortController/AbortSignal statics (absent there
    // before), MessageChannel, streams, navigator extras.
    let (mut tab, _requests) = worker_tab(&[(
        "https://example.com/api178-worker.js",
        200,
        "(async () => { \
           const out = []; \
           out.push(new Intl.NumberFormat('en-US').format(1234.5)); \
           const c = new AbortController(); \
           c.abort(); \
           out.push(c.signal.aborted, c.signal.reason.name); \
           out.push(typeof AbortSignal.timeout); \
           const ch = new MessageChannel(); \
           const got = new Promise((r) => { \
             ch.port1.onmessage = (e) => r(e.data); }); \
           ch.port2.postMessage({ n: 7 }); \
           out.push((await got).n); \
           const reader = ReadableStream.from([1, 2]).getReader(); \
           out.push((await reader.read()).value); \
           out.push(navigator.hardwareConcurrency > 0); \
           out.push(structuredClone({ a: [1] }).a[0]); \
           out.push(typeof scheduler.postTask); \
           postMessage(out.join('|')); \
         })().catch((e) => postMessage('ERR:' + e.message));",
    )]);
    run(
        &mut tab,
        "globalThis.__r = 'pending'; globalThis.__err = ''; \
         const w = new Worker('/api178-worker.js'); \
         w.onerror = (e) => { globalThis.__err = e.message; }; \
         w.onmessage = (e) => { globalThis.__r = e.data; };",
    );
    wait_for(&mut tab, "__r !== 'pending'", "worker api178");
    assert_eq!(read_str(&mut tab, "__err"), "");
    assert_eq!(
        read_str(&mut tab, "__r"),
        "1,234.5|true|AbortError|function|7|1|true|1|function"
    );
}

#[test]
fn record176_window_named_access_by_id_and_name() {
    // Bare identifiers resolve to elements by id (and by
    // `name` on the named-access elements): WPT files read
    // `test1` / `removeMe` without getElementById.
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(TestHost::from_html(
        "<!doctype html><body><div id=\"test1\">x</div>\
         <img name=\"pic\"><div id=\"dup\">a</div><span id=\"dup\">b</span></body>",
    )));
    run(
        &mut tab,
        "globalThis.__r = [test1 === document.getElementById('test1'), \
         pic.tagName, Array.isArray(dup), dup.length].join('|');",
    );
    assert_eq!(read_str(&mut tab, "__r"), "true|IMG|true|2");
    // Removal drops the global; a page assignment shadows it
    // for the rest of the realm.
    run(&mut tab, "document.getElementById('test1').remove();");
    // The sync runs at task boundaries, so the name drops on
    // the next task, not mid-script (named limit).
    run(&mut tab, "globalThis.__r = typeof test1;");
    assert_eq!(read_str(&mut tab, "__r"), "undefined");
    run(&mut tab, "pic = 42; globalThis.__r = String(pic);");
    assert_eq!(read_str(&mut tab, "__r"), "42");
}

#[test]
fn record176_document_fonts_ready_status_check_load() {
    // document.fonts exists, ready resolves with the set,
    // status/check/load answer, and FontFace constructs.
    // (The test host reports settled with no faces.)
    let mut tab = test_tab();
    run(
        &mut tab,
        "globalThis.__r = 'pending'; \
         const set = document.fonts; \
         const face = new FontFace('Probe', 'url(/probe.woff2)'); \
         set.add(face); \
         document.fonts.ready.then((s) => { \
           globalThis.__r = [s === set, set instanceof FontFaceSet, \
             set.status, set.check('10px Probe'), set.has(face), \
             face.family, face.status].join('|'); \
         });",
    );
    assert_eq!(
        read_str(&mut tab, "__r"),
        "true|true|loaded|false|true|Probe|unloaded"
    );
    run(
        &mut tab,
        "globalThis.__r = 'pending'; \
         document.fonts.load('10px Probe').then((faces) => { \
           globalThis.__r = faces.length + ':' + faces[0].family; \
         });",
    );
    assert_eq!(read_str(&mut tab, "__r"), "1:Probe");
}

#[test]
fn record176_waapi_css_float_keyframe_maps_to_float() {
    // The WPT interpolation harness sends WAAPI keyframes
    // under the CSSOM name `cssFloat`; the engine property
    // is `float`. Before the mapping the animation sampled
    // nothing and computed float stayed `none`.
    let log = Arc::new(Mutex::new(TestHostLog::default()));
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(TestHost::from_html_with_log(
        DOC,
        Arc::clone(&log),
    )));
    run(
        &mut tab,
        "document.getElementById('app').animate( \
           [{cssFloat: 'left'}, {cssFloat: 'right'}], \
           {duration: 1000, fill: 'forwards'});",
    );
    let requests = &log.lock().unwrap().animate_requests;
    assert_eq!(requests.len(), 1);
    let props: Vec<&str> = requests[0]
        .2
        .steps
        .iter()
        .flat_map(|step| step.1.iter().map(|(p, _)| p.as_str()))
        .collect();
    assert_eq!(props, vec!["float", "float"]);
}

// ---------------------------------------------------------------- Record 178: deep JS API surface

#[test]
fn record178_intl_formats() {
    let mut tab = test_tab();
    assert_eq!(
        read_str(
            &mut tab,
            "new Intl.DateTimeFormat('en-US', {dateStyle: 'medium', timeZone: 'UTC'}).format(new Date(Date.UTC(2026, 11, 15)))"
        ),
        "Dec 15, 2026"
    );
    assert_eq!(
        read_str(
            &mut tab,
            "new Intl.DateTimeFormat('en-US', {year: 'numeric', month: 'long', day: 'numeric', timeZone: 'UTC'}).format(new Date(Date.UTC(2026, 0, 2)))"
        ),
        "January 2, 2026"
    );
    assert_eq!(
        read_str(
            &mut tab,
            "new Intl.NumberFormat('en-US', {style: 'currency', currency: 'USD'}).format(1234.5)"
        ),
        "$1,234.50"
    );
    assert_eq!(
        read_str(
            &mut tab,
            "new Intl.NumberFormat('en-US', {style: 'percent', maximumFractionDigits: 1}).format(0.1234)"
        ),
        "12.3%"
    );
    assert_eq!(
        read_str(
            &mut tab,
            "new Intl.NumberFormat('en-US', {notation: 'compact'}).format(1234567)"
        ),
        "1.2M"
    );
    assert_eq!(
        read_str(
            &mut tab,
            "new Intl.RelativeTimeFormat('en', {numeric: 'auto'}).format(-1, 'day')"
        ),
        "yesterday"
    );
    assert_eq!(
        read_str(
            &mut tab,
            "new Intl.ListFormat('en').format(['a', 'b', 'c'])"
        ),
        "a, b, and c"
    );
    assert_eq!(
        read_str(
            &mut tab,
            "new Intl.PluralRules('en').select(1) + '/' + new Intl.PluralRules('en').select(2)"
        ),
        "one/other"
    );
    assert_eq!(
        read_str(
            &mut tab,
            "Array.from(new Intl.Segmenter('en', {granularity: 'word'}).segment('hi there')).filter(s => s.isWordLike).map(s => s.segment).join('|')"
        ),
        "hi|there"
    );
    assert_eq!(
        read_str(
            &mut tab,
            "new Intl.DisplayNames(['en'], {type: 'language'}).of('fr')"
        ),
        "French"
    );
    assert_eq!(
        read_str(&mut tab, "Intl.getCanonicalLocales('EN-us')[0]"),
        "en-US"
    );
    assert_eq!(
        read_str(
            &mut tab,
            "(1234.5).toLocaleString('en-US', {minimumFractionDigits: 2})"
        ),
        "1,234.50"
    );
}

#[test]
fn record178_abort_url_fetch_extras() {
    let mut tab = test_tab();
    assert_eq!(
        read_str(
            &mut tab,
            "(() => { const c = new AbortController(); c.abort(new Error('nope')); return c.signal.reason.message; })()"
        ),
        "nope"
    );
    assert_eq!(
        read_str(&mut tab, "AbortSignal.abort().reason.name"),
        "AbortError"
    );
    assert!(read_bool(
        &mut tab,
        "URL.canParse('https://example.com') && !URL.canParse('::')"
    ));
    assert!(read_bool(&mut tab, "URL.parse('::') === null"));
    assert_eq!(
        read_str(
            &mut tab,
            "new URL('https://user:pass@example.com/').username"
        ),
        "user"
    );
    assert_eq!(
        read_num(&mut tab, "new URLSearchParams('b=2&a=1').size"),
        2.0
    );
    assert_eq!(
        read_str(
            &mut tab,
            "(() => { const u = new URLSearchParams('b=2&a=1'); u.sort(); return u.toString(); })()"
        ),
        "a=1&b=2"
    );
    assert_eq!(
        read_str(
            &mut tab,
            "Response.json({a: 1}).headers.get('content-type')"
        ),
        "application/json"
    );
    assert_eq!(
        read_num(
            &mut tab,
            "Response.redirect('https://example.com/', 301).status"
        ),
        301.0
    );
    assert_eq!(
        read_str(
            &mut tab,
            "new Request('https://example.com/x', {method: 'POST'}).clone().method"
        ),
        "POST"
    );
}

#[test]
fn record178_streams_and_messaging() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "window.__out = []; \
         const ts = new TransformStream({transform(c, ctl) { ctl.enqueue(c.toUpperCase()); }}); \
         ReadableStream.from(['a', 'b']).pipeThrough(ts).pipeTo(new WritableStream({ \
           write(c) { window.__out.push(c); }, \
           close() { window.__out.push('done'); } \
         })); \
         const ch = new MessageChannel(); \
         ch.port1.onmessage = (e) => window.__out.push('msg:' + e.data); \
         ch.port2.postMessage('hello'); \
         const bc1 = new BroadcastChannel('t178'); \
         const bc2 = new BroadcastChannel('t178'); \
         bc2.onmessage = (e) => window.__out.push('bc:' + e.data); \
         bc1.postMessage('ping'); \
         new Response(new TextEncoderStream().readable).text().then(() => {});",
    );
    // Record 182: BroadcastChannel delivery is a task, so it
    // lands after the stream microtasks (was a microtask in
    // the same-realm record-178 shape).
    assert_eq!(
        read_str(&mut tab, "window.__out.join('|')"),
        "msg:hello|A|B|done|bc:ping"
    );
}

#[test]
fn record182_broadcast_channel_cross_realm_clone_and_close() {
    // Two page realms (two tabs in-process) on the same
    // origin: delivery to the other realm and to a sibling
    // object, never to the sender; structured clone keeps
    // Date/Map/Set/BigInt; close stops delivery and posting
    // after close throws.
    let mut a = test_tab();
    let mut b = test_tab();
    run(
        &mut b,
        "globalThis.__r = 'pending'; globalThis.__n = 0; \
         const bc = new BroadcastChannel('t182-room'); \
         bc.onmessage = (e) => { \
           globalThis.__n++; \
           globalThis.__r = [e.data.tag, e.data.when instanceof Date, \
             e.data.map.get('k'), e.data.set.has(3), \
             String(e.data.big), e.data.list.join('-'), e.origin].join('|'); \
         }; \
         const other = new BroadcastChannel('t182-other'); \
         other.onmessage = () => { globalThis.__n += 100; };",
    );
    run(
        &mut a,
        "globalThis.__self = 0; globalThis.__sibling = 'pending'; \
         const bc = new BroadcastChannel('t182-room'); \
         bc.onmessage = () => { globalThis.__self++; }; \
         const sibling = new BroadcastChannel('t182-room'); \
         sibling.onmessage = (e) => { globalThis.__sibling = e.data.tag; }; \
         bc.postMessage({ tag: 'hi', when: new Date(1234), \
           map: new Map([['k', 'v']]), set: new Set([3]), \
           big: 42n, list: [1, 2] }); \
         globalThis.__bc = bc;",
    );
    b.run_until_idle().unwrap();
    a.run_until_idle().unwrap();
    assert_eq!(
        read_str(&mut b, "__r"),
        "hi|true|v|true|42|1-2|https://example.com"
    );
    assert_eq!(read_num(&mut b, "__n"), 1.0, "other channel silent");
    assert_eq!(read_num(&mut a, "__self"), 0.0, "sender excluded");
    assert_eq!(read_str(&mut a, "__sibling"), "hi");
    // Close: no further delivery; post after close throws.
    run(&mut b, "bc.close();");
    run(
        &mut a,
        "__bc.postMessage({ tag: 'again' }); \
         globalThis.__closed = (() => { \
           const c = new BroadcastChannel('t182-room'); c.close(); \
           try { c.postMessage(1); return 'no-throw'; } \
           catch (e) { return e.name; } \
         })();",
    );
    b.run_until_idle().unwrap();
    assert_eq!(read_num(&mut b, "__n"), 1.0, "closed channel silent");
    assert_eq!(read_str(&mut a, "__closed"), "InvalidStateError");
}

#[test]
fn record182_broadcast_channel_worker_delivery() {
    // Page <-> dedicated worker over BroadcastChannel, both
    // directions, sender excluded in the worker too.
    let (mut tab, _requests) = worker_tab(&[(
        "https://example.com/bc-worker.js",
        200,
        "const bc = new BroadcastChannel('t182-worker'); \
         let self = 0; \
         bc.onmessage = (e) => { \
           if (e.data === 'from-page') { \
             bc.postMessage('from-worker'); \
             setTimeout(() => postMessage('self:' + self), 250); \
           } \
         }; \
         const bc2 = new BroadcastChannel('t182-worker'); \
         bc2.onmessage = (e) => { if (e.data === 'from-worker') self++; }; \
         postMessage('ready');",
    )]);
    run(
        &mut tab,
        "globalThis.__r = 'pending'; globalThis.__self = 'pending'; \
         const bc = new BroadcastChannel('t182-worker'); \
         bc.onmessage = (e) => { globalThis.__r = e.data; }; \
         const w = new Worker('/bc-worker.js'); \
         w.onmessage = (e) => { \
           if (e.data === 'ready') bc.postMessage('from-page'); \
           else globalThis.__self = e.data; \
         };",
    );
    wait_for(&mut tab, "__r === 'from-worker'", "worker broadcast");
    wait_for(&mut tab, "__self !== 'pending'", "worker self count");
    // bc2 is a sibling object in the worker: it hears the
    // worker's own post; the sending object does not (its
    // handler would re-post 'from-worker' — no loop occurred).
    assert_eq!(read_str(&mut tab, "__self"), "self:1");
}

#[test]
fn record182_svg_get_bbox_and_text_length() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "document.body.innerHTML = \
           '<svg width=\"200\" height=\"100\">' + \
           '<rect id=\"r\" x=\"10\" y=\"20\" width=\"30\" height=\"40\"/>' + \
           '<text id=\"t\" x=\"5\" y=\"50\" font-size=\"20\">Hello</text>' + \
           '</svg>';",
    );
    let bbox = read_str(
        &mut tab,
        "(() => { const b = document.getElementById('r').getBBox(); \
           return [b.x, b.y, b.width, b.height].join('|'); })()",
    );
    assert_eq!(bbox, "10|20|30|40");
    let len = read_num(
        &mut tab,
        "document.getElementById('t').getComputedTextLength()",
    );
    assert!(len > 30.0 && len < 90.0, "text length {len}");
    let tb = read_str(
        &mut tab,
        "(() => { const b = document.getElementById('t').getBBox(); \
           return [Math.round(b.x), Math.round(b.width) > 30, \
                   Math.round(b.height)].join('|'); })()",
    );
    assert_eq!(tb, "5|true|20");
}

#[test]
fn record178_file_domparser_geometry() {
    let mut tab = test_tab();
    assert_eq!(
        read_str(
            &mut tab,
            "(() => { const f = new File(['hi'], 'a.txt', {type: 'text/plain'}); return f.name + '/' + f.size + '/' + (f instanceof Blob); })()"
        ),
        "a.txt/2/true"
    );
    run(
        &mut tab,
        "window.__fr = ''; const reader = new FileReader(); \
         reader.onload = () => { window.__fr = reader.result; }; \
         reader.readAsText(new Blob(['file-body']));",
    );
    assert_eq!(read_str(&mut tab, "window.__fr"), "file-body");
    assert_eq!(
        read_str(
            &mut tab,
            "new DOMParser().parseFromString('<p>parsed</p>', 'text/html').body.innerHTML"
        ),
        "<p>parsed</p>"
    );
    assert_eq!(
        read_str(
            &mut tab,
            "new XMLSerializer().serializeToString(document.getElementById('para'))"
        ),
        "<p id=\"para\">Hello</p>"
    );
    assert_eq!(
        read_str(
            &mut tab,
            "(() => { const m = new DOMMatrix().translate(10, 20).scale(2); const p = m.transformPoint(new DOMPoint(1, 1)); return p.x + ',' + p.y; })()"
        ),
        "12,22"
    );
    assert_eq!(
        read_str(
            &mut tab,
            "(() => { const r = new DOMRect(10, 10, -4, 6); return r.left + ',' + r.right + ',' + r.bottom; })()"
        ),
        "6,10,16"
    );
    assert_eq!(read_num(&mut tab, "new ImageData(2, 3).data.length"), 24.0);
}

#[test]
fn record178_document_and_element_surface() {
    let mut tab = test_tab();
    assert_eq!(read_str(&mut tab, "document.readyState"), "loading");
    run(
        &mut tab,
        "document.dispatchEvent(new Event('DOMContentLoaded'));",
    );
    assert_eq!(read_str(&mut tab, "document.readyState"), "interactive");
    assert_eq!(read_str(&mut tab, "document.characterSet"), "UTF-8");
    assert_eq!(read_str(&mut tab, "document.compatMode"), "CSS1Compat");
    assert!(read_bool(
        &mut tab,
        "document.hidden === false && document.visibilityState === 'visible'"
    ));
    assert!(read_bool(
        &mut tab,
        "document.scrollingElement === document.documentElement"
    ));
    assert!(read_bool(&mut tab, "document.defaultView === window"));
    assert_eq!(
        read_str(
            &mut tab,
            "(() => { const a = document.createElement('a'); a.href = '/x'; return a.href; })()"
        ),
        "https://example.com/x"
    );
    assert_eq!(read_num(&mut tab, "document.body.childElementCount"), 2.0);
    assert_eq!(
        read_str(&mut tab, "document.body.firstElementChild.id"),
        "app"
    );
    assert_eq!(
        read_str(
            &mut tab,
            "(() => { const d = document.createElement('div'); d.title = 'T'; d.hidden = true; d.tabIndex = 3; return d.title + '/' + d.hidden + '/' + d.tabIndex + '/' + d.getAttribute('title'); })()"
        ),
        "T/true/3/T"
    );
    assert_eq!(
        read_str(
            &mut tab,
            "(() => { const d = document.createElement('div'); d.ariaLabel = 'hi'; return d.getAttribute('aria-label'); })()"
        ),
        "hi"
    );
    assert!(read_bool(
        &mut tab,
        "document.getElementById('app').checkVisibility()"
    ));
    assert_eq!(
        read_str(
            &mut tab,
            "document.createTreeWalker(document.body, NodeFilter.SHOW_ELEMENT).nextNode().tagName"
        ),
        "DIV"
    );
    assert_eq!(
        read_str(
            &mut tab,
            "document.importNode(document.getElementById('para'), true).textContent"
        ),
        "Hello"
    );
}

#[test]
fn record178_stylesheets_dialog_popover_details() {
    let mut tab = test_tab();
    run(
        &mut tab,
        "const style = document.createElement('style'); \
         style.textContent = '.x { color: red; } .y { color: blue; }'; \
         document.head.appendChild(style); \
         window.__sheet = style.sheet;",
    );
    assert_eq!(read_num(&mut tab, "window.__sheet.cssRules.length"), 2.0);
    assert_eq!(
        read_str(&mut tab, "window.__sheet.cssRules[0].selectorText"),
        ".x"
    );
    assert!(read_bool(&mut tab, "document.styleSheets.length >= 1"));
    run(
        &mut tab,
        "const adopted = new CSSStyleSheet(); \
         adopted.replaceSync('.adopted178 { color: green; }'); \
         document.adoptedStyleSheets = [adopted];",
    );
    assert_eq!(
        read_str(
            &mut tab,
            "document.querySelector('style[data-pluto-adopted]').textContent"
        ),
        ".adopted178 { color: green; }"
    );
    assert_eq!(
        read_str(
            &mut tab,
            "(() => { const d = document.createElement('dialog'); document.body.appendChild(d); d.showModal(); const open = d.open; d.close('done'); return open + '/' + d.open + '/' + d.returnValue; })()"
        ),
        "true/false/done"
    );
    assert_eq!(
        read_str(
            &mut tab,
            "(() => { const d = document.createElement('div'); d.setAttribute('popover', ''); document.body.appendChild(d); d.showPopover(); const shown = d.style.display; d.hidePopover(); return shown + '/' + d.style.display; })()"
        ),
        "block/"
    );
    assert_eq!(
        read_str(
            &mut tab,
            "(() => { const d = document.createElement('details'); d.innerHTML = '<summary>s</summary>body'; document.body.appendChild(d); d.querySelector('summary').click(); return String(d.open); })()"
        ),
        "true"
    );
}

#[test]
fn record178_navigator_scheduler_locks_waapi() {
    let mut tab = test_tab();
    assert!(read_bool(&mut tab, "navigator.hardwareConcurrency >= 1"));
    assert!(read_bool(
        &mut tab,
        "navigator.cookieEnabled === true && navigator.maxTouchPoints === 0"
    ));
    assert_eq!(
        read_str(&mut tab, "typeof navigator.sendBeacon"),
        "function"
    );
    assert_eq!(
        read_str(
            &mut tab,
            "typeof navigator.userAgentData.getHighEntropyValues"
        ),
        "function"
    );
    run(
        &mut tab,
        "window.__seq = []; \
         navigator.locks.request('r178', async () => { window.__seq.push('a-start'); \
           await new Promise(r => setTimeout(r, 5)); window.__seq.push('a-end'); }); \
         navigator.locks.request('r178', async () => { window.__seq.push('b'); }); \
         scheduler.postTask(() => window.__seq.push('task')); \
         const anim = document.getElementById('app').animate([{opacity: 0}, {opacity: 1}], 10); \
         window.__anim = anim; \
         anim.finished.then(() => window.__seq.push('finished'));",
    );
    // Drive timers/microtasks to idle a few rounds.
    for _ in 0..5 {
        run(&mut tab, "void 0;");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    run(&mut tab, "void 0;");
    let seq = read_str(&mut tab, "window.__seq.join('|')");
    assert!(seq.contains("a-start"), "locks ran: {seq}");
    assert!(seq.contains("task"), "scheduler ran: {seq}");
    assert_eq!(
        read_str(&mut tab, "typeof window.__anim.finished.then"),
        "function"
    );
    assert_eq!(
        read_str(&mut tab, "typeof document.getAnimations"),
        "function"
    );
    assert_eq!(read_str(&mut tab, "typeof visualViewport.width"), "number");
    assert_eq!(read_str(&mut tab, "typeof isSecureContext"), "boolean");
}

#[test]
fn web_tail49_remaining_apis() {
    let mut tab = test_tab();
    let names = "SVGSVGElement SVGPathElement SVGRectElement SVGCircleElement SVGImageElement SVGTextElement SVGUseElement SVGGElement SVGLineElement SVGPolygonElement XSLTProcessor HTMLModElement HTMLUnknownElement DOMQuad Accelerometer Gyroscope Magnetometer AmbientLightSensor AbsoluteOrientationSensor RelativeOrientationSensor LinearAccelerationSensor GravitySensor BarcodeDetector FaceDetector TextDetector PaintWorkletGlobalScope LayoutWorkletGlobalScope AnimationWorkletGlobalScope AudioWorkletGlobalScope MediaRecorder MediaCapabilities PictureInPictureWindow NavigationHistoryEntry PageRevealEvent PageSwapEvent BeforeInstallPromptEvent NavigateEvent NavigationTransition AsyncIterator BackgroundFetchManager ContentIndex LaunchParams PrioritizedTaskScheduler CookieStore CookieChangeEvent ScrollTimeline NotificationEvent PaymentAddress GPUNavigator";
    assert_eq!(
        read_str(&mut tab, &format!("'{names}'.split(' ').filter(n => typeof globalThis[n] !== 'function').join(',')")),
        ""
    );
    assert!(read_bool(&mut tab, "typeof cookieStore.get === 'function' && typeof navigation.entries === 'function' && typeof scheduler.postTask === 'function'"));
    assert!(read_bool(&mut tab, "MediaRecorder.isTypeSupported('audio/webm;codecs=opus') === true"));
}
