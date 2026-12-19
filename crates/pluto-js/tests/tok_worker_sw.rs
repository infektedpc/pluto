//! Differential proof: tok-js dedicated-worker and
//! service-worker child-process realms vs QuickJS.
//!
//! Own test process (one tok realm per process). The same
//! page scripts run on QuickJS (worker thread / SW thread)
//! and tok-js (child processes via the `tok_worker_host`
//! example, `PLUTO_TOK_WORKER_EXE`), against the same
//! mutable route backend and a fresh `SwManager` per
//! phase, and must produce identical result strings.
//! Tok-only phases cover spawn-failure closure fallback,
//! helper-mode spawn (SCM_RIGHTS), SW parse-gap deopt to
//! QuickJS, and crash/EOF settlement + respawn.
//!
//! Build the example first:
//! `cargo build -p pluto-js --features tok-js --example tok_worker_host`

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pluto_js::bindings::fetch::{
    FetchBackend, FetchCompletion, FetchRequest, FetchResponse, ResponseType,
};
use pluto_js::bindings::service_worker::{
    MemorySwBackend, SwBackend, SwFetchOutcome, SwManager, SwWorkerEngine,
};
use pluto_js::{EvalKind, JsEngine, JsValue, RealmConfig, TabJs, TokJsRealm};

const ORIGIN: &str = "https://example.com/";

// ------------------------------------------------------------ route backend

type Route = (u16, Vec<(String, String)>, String);
type Routes = Arc<Mutex<HashMap<String, Route>>>;

struct RouteBackend {
    routes: Routes,
}

impl RouteBackend {
    fn new(routes: &[(&str, u16, &str)]) -> (Arc<Self>, Routes) {
        let map: HashMap<String, Route> = routes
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

impl FetchBackend for RouteBackend {
    fn document_origin(&self) -> Option<pluto_ipc::Origin> {
        Some(pluto_ipc::Origin::from_url(ORIGIN))
    }

    fn start_fetch(&self, request: FetchRequest, done: std::sync::mpsc::Sender<FetchCompletion>) {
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

fn set_route(routes: &Routes, url: &str, status: u16, body: &str) {
    routes.lock().unwrap().insert(
        url.to_string(),
        (
            status,
            vec![("content-type".to_string(), "text/javascript".to_string())],
            body.to_string(),
        ),
    );
}

// ------------------------------------------------------------ engine harness

enum Engine<'a> {
    Quick(TabJs),
    Tok(&'a mut TokJsRealm),
}

impl Engine<'_> {
    fn eval(&mut self, script: &str) {
        let result = match self {
            Engine::Quick(tab) => tab.eval_script(script, "diff.js").map(|_| ()),
            Engine::Tok(realm) => realm.eval(EvalKind::Classic, script, "diff.js").map(|_| ()),
        };
        if let Err(error) = result {
            panic!("page script failed: {error}\nscript: {script}");
        }
    }

    fn read(&mut self, expr: &str) -> String {
        let value = match self {
            Engine::Quick(tab) => tab.eval_value(expr),
            Engine::Tok(realm) => realm.eval_expr(expr),
        };
        match value {
            Ok(JsValue::String(text)) => text,
            Ok(other) => format!("{other:?}"),
            Err(error) => format!("host-error:{error}"),
        }
    }

    fn run_turn(&mut self) {
        match self {
            Engine::Quick(tab) => {
                let _ = tab.run_turn();
            }
            Engine::Tok(realm) => {
                let _ = realm.run_turn();
            }
        }
    }

    /// Drive turns until `predicate` (a JS boolean
    /// expression) holds, with diagnostics on timeout.
    fn wait_for(&mut self, predicate: &str, what: &str) {
        let deadline = Instant::now() + Duration::from_secs(25);
        loop {
            if self.read(&format!("String({predicate})")) == "true" {
                return;
            }
            if Instant::now() > deadline {
                let state = self.read(
                    "String(globalThis.__r) + ' err=' + String(globalThis.__err) + \
                     ' out=' + String(globalThis.__out)",
                );
                panic!("timed out waiting for {what}: {state}");
            }
            self.run_turn();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn live_workers(&mut self) -> usize {
        match self {
            Engine::Quick(tab) => tab.live_worker_count(),
            Engine::Tok(_) => pluto_js::tok_host::live_worker_count(),
        }
    }

    fn wait_live_workers(&mut self, want: usize, what: &str) {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            self.run_turn();
            if self.live_workers() == want {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "live worker count never became {want} ({what}); now {}",
                self.live_workers()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn diff_host() -> pluto_js::bindings::test_host::TestHost {
    pluto_js::bindings::test_host::TestHost::from_html(
        "<!doctype html><html><head><title>t</title></head><body></body></html>",
    )
}

struct Phase {
    manager: Arc<SwManager>,
    routes: Routes,
    backend: Arc<RouteBackend>,
    memory: Arc<MemorySwBackend>,
}

fn setup_quick(routes: &[(&str, u16, &str)], sw_engine: SwWorkerEngine) -> (TabJs, Phase) {
    let (backend, routes) = RouteBackend::new(routes);
    let memory = Arc::new(MemorySwBackend::new());
    let manager = SwManager::new(Arc::clone(&memory) as Arc<dyn SwBackend>);
    manager.set_worker_engine(sw_engine);
    manager.set_fetch_backend(Arc::clone(&backend) as Arc<dyn FetchBackend>);
    let mut tab = TabJs::new(&RealmConfig::default()).expect("quickjs tab");
    tab.set_dom_host(Box::new(diff_host()));
    tab.set_fetch_backend(Arc::clone(&backend) as Arc<dyn FetchBackend>);
    tab.set_sw_bypass_backend(Arc::clone(&backend) as Arc<dyn FetchBackend>);
    tab.set_service_worker_manager(Arc::clone(&manager));
    tab.set_sw_client(7);
    manager.note_navigation(
        7,
        ORIGIN,
        Some(Arc::clone(&backend) as Arc<dyn FetchBackend>),
    );
    (
        tab,
        Phase {
            manager,
            routes,
            backend,
            memory,
        },
    )
}

fn setup_tok(
    realm: &mut TokJsRealm,
    routes: &[(&str, u16, &str)],
    sw_engine: SwWorkerEngine,
) -> Phase {
    realm.reset().expect("tok realm reset");
    let (backend, routes) = RouteBackend::new(routes);
    let memory = Arc::new(MemorySwBackend::new());
    let manager = SwManager::new(Arc::clone(&memory) as Arc<dyn SwBackend>);
    manager.set_worker_engine(sw_engine);
    manager.set_fetch_backend(Arc::clone(&backend) as Arc<dyn FetchBackend>);
    realm.set_dom_host(Box::new(diff_host()));
    realm.set_fetch_backend(Arc::clone(&backend) as Arc<dyn FetchBackend>);
    realm.set_sw_bypass_backend(Arc::clone(&backend) as Arc<dyn FetchBackend>);
    realm.set_service_worker_manager(Arc::clone(&manager));
    realm.set_sw_client(7);
    manager.note_navigation(
        7,
        ORIGIN,
        Some(Arc::clone(&backend) as Arc<dyn FetchBackend>),
    );
    Phase {
        manager,
        routes,
        backend,
        memory,
    }
}

fn intercept(
    manager: &Arc<SwManager>,
    url: &str,
    destination: pluto_ipc::Destination,
) -> SwFetchOutcome {
    let mut request = pluto_ipc::ResourceRequest::navigate(1, 7, 0, url);
    request.destination = destination;
    let (tx, rx) = std::sync::mpsc::channel();
    let dispatched = manager.intercept(
        &request,
        Box::new(move |outcome| {
            let _ = tx.send(outcome);
        }),
    );
    if !dispatched {
        return SwFetchOutcome::Fallthrough;
    }
    rx.recv_timeout(Duration::from_secs(20))
        .expect("service worker replies")
}

fn outcome_text(outcome: &SwFetchOutcome) -> String {
    match outcome {
        SwFetchOutcome::Fallthrough => "fallthrough".to_string(),
        SwFetchOutcome::Response {
            status,
            headers,
            body,
            ..
        } => {
            let mut headers: Vec<String> =
                headers.iter().map(|(k, v)| format!("{k}={v}")).collect();
            headers.sort();
            format!(
                "{status}|{}|{}",
                headers.join(","),
                String::from_utf8_lossy(body)
            )
        }
        SwFetchOutcome::Error(message) => format!("error:{message}"),
    }
}

fn worker_exe() -> std::path::PathBuf {
    if let Some(exe) = std::env::var_os("PLUTO_TOK_WORKER_EXE") {
        return std::path::PathBuf::from(exe);
    }
    let current = std::env::current_exe().expect("current exe");
    // .../target/debug/{deps,build/<pkg>/<hash>/out}/<test>
    // -> .../target/debug/examples/tok_worker_host
    let exe = current
        .ancestors()
        .find(|dir| {
            dir.file_name()
                .is_some_and(|name| name == "debug" || name == "release")
        })
        .map(|profile| profile.join("examples").join("tok_worker_host"))
        .expect("example path");
    assert!(
        exe.exists(),
        "tok_worker_host example not built at {}; run: \
         cargo build -p pluto-js --features tok-js --example tok_worker_host",
        exe.display()
    );
    // SAFETY: single-threaded test setup before any spawn.
    unsafe { std::env::set_var("PLUTO_TOK_WORKER_EXE", &exe) };
    exe
}

// ------------------------------------------------------------ dedicated phases

const ECHO_WORKER: &str = r#"
globalThis.__pageSecret = 'page-only';
globalThis.__r = 'pending'; globalThis.__err = '';
var w = new Worker('/echo.js', { name: 'echoer' });
var seen = [];
w.onmessage = function (e) { seen.push(e.data); };
w.onerror = function (e) { globalThis.__err += 'error:' + e.message + ';'; };
var buf = new ArrayBuffer(4);
new Uint8Array(buf).set([9, 8, 7, 6]);
w.postMessage({
  text: 'hi', n: 42, nan: NaN, inf: Infinity, ninf: -Infinity,
  negZero: -0, date: new Date(1234567890),
  map: new Map([['k', 1], [2, 'v']]),
  set: new Set([1, 'two', 3]),
  buf: buf, view: new Uint8Array([5, 6]),
  re: /ab+c/gi, big: 9007199254740993n,
  nested: { list: [null, true, undefined] }
}, [buf]);
globalThis.__detached = buf.byteLength;
setTimeout(function () {
  globalThis.__r = seen.join('~') + '|detached=' +
    globalThis.__detached;
  w.terminate();
}, 3000);
"#;

const ECHO_WORKER_SCRIPT: &str = r#"
onmessage = function (e) {
  var d = e.data;
  postMessage([
    d.text, d.n, String(d.nan), String(d.inf), String(d.ninf),
    (1 / d.negZero) < 0 ? '-0' : '0',
    d.date instanceof Date ? d.date.getTime() : 'nodate',
    d.map instanceof Map ? d.map.get('k') + '/' + d.map.get(2) : 'nomap',
    d.set instanceof Set ? Array.from(d.set).join(',') : 'noset',
    d.buf instanceof ArrayBuffer
      ? Array.from(new Uint8Array(d.buf)).join(',') : 'nobuf',
    d.view instanceof Uint8Array ? Array.from(d.view).join(',') : 'noview',
    String(d.re), String(d.big),
    d.nested.list.length + ':' + String(d.nested.list[0]) + ':' +
      String(d.nested.list[1]) + ':' + String(d.nested.list[2]),
    typeof document, typeof window, typeof Worker,
    typeof __pageSecret, name, location.href,
    navigator.onLine, typeof navigator.serviceWorker,
    self === globalThis, typeof DedicatedWorkerGlobalScope,
    typeof importScripts, typeof fetch,
    typeof indexedDB, typeof crypto.subtle.digest
  ].join('|'));
};
"#;

fn dedicated_echo(engine: &mut Engine) -> String {
    engine.eval(ECHO_WORKER);
    engine.wait_for("__r !== 'pending'", "echo worker");
    let result = engine.read("__r");
    let errors = engine.read("__err");
    assert_eq!(errors, "", "echo worker errors");
    result
}

const QUEUE_WORKER_SCRIPT: &str = r#"
// Handler installed in a timer; the early message queues.
setTimeout(function () {
  onmessage = function (e) { postMessage('got:' + e.data); };
}, 50);
"#;

const THROW_WORKER_SCRIPT: &str = r#"
onmessage = function (e) {
  if (e.data === 'boom') throw new Error('handler-boom');
  postMessage('ok:' + e.data);
};
throw new Error('top-boom');
"#;

fn dedicated_queue_and_errors(engine: &mut Engine) -> String {
    engine.eval(
        r#"
globalThis.__out = []; globalThis.__r = 'pending'; globalThis.__err = '';
var q = new Worker('/queue.js');
q.onmessage = function (e) { __out.push(e.data); };
q.postMessage('early');
var t = new Worker('/throw.js');
t.onmessage = function (e) { __out.push(e.data); };
t.onerror = function (e) { __out.push('err:' + e.message); };
t.postMessage('first');
setTimeout(function () { t.postMessage('boom'); }, 100);
setTimeout(function () { t.postMessage('second'); }, 200);
setTimeout(function () {
  // Cross-worker ordering is timing, not semantics
  // (child startup vs thread start); sort for compare.
  globalThis.__r = __out.slice().sort().join('~');
  q.terminate(); t.terminate();
}, 3000);
"#,
    );
    engine.wait_for("__r !== 'pending'", "queue/errors");
    engine.read("__r")
}

const IMPORT_FETCH_WORKER_SCRIPT: &str = r#"
importScripts('/lib.js', 'lib2.js');
onmessage = function (e) {
  fetch('/data.txt').then(function (r) {
    return r.text().then(function (text) {
      postMessage([libValue, lib2Value, r.status, text].join('|'));
    });
  }).catch(function (err) {
    postMessage('fetch-err:' + err.message);
  });
};
"#;

fn dedicated_import_fetch(engine: &mut Engine) -> String {
    engine.eval(
        r#"
globalThis.__r = 'pending'; globalThis.__err = '';
var w = new Worker('/importer.js');
w.onmessage = function (e) { globalThis.__r = e.data; w.terminate(); };
w.onerror = function (e) { globalThis.__err += e.message; };
w.postMessage('go');
"#,
    );
    engine.wait_for("__r !== 'pending'", "import/fetch worker");
    let result = engine.read("__r");
    assert_eq!(engine.read("__err"), "");
    result
}

fn dedicated_module(engine: &mut Engine) -> String {
    engine.eval(
        r#"
globalThis.__r = 'pending'; globalThis.__err = '';
var w = new Worker('/mod.js', { type: 'module' });
w.onmessage = function (e) { globalThis.__r = e.data; w.terminate(); };
w.onerror = function (e) { globalThis.__err += e.message; };
w.postMessage(14);
"#,
    );
    engine.wait_for("__r !== 'pending'", "module worker");
    let result = engine.read("__r");
    assert_eq!(engine.read("__err"), "");
    result
}

fn dedicated_busy_terminate(engine: &mut Engine) -> String {
    engine.eval(
        r#"
globalThis.__r = 'pending';
var w = new Worker('/busy.js');
w.postMessage('spin');
globalThis.__w = w;
"#,
    );
    engine.wait_live_workers(1, "busy worker live");
    // Give it a moment to enter the loop, then terminate:
    // the page must stay responsive and the count drop.
    std::thread::sleep(Duration::from_millis(400));
    engine.eval("__w.terminate(); globalThis.__r = 'alive:' + (1 + 1);");
    engine.wait_live_workers(0, "busy worker terminated");
    engine.read("__r")
}

fn dedicated_routes() -> Vec<(&'static str, u16, &'static str)> {
    vec![
        ("https://example.com/echo.js", 200, ECHO_WORKER_SCRIPT),
        ("https://example.com/queue.js", 200, QUEUE_WORKER_SCRIPT),
        ("https://example.com/throw.js", 200, THROW_WORKER_SCRIPT),
        (
            "https://example.com/importer.js",
            200,
            IMPORT_FETCH_WORKER_SCRIPT,
        ),
        ("https://example.com/lib.js", 200, "var libValue = 'lib1';"),
        (
            "https://example.com/lib2.js",
            200,
            "var lib2Value = 'lib2';",
        ),
        ("https://example.com/data.txt", 200, "worker-data"),
        (
            "https://example.com/mod.js",
            200,
            "import { triple } from './dep.js'; \
             onmessage = function (e) { postMessage('mod:' + triple(e.data)); };",
        ),
        (
            "https://example.com/dep.js",
            200,
            "export function triple(n) { return n * 3; }",
        ),
        (
            "https://example.com/busy.js",
            200,
            "onmessage = function () { while (true) {} };",
        ),
    ]
}

// ------------------------------------------------------------ SW phases

const SW_V1: &str = r#"
self.addEventListener('install', function (e) {
  e.waitUntil(caches.open('v1').then(function (c) {
    return c.addAll(['/data.txt', '/page.html']);
  }));
});
self.addEventListener('activate', function (e) {
  e.waitUntil(clients.claim());
});
self.addEventListener('fetch', function (e) {
  var url = new URL(e.request.url);
  if (url.pathname === '/api') {
    e.respondWith(new Response('synthetic', {
      status: 201, headers: { 'x-sw': 'yes' } }));
  } else if (url.pathname === '/data.txt') {
    e.respondWith(caches.match(e.request).then(function (hit) {
      return hit || fetch(e.request);
    }));
  } else if (url.pathname === '/boom') {
    e.respondWith(Promise.reject(new Error('nope')));
  } else if (url.pathname === '/bypass') {
    // SW fetch must bypass interception: /api would be
    // synthetic if this fetch re-entered the SW.
    e.respondWith(fetch('/api').then(function (r) {
      return r.text().then(function (text) {
        return new Response('bypass:' + r.status + ':' + text);
      });
    }));
  } else if (url.pathname === '/whoami') {
    e.respondWith(new Response([
      typeof document, typeof window, typeof Worker,
      typeof navigator.serviceWorker, registration.scope,
      typeof clients.claim, typeof skipWaiting,
      typeof ExtendableEvent, typeof FetchEvent,
      e.request.method, e.request.mode
    ].join('|')));
  }
});
self.addEventListener('message', function (e) {
  if (e.data === 'ping') {
    e.source.postMessage('pong:' + typeof document);
  } else if (e.data === 'clients') {
    clients.matchAll({ includeUncontrolled: true }).then(function (list) {
      return clients.get(list[0].id).then(function (client) {
        e.source.postMessage('clients:' + list.length + ':' +
          list[0].url + ':' + (client && client.id === list[0].id));
      });
    });
  } else if (e.data === 'cache-put') {
    caches.open('shared').then(function (c) {
      return c.put('/from-sw.txt', new Response('sw-wrote'));
    }).then(function () { e.source.postMessage('cache-put-done'); });
  }
});
"#;

const SW_V2: &str = r#"
self.addEventListener('install', function (e) {});
self.addEventListener('activate', function (e) {
  e.waitUntil(clients.claim());
});
self.addEventListener('fetch', function (e) {
  var url = new URL(e.request.url);
  if (url.pathname === '/api') {
    e.respondWith(new Response('v2-api', { status: 202 }));
  }
});
self.addEventListener('message', function (e) {
  if (e.data === 'skip') self.skipWaiting();
});
"#;

fn sw_register(engine: &mut Engine) -> String {
    engine.eval(
        r#"
globalThis.__r = 'pending'; globalThis.__err = '';
globalThis.__states = [];
navigator.serviceWorker.addEventListener('controllerchange', function () {
  globalThis.__states.push('controllerchange');
});
navigator.serviceWorker.addEventListener('message', function (e) {
  globalThis.__states.push('msg:' + e.data);
});
navigator.serviceWorker.register('/sw.js').then(function (reg) {
  return navigator.serviceWorker.ready.then(function (ready) {
    return caches.open('v1').then(function (cache) {
      return cache.match('/data.txt');
    }).then(function (hit) {
      return hit ? hit.text() : 'miss';
    }).then(function (text) {
      globalThis.__reg = reg;
      globalThis.__r = [reg.scope,
        reg.active && reg.active.state,
        reg.active && reg.active.scriptURL,
        navigator.serviceWorker.controller &&
          navigator.serviceWorker.controller.state,
        ready.scope === reg.scope, text,
        globalThis.__states.join(',')].join('|');
    });
  });
}).catch(function (e) {
  globalThis.__err = e.name + ':' + e.message;
});
"#,
    );
    engine.wait_for("__r !== 'pending' || __err !== ''", "sw register");
    let errors = engine.read("__err");
    assert_eq!(errors, "", "sw register error");
    engine.read("__r")
}

fn sw_message_and_cache(engine: &mut Engine) -> String {
    engine.eval(
        r#"
globalThis.__r = 'pending'; globalThis.__err = '';
var got = [];
navigator.serviceWorker.addEventListener('message', function (e) {
  got.push(e.data);
  if (got.length === 3) {
    caches.match('/from-sw.txt').then(function (hit) {
      return hit ? hit.text() : 'miss';
    }).then(function (text) {
      globalThis.__r = got.join('~') + '|page-cache:' + text;
    });
  }
});
var active = navigator.serviceWorker.controller;
active.postMessage('ping');
active.postMessage('clients');
active.postMessage('cache-put');
"#,
    );
    engine.wait_for("__r !== 'pending'", "sw message/cache");
    engine.read("__r")
}

fn sw_update_skip_waiting(engine: &mut Engine, phase: &Phase) -> String {
    set_route(&phase.routes, "https://example.com/sw.js", 200, SW_V2);
    engine.eval(
        r#"
globalThis.__r = 'pending'; globalThis.__err = '';
globalThis.__events = [];
navigator.serviceWorker.addEventListener('controllerchange', function () {
  globalThis.__events.push('controllerchange');
});
__reg.addEventListener('updatefound', function () {
  globalThis.__events.push('updatefound');
});
__reg.update().then(function (reg) {
  globalThis.__events.push('waiting:' +
    (reg.waiting && reg.waiting.state));
  globalThis.__events.push('active:' +
    (reg.active && reg.active.state));
  if (reg.waiting) reg.waiting.postMessage('skip');
  setTimeout(function () {
    globalThis.__r = globalThis.__events.join('~') +
      '|controller:' +
      (navigator.serviceWorker.controller &&
        navigator.serviceWorker.controller.state);
  }, 1500);
}).catch(function (e) {
  globalThis.__err = e.name + ':' + e.message;
});
"#,
    );
    engine.wait_for("__r !== 'pending' || __err !== ''", "sw update");
    assert_eq!(engine.read("__err"), "");
    engine.read("__r")
}

fn sw_unregister(engine: &mut Engine) -> String {
    engine.eval(
        r#"
globalThis.__r = 'pending'; globalThis.__err = '';
__reg.unregister().then(function (removed) {
  return navigator.serviceWorker.getRegistration().then(function (found) {
    globalThis.__r = 'removed:' + removed + '|found:' +
      String(found) + '|controller:' +
      String(navigator.serviceWorker.controller);
  });
}).catch(function (e) {
  globalThis.__err = e.name + ':' + e.message;
});
"#,
    );
    engine.wait_for("__r !== 'pending' || __err !== ''", "sw unregister");
    assert_eq!(engine.read("__err"), "");
    engine.read("__r")
}

fn sw_routes() -> Vec<(&'static str, u16, &'static str)> {
    vec![
        ("https://example.com/sw.js", 200, SW_V1),
        ("https://example.com/data.txt", 200, "cached-data"),
        ("https://example.com/page.html", 200, "<p>cached page</p>"),
        ("https://example.com/api", 200, "network-api"),
    ]
}

fn run_sw_phase(engine: &mut Engine, phase: &Phase) -> Vec<String> {
    let mut out = Vec::new();
    out.push(sw_register(engine));
    out.push(outcome_text(&intercept(
        &phase.manager,
        "https://example.com/api",
        pluto_ipc::Destination::Fetch,
    )));
    // Cache-first: network route dies, cache still serves.
    set_route(&phase.routes, "https://example.com/data.txt", 500, "gone");
    out.push(outcome_text(&intercept(
        &phase.manager,
        "https://example.com/data.txt",
        pluto_ipc::Destination::Fetch,
    )));
    out.push(outcome_text(&intercept(
        &phase.manager,
        "https://example.com/other",
        pluto_ipc::Destination::Fetch,
    )));
    out.push(outcome_text(&intercept(
        &phase.manager,
        "https://example.com/boom",
        pluto_ipc::Destination::Fetch,
    )));
    out.push(outcome_text(&intercept(
        &phase.manager,
        "https://example.com/bypass",
        pluto_ipc::Destination::Fetch,
    )));
    out.push(outcome_text(&intercept(
        &phase.manager,
        "https://example.com/whoami",
        pluto_ipc::Destination::Fetch,
    )));
    out.push(sw_message_and_cache(engine));
    out.push(sw_update_skip_waiting(engine, phase));
    out.push(outcome_text(&intercept(
        &phase.manager,
        "https://example.com/api",
        pluto_ipc::Destination::Fetch,
    )));
    out.push(sw_unregister(engine));
    out.push(outcome_text(&intercept(
        &phase.manager,
        "https://example.com/api",
        pluto_ipc::Destination::Fetch,
    )));
    out
}

// ------------------------------------------------------------ the test

#[test]
fn tok_worker_sw_differential() {
    let _exe = worker_exe();
    let mut realm = TokJsRealm::new().expect("claim tok-js realm");

    // Dedicated workers: QuickJS thread vs tok child.
    let routes = dedicated_routes();
    let (quick_tab, _phase) = setup_quick(&routes, SwWorkerEngine::Quick);
    let mut quick = Engine::Quick(quick_tab);
    let quick_echo = dedicated_echo(&mut quick);
    let quick_queue = dedicated_queue_and_errors(&mut quick);
    let quick_import = dedicated_import_fetch(&mut quick);
    let quick_module = dedicated_module(&mut quick);
    let quick_busy = dedicated_busy_terminate(&mut quick);
    drop(quick);

    let _phase = setup_tok(&mut realm, &routes, SwWorkerEngine::Tok);
    let mut tok = Engine::Tok(&mut realm);
    let tok_echo = dedicated_echo(&mut tok);
    let tok_queue = dedicated_queue_and_errors(&mut tok);
    let tok_import = dedicated_import_fetch(&mut tok);
    let tok_module = dedicated_module(&mut tok);
    let tok_busy = dedicated_busy_terminate(&mut tok);
    drop(tok);

    assert_eq!(quick_echo, tok_echo, "dedicated echo/isolation/clone");
    assert_eq!(quick_queue, tok_queue, "dedicated queue/errors");
    assert_eq!(quick_import, tok_import, "dedicated importScripts/fetch");
    assert_eq!(quick_module, tok_module, "dedicated module worker");
    assert_eq!(quick_busy, tok_busy, "dedicated busy terminate");
    // Spot-check the differential actually exercised the
    // surface (not two identical failures).
    assert!(
        tok_echo.contains("undefined|undefined|undefined"),
        "{tok_echo}"
    );
    assert!(tok_echo.contains("detached=0"), "{tok_echo}");
    assert!(tok_queue.contains("got:early"), "{tok_queue}");
    assert!(tok_queue.contains("top-boom"), "{tok_queue}");
    assert_eq!(tok_import, "lib1|lib2|200|worker-data");
    assert_eq!(tok_module, "mod:42");

    // Service workers: QuickJS thread vs tok child.
    let routes = sw_routes();
    let (quick_tab, quick_phase) = setup_quick(&routes, SwWorkerEngine::Quick);
    let mut quick = Engine::Quick(quick_tab);
    let quick_sw = run_sw_phase(&mut quick, &quick_phase);
    drop(quick);

    let tok_phase = setup_tok(&mut realm, &routes, SwWorkerEngine::Tok);
    let mut tok = Engine::Tok(&mut realm);
    let tok_sw = run_sw_phase(&mut tok, &tok_phase);
    drop(tok);

    assert_eq!(quick_sw, tok_sw, "service worker differential");
    assert!(tok_sw[0].contains("activated"), "{:?}", tok_sw[0]);
    assert!(tok_sw[1].contains("201"), "{:?}", tok_sw[1]);
    assert!(tok_sw[2].contains("cached-data"), "{:?}", tok_sw[2]);
    assert!(
        tok_sw[5].contains("bypass:200:network-api"),
        "{:?}",
        tok_sw[5]
    );
    assert!(tok_sw[6].contains("undefined|undefined"), "{:?}", tok_sw[6]);
    assert!(tok_sw[7].contains("pong:undefined"), "{:?}", tok_sw[7]);
    assert!(tok_sw[7].contains("page-cache:sw-wrote"), "{:?}", tok_sw[7]);
    assert!(tok_sw[9].contains("202"), "{:?}", tok_sw[9]);

    // Navigation terminates dedicated workers (tok).
    let _phase = setup_tok(&mut realm, &dedicated_routes(), SwWorkerEngine::Tok);
    {
        let mut tok = Engine::Tok(&mut realm);
        tok.eval("globalThis.__w = new Worker('/busy.js'); __w.postMessage('spin');");
        tok.wait_live_workers(1, "pre-navigation worker");
    }
    realm.reset().expect("navigation reset");
    assert_eq!(
        pluto_js::tok_host::live_worker_count(),
        0,
        "navigation terminates workers"
    );

    // Spawn failure: logged closure fallback, page alive.
    pluto_js::tok_worker::install_unavailable_spawner("test-injected spawn failure");
    let _phase = setup_tok(&mut realm, &dedicated_routes(), SwWorkerEngine::Tok);
    {
        let mut tok = Engine::Tok(&mut realm);
        tok.eval(
            r#"
globalThis.__r = 'pending'; globalThis.__err = '';
var w = new Worker('/queue.js');
w.onmessage = function (e) { globalThis.__r = e.data; };
w.onerror = function (e) { globalThis.__err += e.message; };
w.postMessage('fallback-early');
"#,
        );
        tok.wait_for("__r !== 'pending'", "closure fallback");
        assert_eq!(tok.read("__r"), "got:fallback-early");
    }
    pluto_js::tok_worker::set_worker_spawner(None);

    // Helper mode: shell-spawned helper + SCM_RIGHTS child
    // fd (the production renderer path, headless proof).
    {
        use std::os::unix::io::IntoRawFd;
        let (renderer_end, helper_end) =
            std::os::unix::net::UnixStream::pair().expect("socketpair");
        let helper_fd = helper_end.into_raw_fd();
        // Clear CLOEXEC so the fd survives exec into the
        // helper (std socketpair fds are CLOEXEC).
        unsafe extern "C" {
            fn fcntl(fd: i32, cmd: i32, ...) -> i32;
        }
        // SAFETY: fcntl F_GETFD/F_SETFD on our own fd.
        unsafe {
            let flags = fcntl(helper_fd, 1);
            fcntl(helper_fd, 2, flags & !1);
        }
        let mut helper = std::process::Command::new(worker_exe())
            .arg("--tok-worker-helper")
            .arg(helper_fd.to_string())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("spawn helper");
        // SAFETY: helper owns its dup after exec.
        unsafe { libc_close(helper_fd) };
        pluto_js::tok_worker::install_helper_spawner(renderer_end.into_raw_fd())
            .expect("install helper spawner");
        let _phase = setup_tok(&mut realm, &dedicated_routes(), SwWorkerEngine::Tok);
        {
            let mut tok = Engine::Tok(&mut realm);
            let result = dedicated_import_fetch(&mut tok);
            assert_eq!(result, "lib1|lib2|200|worker-data", "helper-spawned worker");
            // Busy worker through the helper: terminate is a
            // helper request (kill+reap helper-side).
            let busy = dedicated_busy_terminate(&mut tok);
            assert_eq!(busy, "alive:2");
            // Helper-spawned workers carry parent-death
            // SIGKILL (helper main thread is the spawner).
            let report = pluto_js::tok_worker::last_worker_sandbox_report()
                .expect("helper worker sandbox report");
            assert_eq!(report.pdeathsig, 9, "helper parent-death SIGKILL armed");
            report.required_ok().expect("helper worker sandbox gate");
        }
        pluto_js::tok_worker::set_worker_spawner(None);
        let _ = helper.kill();
        let _ = helper.wait();
    }

    // Sandbox: the tok child is confined before the
    // script runs (namespaces/chroot/landlock/seccomp),
    // escape attempts through host ops are denied
    // parent-side, and crypto/JIT/timers still work
    // inside. The report is the child's own layer+probe
    // verdict, re-validated by the parent at ready.
    {
        let routes = vec![(
            "https://example.com/escape.js",
            200,
            r#"
var out = [];
try { importScripts('file:///etc/passwd'); out.push('import-file-ok'); }
catch (e) { out.push('import-file-err'); }
var a = new Uint8Array(16); crypto.getRandomValues(a);
out.push('rand:' + [...a].some(function (x) { return x !== 0; }));
var hot = function (n) { var s = 0; for (var i = 0; i < n; i++) s += i; return s; };
out.push('jit:' + hot(100000));
fetch('file:///etc/passwd').then(function (r) {
  out.push('file-fetch-ok:' + r.status); postMessage(out.join('|'));
}).catch(function (e) {
  out.push('file-fetch-err'); postMessage(out.join('|'));
});
"#,
        )];
        let _phase = setup_tok(&mut realm, &routes, SwWorkerEngine::Tok);
        let mut tok = Engine::Tok(&mut realm);
        tok.eval(
            r#"
globalThis.__r = 'pending'; globalThis.__err = '';
var w = new Worker('/escape.js');
w.onmessage = function (e) { globalThis.__r = e.data; w.terminate(); };
w.onerror = function (e) { globalThis.__err += e.message; };
"#,
        );
        tok.wait_for("__r !== 'pending'", "sandbox escape worker");
        assert_eq!(tok.read("__err"), "");
        assert_eq!(
            tok.read("__r"),
            "import-file-err|rand:true|jit:4999950000|file-fetch-err",
            "sandbox escape attempts denied, crypto/JIT live"
        );
        drop(tok);
        let report =
            pluto_js::tok_worker::last_worker_sandbox_report().expect("sandbox report received");
        report
            .required_ok()
            .unwrap_or_else(|e| panic!("sandbox required gate: {e}; {report:?}"));
        // Required layers only: userns/net-ns are
        // best-effort (denied on some CI hosts) and the
        // probes below prove confinement either way.
        for layer in ["close-fds", "no-new-privs", "rlimits", "seccomp"] {
            assert!(
                report.layers.iter().any(|(name, ok)| name == layer && *ok),
                "layer {layer} ok in {report:?}"
            );
        }
        assert!(
            report
                .layers
                .iter()
                .any(|(name, ok)| (name == "chroot" || name == "landlock") && *ok),
            "fs confinement in {report:?}"
        );
        assert!(
            report.probes.iter().all(|(_, ok)| *ok) && report.probes.len() >= 6,
            "escape probes denied in {report:?}"
        );
        assert_eq!(
            report.pdeathsig, 0,
            "direct spawn: EOF, not pdeathsig (transient spawner thread)"
        );
        assert_eq!(report.rlimit_nofile, 256, "fd rlimit applied");
    }

    // SW parse gap: tok child deopts to QuickJS thread.
    {
        let routes = vec![
            (
                "https://example.com/sw.js",
                200,
                "with ({ x: 1 }) { globalThis.__withX = x; } \
                 self.addEventListener('activate', function (e) { \
                   e.waitUntil(clients.claim()); }); \
                 self.addEventListener('fetch', function (e) { \
                   e.respondWith(new Response('with:' + __withX)); });",
            ),
            ("https://example.com/data.txt", 200, "cached-data"),
            ("https://example.com/page.html", 200, "<p>x</p>"),
        ];
        let phase = setup_tok(&mut realm, &routes, SwWorkerEngine::Tok);
        let mut tok = Engine::Tok(&mut realm);
        tok.eval(
            r#"
globalThis.__r = 'pending'; globalThis.__err = '';
navigator.serviceWorker.register('/sw.js').then(function () {
  globalThis.__r = 'registered';
}).catch(function (e) { globalThis.__err = e.name + ':' + e.message; });
"#,
        );
        tok.wait_for("__r !== 'pending' || __err !== ''", "sw parse deopt");
        assert_eq!(tok.read("__err"), "");
        assert_eq!(tok.read("__r"), "registered");
        drop(tok);
        let outcome = intercept(
            &phase.manager,
            "https://example.com/api",
            pluto_ipc::Destination::Fetch,
        );
        assert_eq!(
            outcome_text(&outcome),
            "200|content-type=text/plain;charset=UTF-8|with:1"
        );
    }

    // SW crash/EOF: terminate during a pending fetch
    // settles exactly once.
    {
        let routes = vec![(
            "https://example.com/sw.js",
            200,
            "self.addEventListener('activate', function (e) { \
               e.waitUntil(clients.claim()); }); \
             self.addEventListener('fetch', function (e) { \
               e.respondWith(new Promise(function () {})); });",
        )];
        let phase = setup_tok(&mut realm, &routes, SwWorkerEngine::Tok);
        let mut tok = Engine::Tok(&mut realm);
        tok.eval(
            r#"
globalThis.__r = 'pending'; globalThis.__err = '';
navigator.serviceWorker.register('/sw.js').then(function (reg) {
  globalThis.__reg = reg;
  globalThis.__r = 'registered';
}).catch(function (e) { globalThis.__err = e.name + ':' + e.message; });
"#,
        );
        tok.wait_for("__r !== 'pending' || __err !== ''", "sw crash setup");
        assert_eq!(tok.read("__err"), "");
        drop(tok);
        // Pending fetch, then unregister (terminates the
        // child): reply settles once with an error.
        let mut request = pluto_ipc::ResourceRequest::navigate(1, 7, 0, "https://example.com/api");
        request.destination = pluto_ipc::Destination::Fetch;
        let (tx, rx) = std::sync::mpsc::channel();
        let dispatched = phase.manager.intercept(
            &request,
            Box::new(move |outcome| {
                let _ = tx.send(outcome);
            }),
        );
        assert!(dispatched, "fetch dispatched to tok SW");
        std::thread::sleep(Duration::from_millis(300));
        assert!(phase.manager.unregister(ORIGIN), "unregister removes");
        let outcome = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("pending fetch settles on terminate");
        assert!(
            matches!(outcome, SwFetchOutcome::Error(_)),
            "pending fetch error on terminate, got {outcome:?}"
        );
        // Exactly once: no second reply.
        assert!(
            rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "fetch reply settled exactly once"
        );
    }

    // SW respawn: a fresh manager over the persisted
    // backend respawns the tok child from the persisted
    // source and serves fetch (ensure_active_handle path,
    // spawn under the manager lock).
    {
        let routes = vec![(
            "https://example.com/sw.js",
            200,
            "self.addEventListener('fetch', function (e) { \
               e.respondWith(new Response('from-persisted-tok-sw')); });",
        )];
        let phase = setup_tok(&mut realm, &routes, SwWorkerEngine::Tok);
        let mut tok = Engine::Tok(&mut realm);
        tok.eval(
            r#"
globalThis.__r = 'pending'; globalThis.__err = '';
navigator.serviceWorker.register('/sw.js').then(function () {
  globalThis.__r = 'registered';
}).catch(function (e) { globalThis.__err = e.name + ':' + e.message; });
"#,
        );
        tok.wait_for("__r !== 'pending' || __err !== ''", "sw respawn setup");
        assert_eq!(tok.read("__err"), "");
        drop(tok);
        let manager2 = SwManager::new(Arc::clone(&phase.memory) as Arc<dyn SwBackend>);
        manager2.set_worker_engine(SwWorkerEngine::Tok);
        manager2.set_fetch_backend(Arc::clone(&phase.backend) as Arc<dyn FetchBackend>);
        manager2.note_navigation(
            7,
            ORIGIN,
            Some(Arc::clone(&phase.backend) as Arc<dyn FetchBackend>),
        );
        let outcome = intercept(
            &manager2,
            "https://example.com/offline",
            pluto_ipc::Destination::Document,
        );
        assert_eq!(
            outcome_text(&outcome),
            "200|content-type=text/plain;charset=UTF-8|from-persisted-tok-sw"
        );
        assert!(manager2.unregister(ORIGIN));
    }
}

unsafe fn libc_close(fd: i32) {
    unsafe extern "C" {
        fn close(fd: i32) -> i32;
    }
    // SAFETY: caller owns the fd.
    unsafe { close(fd) };
}
