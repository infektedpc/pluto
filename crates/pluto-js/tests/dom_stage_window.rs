//! Stage 1A differential tests: `window.open` / `close` /
//! `name` / `opener` / `closed`, cross-tab `postMessage`
//! (`__pluto_dispatch_cross_tab`), `MessageEvent` fidelity
//! (`targetOrigin` `"/"` + options object, silent mismatch
//! drop), and iframe surface reflection
//! (`sandbox`/`srcdoc`/`allow`/`referrerPolicy`,
//! `contentWindow`/`contentDocument` undefined until the
//! nested-browsing-context stage).
//!
//! Mirrors the QuickJS record-102/107 unit tests
//! (`bindings/tests.rs`) as both-engine scenarios: the same
//! script phases run in QuickJS (`TabJs`) and tok-js
//! (`TokJsRealm`) against fresh `TestHost`s, host-side
//! shell answers (resolve open / set opener / tab closed)
//! are applied between phases, and the JS output log plus
//! the host request log must match exactly.

use std::sync::{Arc, Mutex};

use pluto_js::bindings::test_host::{TestHost, TestHostLog};
use pluto_js::{EvalKind, JsEngine, JsValue, RealmConfig, TabJs, TokJsRealm};

static LOCK: Mutex<()> = Mutex::new(());

fn realm() -> (std::sync::MutexGuard<'static, ()>, TokJsRealm) {
    let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    (guard, TokJsRealm::new().expect("claim tok-js realm"))
}

const DOC: &str = "<!doctype html><html><head><title>t</title></head>\
<body><div id=\"app\">hi</div>\
<iframe id=\"fr\" src=\"/frame.html\" sandbox=\"allow-scripts\"></iframe>\
</body></html>";

/// One step of a scenario: a script phase, or a shell-side
/// host answer applied between phases.
enum Phase {
    Script(&'static str),
    ResolveOpen(u64, u64),
    SetOpener(Option<u64>, bool),
    MarkClosed(u64),
}

fn log_summary(log: &Arc<Mutex<TestHostLog>>) -> String {
    let log = log.lock().unwrap();
    let opens: Vec<String> = log
        .window_opens
        .iter()
        .map(|r| format!("{}|{}|{}|{}", r.url, r.target, r.noopener, r.noreferrer))
        .collect();
    format!(
        "opens={opens:?} closes={:?} cross={:?} nav={:?} names={:?}",
        log.window_closes, log.cross_tab_messages, log.navigation_requests, log.window_names
    )
}

fn wrap(script: &str, first: bool) -> String {
    let reset = if first { "globalThis.__out = []; " } else { "" };
    format!(
        "{reset}(function () {{ var out = globalThis.__out; \
         try {{ {script} }} catch (e) {{ \
         out.push('throw:' + (e && e.name)); }} }})();"
    )
}

fn value_string(value: JsValue) -> String {
    match value {
        JsValue::String(s) => s,
        other => format!("{other:?}"),
    }
}

fn run_quick(tab_id: Option<u64>, phases: &[Phase]) -> String {
    let log = Arc::new(Mutex::new(TestHostLog::default()));
    let mut host = TestHost::from_html_with_log(DOC, Arc::clone(&log));
    host.tab_id = tab_id;
    let mut tab = TabJs::new(&RealmConfig::default()).expect("quickjs tab");
    tab.set_dom_host_send(Box::new(host));
    // Shell answers mutate the host between phases; the
    // external test API for that is take + reinstall
    // (`dom_host()` is cfg(test)-only inside the crate).
    fn with_host(tab: &mut TabJs, f: impl FnOnce(&mut (dyn pluto_js::host::DomHost + Send))) {
        let mut host = tab.take_dom_host().expect("host installed");
        f(&mut *host);
        tab.set_dom_host_send(host);
    }
    let mut first = true;
    for phase in phases {
        match phase {
            Phase::Script(script) => {
                let _ = tab.eval_script(&wrap(script, first), "window-diff.js");
                first = false;
                let _ = tab.run_until_idle();
            }
            Phase::ResolveOpen(open_id, resolved) => {
                with_host(&mut tab, |host| {
                    host.resolve_window_open(*open_id, *resolved)
                });
            }
            Phase::SetOpener(opener, noopener) => {
                with_host(&mut tab, |host| host.set_opener(*opener, *noopener));
            }
            Phase::MarkClosed(id) => {
                with_host(&mut tab, |host| host.mark_tab_closed(*id));
            }
        }
    }
    let out = tab
        .eval_value("__out.join('|')")
        .map(value_string)
        .unwrap_or_else(|e| format!("host-error:{e}"));
    format!("{out} :: {}", log_summary(&log))
}

fn run_tok(realm: &mut TokJsRealm, tab_id: Option<u64>, phases: &[Phase]) -> String {
    let log = Arc::new(Mutex::new(TestHostLog::default()));
    let mut host = TestHost::from_html_with_log(DOC, Arc::clone(&log));
    host.tab_id = tab_id;
    realm.set_dom_host(Box::new(host));
    realm.set_visible(true);
    realm.take_script_errors();
    realm.take_console_lines();
    realm.reset_observers_custom_elements_selection();
    let _ = realm.eval_expr("__plutoResetStageL()");
    let _ = realm.eval_expr("__plutoResetStageM()");
    realm.set_virtual_clock(true);
    let mut first = true;
    for phase in phases {
        match phase {
            Phase::Script(script) => {
                let _ = realm.eval(EvalKind::Classic, &wrap(script, first), "window-diff.js");
                first = false;
                let _ = realm.script_task_checkpoint();
                let _ = realm.run_until_idle();
            }
            Phase::ResolveOpen(open_id, resolved) => {
                realm.with_dom_host(|host| host.resolve_window_open(*open_id, *resolved));
            }
            Phase::SetOpener(opener, noopener) => {
                realm.with_dom_host(|host| host.set_opener(*opener, *noopener));
            }
            Phase::MarkClosed(id) => {
                realm.with_dom_host(|host| host.mark_tab_closed(*id));
            }
        }
    }
    let out = realm
        .eval_expr("__out.join('|')")
        .map(value_string)
        .unwrap_or_else(|e| format!("host-error:{e}"));
    realm.set_virtual_clock(false);
    realm.reset_timers();
    realm.reset_observers_custom_elements_selection();
    let _ = realm.eval_expr("__plutoResetStageL()");
    let _ = realm.eval_expr("__plutoResetStageM()");
    realm.clear_dom_host();
    format!("{out} :: {}", log_summary(&log))
}

/// Run one scenario in both engines; they must agree, and
/// the agreed output must contain `expected` (the spec
/// pin, so a both-engines-wrong regression still fails).
fn assert_differential(
    realm: &mut TokJsRealm,
    tab_id: Option<u64>,
    phases: &[Phase],
    expected: &str,
) {
    let quick = run_quick(tab_id, phases);
    let tok = run_tok(realm, tab_id, phases);
    assert_eq!(quick, tok, "quickjs vs tok-js mismatch");
    assert!(
        quick.contains(expected),
        "expected {expected:?} in {quick:?}"
    );
}

#[test]
fn stage1a_open_records_requests_and_returns_proxy() {
    let (_guard, mut realm) = realm();
    assert_differential(
        &mut realm,
        None,
        &[Phase::Script(
            "var w = window.open('https://example.com/next', '_blank'); \
             out.push(typeof w, w.closed, typeof w.close, \
               typeof w.postMessage); \
             window.open(); \
             window.open('/rel'); \
             window.open('https://a.example/x', 'chat', \
               'width=800,height=600,NoOpener'); \
             window.open('https://a.example/y', '_blank', \
               'noreferrer=1');",
        )],
        "object|false|function|function :: opens=[\
         \"https://example.com/next|_blank|false|false\", \
         \"about:blank||false|false\", \
         \"https://example.com/rel||false|false\", \
         \"https://a.example/x|chat|true|false\", \
         \"https://a.example/y|_blank|false|true\"]",
    );
}

#[test]
fn stage1a_open_self_navigates_and_proxy_posts_to_self() {
    let (_guard, mut realm) = realm();
    assert_differential(
        &mut realm,
        None,
        &[Phase::Script(
            "window.addEventListener('message', function (e) { \
               out.push('msg:' + e.data + ':' + e.origin); }); \
             var w = window.open('https://example.com/self', '_self'); \
             window.open('https://example.com/parent', '_PARENT'); \
             window.open('https://example.com/top', '_top'); \
             out.push('closed:' + w.closed); \
             w.postMessage('selfhi', '/');",
        )],
        "closed:false|msg:selfhi:https://example.com :: opens=[]",
    );
}

#[test]
fn stage1a_proxy_queues_until_resolve_then_flushes() {
    let (_guard, mut realm) = realm();
    assert_differential(
        &mut realm,
        None,
        &[
            Phase::Script(
                "var w = window.open('https://a.example/x', '_blank'); \
                 globalThis.__w = w; \
                 w.postMessage({ hello: 'world' }, 'https://a.example'); \
                 w.postMessage('slash', '/'); \
                 w.postMessage('opts', \
                   { targetOrigin: 'https://b.example' }); \
                 w.close(); \
                 out.push('queued');",
            ),
            Phase::ResolveOpen(1, 7),
            Phase::Script("out.push('closed:' + __w.closed);"),
            Phase::MarkClosed(7),
            Phase::Script("out.push('closed:' + __w.closed);"),
        ],
        "queued|closed:false|closed:true :: opens=[\
         \"https://a.example/x|_blank|false|false\"] closes=[Some(7)] \
         cross=[(7, \"{\\\"hello\\\":\\\"world\\\"}\", \"https://a.example\", \
         \"https://example.com\"), (7, \"\\\"slash\\\"\", \
         \"https://example.com\", \"https://example.com\"), \
         (7, \"\\\"opts\\\"\", \"https://b.example\", \
         \"https://example.com\")]",
    );
}

#[test]
fn stage1a_opener_name_closed_and_window_close() {
    let (_guard, mut realm) = realm();
    assert_differential(
        &mut realm,
        Some(7),
        &[
            Phase::Script(
                "out.push('opener:' + window.opener, \
                   'closed:' + window.closed); \
                 window.name = 'chat'; \
                 out.push('name:' + window.name); \
                 window.name = ''; \
                 out.push('name:[' + window.name + ']');",
            ),
            Phase::SetOpener(Some(42), false),
            Phase::Script(
                "var o = window.opener; \
                 out.push('opener:' + typeof o, 'closed:' + o.closed); \
                 o.postMessage('hi', '/'); \
                 o.close();",
            ),
            Phase::MarkClosed(42),
            Phase::Script("out.push('openerClosed:' + window.opener.closed);"),
            Phase::SetOpener(None, true),
            Phase::Script(
                "out.push('opener:' + window.opener); \
                 window.close(); \
                 out.push('closed:' + window.closed);",
            ),
            Phase::MarkClosed(7),
            Phase::Script("out.push('closed:' + window.closed);"),
        ],
        "opener:null|closed:false|name:chat|name:[]|\
         opener:object|closed:false|openerClosed:true|\
         opener:null|closed:false|closed:true :: opens=[] \
         closes=[Some(42), None] cross=[(42, \"\\\"hi\\\"\", \
         \"https://example.com\", \"https://example.com\")] \
         nav=[] names=[\"chat\", \"\"]",
    );
}

#[test]
fn stage1a_self_post_message_message_event_fidelity() {
    let (_guard, mut realm) = realm();
    assert_differential(
        &mut realm,
        None,
        &[Phase::Script(
            "window.addEventListener('message', function (e) { \
               out.push([e.data, e.origin, e.source === window, \
                 e instanceof MessageEvent, e instanceof Event, \
                 e.ports.length, e.type].join(':')); }); \
             window.postMessage('a', '*'); \
             window.postMessage('b', '/'); \
             window.postMessage('c', \
               { targetOrigin: 'https://example.com' }); \
             window.postMessage('d', { targetOrigin: '/' }); \
             window.postMessage('e'); \
             window.postMessage('f', 'https://other.example'); \
             window.postMessage('g', \
               { targetOrigin: 'https://other.example' }); \
             try { window.postMessage('h', '*', [{}]); \
               out.push('transfer:no-throw'); } \
             catch (err) { out.push('transfer:' + err.name); } \
             try { window.postMessage('i', \
                 { targetOrigin: '*', transfer: [{}] }); \
               out.push('optTransfer:no-throw'); } \
             catch (err) { out.push('optTransfer:' + err.name); }",
        )],
        "transfer:DataCloneError|optTransfer:DataCloneError|\
         a:https://example.com:true:true:true:0:message|\
         b:https://example.com:true:true:true:0:message|\
         c:https://example.com:true:true:true:0:message|\
         d:https://example.com:true:true:true:0:message|\
         e:https://example.com:true:true:true:0:message",
    );
}

#[test]
fn stage1a_cross_tab_dispatch_delivers_message_event() {
    let (_guard, mut realm) = realm();
    assert_differential(
        &mut realm,
        None,
        &[Phase::Script(
            "window.addEventListener('message', function (e) { \
               out.push([e.data.ping, e.origin, typeof e.source, \
                 e.source.closed, e instanceof MessageEvent, \
                 e.ports.length].join(':')); \
               e.source.postMessage({ pong: 2 }, '/'); \
               e.source.close(); }); \
             out.push('dispatch:' + \
               typeof __pluto_dispatch_cross_tab); \
             __pluto_dispatch_cross_tab('{\\\"ping\\\":1}', \
               'https://example.com', 9);",
        )],
        "dispatch:function|1:https://example.com:object:false:true:0 \
         :: opens=[] closes=[Some(9)] cross=[(9, \
         \"{\\\"pong\\\":2}\", \"https://example.com\", \
         \"https://example.com\")]",
    );
}

#[test]
fn stage1a_proxy_transfer_and_clone_errors() {
    let (_guard, mut realm) = realm();
    assert_differential(
        &mut realm,
        None,
        &[Phase::Script(
            "var w = window.open('https://a.example/x', '_blank'); \
             try { w.postMessage('x', '*', [{}]); \
               out.push('transfer:no-throw'); } \
             catch (err) { out.push('transfer:' + err.name); } \
             try { w.postMessage(function () {}, '*'); \
               out.push('clone:no-throw'); } \
             catch (err) { out.push('clone:' + err.name); } \
             try { window.postMessage(function () {}, '*'); \
               out.push('selfClone:no-throw'); } \
             catch (err) { out.push('selfClone:' + err.name); }",
        )],
        "transfer:DataCloneError|clone:DataCloneError|\
         selfClone:DataCloneError",
    );
}

#[test]
fn stage1a_iframe_surface_reflection() {
    let (_guard, mut realm) = realm();
    assert_differential(
        &mut realm,
        None,
        &[Phase::Script(
            "var fr = document.getElementById('fr'); \
             out.push('srcdoc:[' + fr.srcdoc + ']', \
               'allow:[' + fr.allow + ']', \
               'rp:[' + fr.referrerPolicy + ']', \
               'sandbox:' + fr.sandbox.length + ':' + \
                 fr.sandbox.value + ':' + \
                 fr.sandbox.contains('allow-scripts') + ':' + \
                 fr.sandbox.item(0) + ':' + fr.sandbox.item(9), \
               'cw:' + fr.contentWindow, \
               'cd:' + fr.contentDocument, \
               'in:' + ('contentWindow' in fr) + ':' + \
                 ('contentDocument' in fr)); \
             fr.srcdoc = '<p>hi</p>'; \
             fr.allow = 'camera; microphone'; \
             out.push('srcdoc:' + fr.srcdoc, \
               'attr:' + fr.getAttribute('srcdoc'), \
               'allow:' + fr.allow); \
             fr.referrerPolicy = 'strict-origin'; \
             out.push('rp:' + fr.referrerPolicy); \
             fr.referrerPolicy = 'bogus'; \
             out.push('rp:[' + fr.referrerPolicy + ']:' + \
               fr.getAttribute('referrerpolicy')); \
             fr.referrerPolicy = 'NO-REFERRER'; \
             out.push('rp:' + fr.referrerPolicy); \
             out.push('identity:' + (fr.sandbox === fr.sandbox)); \
             fr.sandbox.add('allow-same-origin', 'allow-scripts'); \
             out.push('sandbox:' + fr.sandbox.value + ':' + \
               fr.getAttribute('sandbox')); \
             out.push('toggle:' + fr.sandbox.toggle('allow-forms') \
               + ':' + fr.sandbox.contains('allow-forms')); \
             out.push('toggle:' + \
               fr.sandbox.toggle('allow-forms', false) + ':' + \
               fr.sandbox.contains('allow-forms')); \
             fr.sandbox.remove('allow-scripts'); \
             out.push('sandbox:' + fr.sandbox.toString()); \
             fr.setAttribute('sandbox', 'allow-popups'); \
             out.push('sandbox:' + fr.sandbox.value + ':' + \
               fr.sandbox.length); \
             fr.sandbox.value = 'allow-modals allow-downloads'; \
             out.push('sandbox:' + fr.sandbox.value); \
             try { fr.sandbox.add('two words'); \
               out.push('badToken:no-throw'); } \
             catch (err) { out.push('badToken:' + err.name); } \
             try { fr.sandbox.add(''); \
               out.push('emptyToken:no-throw'); } \
             catch (err) { out.push('emptyToken:' + err.name); }",
        )],
        "srcdoc:[]|allow:[]|rp:[]|\
         sandbox:1:allow-scripts:true:allow-scripts:null|\
         cw:[object Object]|cd:[object HTMLDocument]|in:true:true|\
         srcdoc:<p>hi</p>|attr:<p>hi</p>|allow:camera; microphone|\
         rp:strict-origin|rp:[]:bogus|rp:no-referrer|\
         identity:true|\
         sandbox:allow-scripts allow-same-origin:\
         allow-scripts allow-same-origin|\
         toggle:true:true|toggle:false:false|\
         sandbox:allow-same-origin|sandbox:allow-popups:1|\
         sandbox:allow-modals allow-downloads|\
         badToken:SyntaxError|emptyToken:SyntaxError",
    );
}

#[test]
fn iframe_realm_same_origin_intrinsics() {
    let (_guard, mut realm) = realm();
    let mut host = TestHost::from_html(DOC);
    let fr = host.dom.get_element_by_id("fr").expect("iframe");
    host.frame_windows.insert(fr, pluto_js::host::FrameWindowInfo {
        origin: "https://example.com".into(),
        url: "https://example.com/frame.html".into(),
        loaded: true, same_origin: true, name: String::new(),
    });
    realm.set_dom_host(Box::new(host));
    realm.set_visible(true);
    let script = r#"(function(){
      var out = [];
      var fr = document.getElementById('fr');
      var cw = fr.contentWindow;
      out.push('cw:' + typeof cw);
      out.push('distinct:' + (cw.Array !== Array) + ':' +
        (cw.Object !== Object) + ':' +
        (cw.Function !== Function));
      var a = new cw.Array(1, 2, 3);
      out.push('arr:' + Array.isArray(a) + ':' +
        (a instanceof cw.Array) + ':' +
        (a instanceof Array) + ':' + a.join('-') + ':' +
        (Object.getPrototypeOf(a) === cw.Array.prototype));
      out.push('obj:' + (cw.Object.keys({x:1}).join()) + ':' +
        (Object.getPrototypeOf(new cw.Object()) ===
          cw.Object.prototype));
      out.push('fn:' + (cw.Function('return Array')() ===
          cw.Array) + ':' +
        (cw.Function('return this')() === cw));
      out.push('eval:' + (cw.eval('Array') === cw.Array));
      out.push('reflect:' + (cw.Reflect !== Reflect) + ':' +
        cw.Reflect.get({y:7}, 'y'));
      out.push('promise:' + (cw.Promise !== Promise) + ':' +
        (new cw.Promise(function(){}) instanceof cw.Promise));
      var e = new cw.TypeError('boom');
      out.push('err:' + (e instanceof cw.Error) + ':' +
        (e instanceof Error) + ':' + e.name + ':' +
        (typeof e.stack));
      out.push('doc:' + typeof cw.document + ':' +
        (fr.contentDocument === cw.document) + ':' +
        (cw.document.defaultView === cw) + ':' +
        typeof cw.document.createElement);
      out.push('nav:' + typeof cw.navigator + ':' +
        (typeof cw.navigator.userAgent));
      out.push('identity:' + (fr.contentWindow === cw) +
        ':' + (cw.Array === cw.Array));
      return out.join('|');
    })()"#;
    let out = realm.eval_expr(script)
        .map(value_string)
        .unwrap_or_else(|e| format!("host-error:{e}"));
    realm.clear_dom_host();
    assert!(out.contains("cw:object"), "{out}");
    assert!(out.contains("distinct:true:true:true"), "{out}");
    assert!(out.contains("arr:true:true:false:1-2-3:true"), "{out}");
    assert!(out.contains("fn:true:true"), "{out}");
    assert!(out.contains("doc:object:true:true:function"), "{out}");
    assert!(out.contains("identity:true:true"), "{out}");
}

#[test]
fn dynamic_iframe_content_window_immediate_and_dump_exception() {
    // Google ogs popover shape: create iframe, set src,
    // append, immediately reach for contentWindow and
    // postMessage — before any frame record exists (child
    // spawn is async). contentWindow must be non-null,
    // identity-stable, realm-readable (initial about:blank
    // is same-origin), and postMessage must not throw.
    // _DumpException assignment is wrapped: the page
    // handler still runs and the error reaches console.
    let (_guard, mut realm) = realm();
    let host = TestHost::from_html(DOC);
    realm.set_dom_host(Box::new(host));
    realm.set_visible(true);
    let script = r#"(function(){
      var out = [];
      var fr = document.createElement('iframe');
      out.push('detached:' + (fr.contentWindow === null));
      fr.src = 'https://ogs.google.com/widget/app';
      document.body.appendChild(fr);
      var cw = fr.contentWindow;
      out.push('cw:' + (cw !== null) + ':' + typeof cw);
      out.push('identity:' + (fr.contentWindow === cw));
      out.push('realm:' + (typeof cw.Array) + ':' +
        (typeof cw.document));
      var threw = '';
      try { cw.postMessage({init: 1}, 'https://ogs.google.com'); }
      catch (e) { threw = e.name; }
      out.push('post:' + (threw === ''));
      out.push('dumpBefore:' + (window._DumpException === undefined));
      var seen = '';
      window._DumpException = function (e) { seen = e.message; };
      window._DumpException(new Error('popover boom'));
      out.push('dumpSeen:' + seen);
      return out.join('|');
    })()"#;
    let out = realm.eval_expr(script)
        .map(value_string)
        .unwrap_or_else(|e| format!("host-error:{e}"));
    let console = realm.take_console_lines();
    realm.clear_dom_host();
    assert!(out.contains("detached:true"), "{out}");
    assert!(out.contains("cw:true:object"), "{out}");
    assert!(out.contains("identity:true"), "{out}");
    assert!(out.contains("realm:function:object"), "{out}");
    assert!(out.contains("post:true"), "{out}");
    assert!(out.contains("dumpBefore:true"), "{out}");
    assert!(out.contains("dumpSeen:popover boom"), "{out}");
    assert!(
        console.iter().any(|(level, line)|
            level == "error" && line.contains("_DumpException: popover boom")),
        "dump reaches console drain: {console:?}"
    );
}
