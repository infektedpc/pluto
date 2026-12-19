//! Differential proof for round R10: ServiceWorker +
//! Cache Storage shape depth (service_worker_family.js,
//! one implementation verbatim in both engines).
//!
//! The same page / dedicated-worker / service-worker
//! scripts run on QuickJS (worker + SW threads) and
//! tok-js (child processes via the `tok_worker_host`
//! example), against the same route backend and a fresh
//! `SwManager` per phase, and must produce identical
//! result strings: interface shape (ctors, chains, tags,
//! descriptors, illegal ctors, subclassing, brand
//! errors), container/registration/worker behaviour,
//! Cache/CacheStorage options (ignoreSearch /
//! ignoreMethod / ignoreVary over stored request
//! headers), clients, SW events (install/activate/fetch/
//! message, respondWith/waitUntil), cache-first fetch
//! interception, and honest manager rejections.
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

    fn wait_for(&mut self, predicate: &str, what: &str) {
        let deadline = Instant::now() + Duration::from_secs(25);
        loop {
            if self.read(&format!("String({predicate})")) == "true" {
                return;
            }
            if Instant::now() > deadline {
                let state =
                    self.read("String(globalThis.__r) + ' err=' + String(globalThis.__err)");
                panic!("timed out waiting for {what}: {state}");
            }
            self.run_turn();
            std::thread::sleep(Duration::from_millis(5));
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
    (tab, Phase { manager, routes })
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
    Phase { manager, routes }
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

// ------------------------------------------------------------ shared JS

/// Shape probe run verbatim in page / worker / SW realms.
/// Normalises the two engine-owned differences that are
/// not this family's to fix: a constructor's own
/// [[Prototype]] (Object in QuickJS, undefined in tok-js
/// for plain functions) and the error text for `new` on
/// an absent global.
const SHAPE_JS: &str = r#"
function ctorShape(name) {
  var c = globalThis[name];
  if (typeof c === 'undefined') return name + ':undef';
  var d = Object.getOwnPropertyDescriptor(globalThis, name);
  var proto = c.prototype;
  var parent = proto && Object.getPrototypeOf(proto);
  var parentName = parent === Object.prototype
    ? 'Object'
    : parent && parent.constructor
      ? parent.constructor.name : String(parent);
  return name + ':' + typeof c + '/' + c.name + '/' +
    c.length + '/tag=' + (proto && proto[Symbol.toStringTag]) +
    '/parent=' + parentName + '/enum=' + !!(d && d.enumerable);
}
function instShape(label, obj) {
  if (!obj) return label + ':' + String(obj);
  return label + ':ctor=' + (obj.constructor && obj.constructor.name) +
    '/tag=' + Object.prototype.toString.call(obj) +
    '/keys=' + Object.keys(obj).join(',');
}
function memberShape(iface, member) {
  var ctor = globalThis[iface];
  if (typeof ctor !== 'function' || !ctor.prototype) {
    return iface + '.' + member + ':noctor';
  }
  var d = Object.getOwnPropertyDescriptor(ctor.prototype, member);
  if (!d) return iface + '.' + member + ':absent';
  if (d.get || d.set) {
    return iface + '.' + member + ':accessor/get=' +
      (d.get ? d.get.name + '/' + d.get.length : '-') +
      '/set=' + (d.set ? d.set.name + '/' + d.set.length : '-') +
      '/enum=' + d.enumerable + '/conf=' + d.configurable;
  }
  return iface + '.' + member + ':method/' +
    (typeof d.value) + '/' + (d.value && d.value.name) + '/' +
    (d.value && d.value.length) + '/enum=' + d.enumerable +
    '/conf=' + d.configurable + '/writ=' + d.writable;
}
function illegalShape(name) {
  var c = globalThis[name];
  if (typeof c !== 'function') return 'new ' + name + ':absent';
  try {
    new c();
    return 'new ' + name + ':ok';
  } catch (e) {
    return 'new ' + name + ':' + e.name + ':' + e.message;
  }
}
function brandShape(label, fn) {
  try {
    var r = fn();
    return label + ':ok:' + String(r);
  } catch (e) {
    return label + ':' + e.name + ':' + e.message;
  }
}
var NAMES = ['ServiceWorkerContainer',
  'ServiceWorkerRegistration', 'ServiceWorker', 'Cache',
  'CacheStorage', 'Clients', 'Client', 'WindowClient',
  'ExtendableEvent', 'FetchEvent', 'InstallEvent',
  'ActivateEvent', 'ExtendableMessageEvent',
  'NavigationPreloadManager', 'PushManager',
  'PushSubscription', 'SyncManager',
  'PeriodicSyncManager', 'ServiceWorkerGlobalScope',
  'WorkerGlobalScope', 'DedicatedWorkerGlobalScope',
  'Navigator', 'WorkerNavigator', 'Request', 'Response',
  'Headers', 'MessageEvent', 'EventTarget'];
function shapeLines() {
  var out = NAMES.map(ctorShape);
  out.push(instShape('navSW',
    typeof navigator !== 'undefined'
      ? navigator.serviceWorker : null));
  out.push('navSWdescOwn=' +
    (typeof navigator !== 'undefined' &&
     !!Object.getOwnPropertyDescriptor(navigator,
       'serviceWorker')) +
    ' protoDesc=' +
    (typeof Navigator !== 'undefined' &&
     !!Object.getOwnPropertyDescriptor(Navigator.prototype,
       'serviceWorker')));
  out.push(instShape('caches',
    typeof caches !== 'undefined' ? caches : null));
  var cd = Object.getOwnPropertyDescriptor(globalThis,
    'caches');
  out.push('cachesDesc=' + (cd
    ? 'e=' + cd.enumerable + ',w=' + cd.writable +
      ',c=' + cd.configurable + ',get=' + typeof cd.get
    : 'absent'));
  out.push(instShape('registration',
    typeof registration !== 'undefined'
      ? registration : null));
  out.push(instShape('clients',
    typeof clients !== 'undefined' ? clients : null));
  out.push('skipWaiting=' +
    typeof (typeof skipWaiting !== 'undefined'
      ? skipWaiting : undefined) +
    (typeof skipWaiting === 'function'
      ? '/' + skipWaiting.name + '/' + skipWaiting.length
      : ''));
  out.push('isSecureContext=' + typeof isSecureContext +
    '/' + isSecureContext);
  out.push('realmDoc=' + typeof document + ' win=' +
    typeof window + ' selfEq=' + (self === globalThis) +
    ' globalTag=' + Object.prototype.toString.call(globalThis));
  ['ServiceWorkerContainer', 'ServiceWorkerRegistration',
   'ServiceWorker', 'Cache', 'CacheStorage', 'Clients',
   'Client', 'WindowClient', 'NavigationPreloadManager',
   'PushManager', 'PushSubscription', 'SyncManager',
   'PeriodicSyncManager'].forEach(function (name) {
    out.push(illegalShape(name));
  });
  return out;
}
"#;

const PAGE_MEMBERS_JS: &str = r#"
[
  ['ServiceWorkerContainer', 'register'],
  ['ServiceWorkerContainer', 'getRegistration'],
  ['ServiceWorkerContainer', 'getRegistrations'],
  ['ServiceWorkerContainer', 'ready'],
  ['ServiceWorkerContainer', 'controller'],
  ['ServiceWorkerContainer', 'startMessages'],
  ['ServiceWorkerContainer', 'oncontrollerchange'],
  ['ServiceWorkerContainer', 'onmessage'],
  ['ServiceWorkerContainer', 'onmessageerror'],
  ['ServiceWorkerContainer', 'addEventListener'],
  ['ServiceWorkerRegistration', 'scope'],
  ['ServiceWorkerRegistration', 'installing'],
  ['ServiceWorkerRegistration', 'waiting'],
  ['ServiceWorkerRegistration', 'active'],
  ['ServiceWorkerRegistration', 'updateViaCache'],
  ['ServiceWorkerRegistration', 'navigationPreload'],
  ['ServiceWorkerRegistration', 'pushManager'],
  ['ServiceWorkerRegistration', 'sync'],
  ['ServiceWorkerRegistration', 'periodicSync'],
  ['ServiceWorkerRegistration', 'update'],
  ['ServiceWorkerRegistration', 'unregister'],
  ['ServiceWorkerRegistration', 'showNotification'],
  ['ServiceWorkerRegistration', 'getNotifications'],
  ['ServiceWorkerRegistration', 'onupdatefound'],
  ['ServiceWorker', 'scriptURL'],
  ['ServiceWorker', 'state'],
  ['ServiceWorker', 'postMessage'],
  ['ServiceWorker', 'onstatechange'],
  ['ServiceWorker', 'onerror'],
  ['Cache', 'match'], ['Cache', 'matchAll'],
  ['Cache', 'add'], ['Cache', 'addAll'],
  ['Cache', 'put'], ['Cache', 'delete'],
  ['Cache', 'keys'],
  ['CacheStorage', 'open'], ['CacheStorage', 'has'],
  ['CacheStorage', 'delete'], ['CacheStorage', 'keys'],
  ['CacheStorage', 'match'],
  ['NavigationPreloadManager', 'enable'],
  ['NavigationPreloadManager', 'disable'],
  ['NavigationPreloadManager', 'setHeaderValue'],
  ['NavigationPreloadManager', 'getState'],
  ['PushManager', 'subscribe'],
  ['PushManager', 'getSubscription'],
  ['PushManager', 'permissionState'],
  ['PushSubscription', 'endpoint'],
  ['PushSubscription', 'expirationTime'],
  ['PushSubscription', 'options'],
  ['SyncManager', 'register'], ['SyncManager', 'getTags'],
  ['PeriodicSyncManager', 'register'],
  ['PeriodicSyncManager', 'getTags'],
  ['PeriodicSyncManager', 'unregister']
].map(function (pair) {
  return memberShape(pair[0], pair[1]);
}).join('\n')
"#;

const SW_MEMBERS_JS: &str = r#"
[
  ['Clients', 'matchAll'], ['Clients', 'get'],
  ['Clients', 'claim'], ['Clients', 'openWindow'],
  ['Client', 'id'], ['Client', 'url'],
  ['Client', 'type'], ['Client', 'frameType'],
  ['Client', 'postMessage'],
  ['WindowClient', 'focused'],
  ['WindowClient', 'visibilityState'],
  ['WindowClient', 'focus'], ['WindowClient', 'navigate'],
  ['ExtendableEvent', 'waitUntil'],
  ['FetchEvent', 'request'], ['FetchEvent', 'clientId'],
  ['FetchEvent', 'resultingClientId'],
  ['FetchEvent', 'preloadResponse'],
  ['FetchEvent', 'handled'], ['FetchEvent', 'respondWith'],
  ['ExtendableMessageEvent', 'data'],
  ['ExtendableMessageEvent', 'origin'],
  ['ExtendableMessageEvent', 'lastEventId'],
  ['ExtendableMessageEvent', 'source'],
  ['ExtendableMessageEvent', 'ports'],
  ['ExtendableMessageEvent', 'waitUntil']
].map(function (pair) {
  return memberShape(pair[0], pair[1]);
}).join('\n')
"#;

// ------------------------------------------------------------ page phase

const SW_SIMPLE: &str = r#"
self.addEventListener('install', function (e) {});
self.addEventListener('activate', function (e) {
  e.waitUntil(clients.claim());
});
self.addEventListener('message', function (e) {
  if (e.data === 'ping') e.source.postMessage('pong');
});
"#;

fn page_phase(engine: &mut Engine) -> Vec<String> {
    let mut out = Vec::new();
    engine.eval(&format!(
        "globalThis.__shape = (function () {{ {SHAPE_JS} \
         return shapeLines().join('\\n'); }})();"
    ));
    out.push(engine.read("__shape"));
    engine.eval(&format!(
        "globalThis.__members = (function () {{ {SHAPE_JS} \
         return ({PAGE_MEMBERS_JS}); }})();"
    ));
    out.push(engine.read("__members"));

    // Sync validation + brand errors + listener registry.
    engine.eval(&format!(
        r#"
globalThis.__sync = (function () {{
  {SHAPE_JS}
  var out = [];
  var sw = navigator.serviceWorker;
  out.push('container-instanceof=' +
    (sw instanceof ServiceWorkerContainer) + '/' +
    (sw instanceof EventTarget));
  out.push('caches-instanceof=' +
    (caches instanceof CacheStorage));
  out.push('window-caches=' + (window.caches === caches));
  out.push(brandShape('cache-match-brand', function () {{
    return Cache.prototype.match.call({{}} , '/x');
  }}));
  out.push(brandShape('storage-open-brand', function () {{
    return CacheStorage.prototype.open.call({{}} , 'x');
  }}));
  out.push(brandShape('container-register-brand',
    function () {{
      return ServiceWorkerContainer.prototype.register
        .call({{}} , '/sw.js');
    }}));
  out.push(brandShape('register-noargs', function () {{
    return sw.register();
  }}));
  out.push(brandShape('register-badtype', function () {{
    return sw.register('/sw.js', {{ type: 'bogus' }});
  }}));
  out.push(brandShape('register-baduvc', function () {{
    return sw.register('/sw.js',
      {{ updateViaCache: 'bogus' }});
  }}));
  out.push(brandShape('cache-open-noargs', function () {{
    return caches.open();
  }}));
  out.push(brandShape('startMessages', function () {{
    return sw.startMessages();
  }}));
  // Listener ordering: handler slot keeps its insertion
  // position when replaced; once + remove + capture.
  var seen = [];
  function a() {{ seen.push('a'); }}
  function b() {{ seen.push('b'); }}
  function c() {{ seen.push('c'); }}
  sw.addEventListener('messageerror', a);
  sw.onmessageerror = b;
  sw.addEventListener('messageerror', c);
  sw.onmessageerror = function () {{ seen.push('b2'); }};
  var ev = new Event('messageerror');
  sw.dispatchEvent(ev);
  out.push('order1=' + seen.join(',') + '/' +
    (ev.target === sw));
  seen = [];
  sw.removeEventListener('messageerror', a);
  sw.dispatchEvent(new Event('messageerror'));
  out.push('order2=' + seen.join(','));
  seen = [];
  sw.addEventListener('messageerror',
    function () {{ seen.push('once'); }}, {{ once: true }});
  sw.dispatchEvent(new Event('messageerror'));
  sw.dispatchEvent(new Event('messageerror'));
  out.push('order3=' + seen.join(','));
  out.push('handler-read=' +
    (typeof sw.onmessageerror) + '/' +
    (sw.oncontrollerchange === null) + '/' +
    (sw.onmessage === null));
  return out.join('\n');
}})();
"#
    ));
    out.push(engine.read("__sync"));

    // Async behaviour: register, managers, cache depth,
    // update/unregister. Sequential promise chain with
    // every step labelled; rejections recorded by name.
    engine.eval(
        r#"
globalThis.__r = 'pending'; globalThis.__err = '';
globalThis.__out = [];
function rec(text) { globalThis.__out.push(text); }
function errText(e) { return e.name + ':' + e.message; }
function settle(label, promise) {
  return Promise.resolve(promise).then(function (v) {
    rec(label + '=ok:' + String(v));
    return v;
  }, function (e) {
    rec(label + '=rej:' + errText(e));
    return undefined;
  });
}
var sw = navigator.serviceWorker;
var events = [];
sw.addEventListener('controllerchange', function (e) {
  events.push('cc:' + e.isTrusted + ':' +
    (e.target === sw) + ':' + e.eventPhase);
});
sw.addEventListener('message', function (e) {
  events.push('msg:' + e.data + ':' + e.origin + ':' +
    (e.source && e.source.constructor.name) + ':' +
    (e.source && e.source.state) + ':' +
    Array.isArray(e.ports) + ':' + e.ports.length);
});
var reg = null;
var cache = null;
settle('module', sw.register('/sw.js', { type: 'module' }))
.then(function () {
  return settle('cross-origin',
    sw.register('https://other.example/sw.js'));
}).then(function () {
  return settle('scope-widen',
    sw.register('/sub/sw.js', { scope: '/' }));
}).then(function () {
  return sw.register('/sw.js');
}).then(function (r) {
  reg = r;
  rec('reg=' + r.scope + '/' +
    (r instanceof ServiceWorkerRegistration) + '/' +
    (r instanceof EventTarget) + '/' +
    Object.prototype.toString.call(r));
  rec('workers=' + String(r.installing) + '/' +
    String(r.waiting) + '/' +
    (r.active && r.active.state) + '/' +
    (r.active && r.active.scriptURL) + '/' +
    (r.active instanceof ServiceWorker));
  rec('uvc=' + r.updateViaCache);
  rec('controller=' +
    (sw.controller && sw.controller.state) + '/' +
    (sw.controller === r.active));
  return sw.ready;
}).then(function (ready) {
  rec('ready=' + (ready === reg) + '/' + ready.scope);
  return sw.getRegistration();
}).then(function (found) {
  rec('getRegistration=' + (found === reg));
  return sw.getRegistration('/nope/');
}).then(function (found) {
  rec('getRegistration-url=' + (found === reg));
  return sw.getRegistration('https://other.example/');
}).then(function (found) {
  rec('getRegistration-miss=' + String(found));
  return sw.getRegistrations();
}).then(function (list) {
  rec('getRegistrations=' + list.length + '/' +
    (list[0] === reg));
  // Managers: honest shapes + rejections.
  rec('managers=' +
    Object.prototype.toString.call(r0(reg).navigationPreload) +
    '/' + Object.prototype.toString.call(reg.pushManager) +
    '/' + Object.prototype.toString.call(reg.sync) +
    '/' + Object.prototype.toString.call(reg.periodicSync) +
    '/' + (reg.pushManager === reg.pushManager));
  return settle('preload-state',
    reg.navigationPreload.getState().then(function (s) {
      return s.enabled + '/' + s.headerValue;
    }));
}).then(function () {
  return settle('preload-enable',
    reg.navigationPreload.enable());
}).then(function () {
  return settle('push-subscribe',
    reg.pushManager.subscribe({ userVisibleOnly: true }));
}).then(function () {
  return settle('push-getSubscription',
    reg.pushManager.getSubscription());
}).then(function () {
  return settle('push-permissionState',
    reg.pushManager.permissionState());
}).then(function () {
  rec('push-encodings=' +
    JSON.stringify(PushManager.supportedContentEncodings) +
    '/' + Object.isFrozen(
      PushManager.supportedContentEncodings));
  return settle('sync-register', reg.sync.register('tag'));
}).then(function () {
  return settle('sync-getTags', reg.sync.getTags()
    .then(function (t) { return t.length; }));
}).then(function () {
  return settle('periodic-register',
    reg.periodicSync.register('tag'));
}).then(function () {
  return settle('periodic-getTags',
    reg.periodicSync.getTags()
      .then(function (t) { return t.length; }));
}).then(function () {
  return settle('periodic-unregister',
    reg.periodicSync.unregister('tag'));
}).then(function () {
  return settle('showNotification',
    reg.showNotification('hi'));
}).then(function () {
  return settle('getNotifications',
    reg.getNotifications()
      .then(function (n) { return n.length; }));
}).then(function () {
  reg.active.postMessage('ping');
  return caches.open('v1');
}).then(function (c) {
  cache = c;
  rec('cache=' + Object.prototype.toString.call(c) + '/' +
    (c instanceof Cache));
  return caches.has('v1');
}).then(function (has) {
  rec('has=' + has);
  return caches.keys();
}).then(function (keys) {
  rec('storage-keys=' + keys.join(','));
  return cache.put('/a.txt?x=1', new Response('alpha', {
    headers: { 'x-a': '1' } }));
}).then(function () {
  return cache.match('/a.txt?x=1');
}).then(function (hit) {
  rec('match=' + hit.status + '/' +
    hit.headers.get('x-a') + '/' + hit.url);
  return hit.text();
}).then(function (text) {
  rec('match-text=' + text);
  return cache.match('/a.txt?x=2');
}).then(function (hit) {
  rec('match-search-miss=' + String(hit));
  return cache.match('/a.txt?x=2', { ignoreSearch: true });
}).then(function (hit) {
  return hit.text();
}).then(function (text) {
  rec('match-ignoreSearch=' + text);
  return cache.match(new Request('/a.txt?x=1',
    { method: 'POST', body: 'x' }));
}).then(function (hit) {
  rec('match-post-miss=' + String(hit));
  return cache.match(new Request('/a.txt?x=1',
    { method: 'POST', body: 'x' }), { ignoreMethod: true });
}).then(function (hit) {
  return hit.text();
}).then(function (text) {
  rec('match-ignoreMethod=' + text);
  // Vary: two entries, same URL, differing request header.
  return cache.put(new Request('/vary.txt',
    { headers: { 'x-lang': 'en' } }),
    new Response('english',
      { headers: { vary: 'x-lang' } }));
}).then(function () {
  return cache.put(new Request('/vary.txt',
    { headers: { 'x-lang': 'fr' } }),
    new Response('french',
      { headers: { vary: 'x-lang' } }));
}).then(function () {
  return cache.match(new Request('/vary.txt',
    { headers: { 'x-lang': 'en' } }));
}).then(function (hit) { return hit.text(); })
.then(function (text) {
  rec('vary-en=' + text);
  return cache.match(new Request('/vary.txt',
    { headers: { 'x-lang': 'de' } }));
}).then(function (hit) {
  rec('vary-de-miss=' + String(hit));
  return cache.match(new Request('/vary.txt',
    { headers: { 'x-lang': 'de' } }), { ignoreVary: true });
}).then(function (hit) { return hit.text(); })
.then(function (text) {
  rec('vary-ignoreVary=' + text);
  return cache.matchAll('/vary.txt',
    { ignoreVary: true });
}).then(function (list) {
  rec('vary-matchAll=' + list.length);
  return cache.keys('/vary.txt', { ignoreVary: true });
}).then(function (keys) {
  rec('vary-keys=' + keys.length + '/' +
    keys.map(function (k) {
      return k.headers.get('x-lang');
    }).sort().join(','));
  return cache.delete(new Request('/vary.txt',
    { headers: { 'x-lang': 'en' } }));
}).then(function (deleted) {
  rec('vary-delete-en=' + deleted);
  return cache.matchAll('/vary.txt',
    { ignoreVary: true });
}).then(function (list) {
  rec('vary-after-delete=' + list.length);
  return cache.add('/data.txt');
}).then(function () {
  return cache.match('/data.txt');
}).then(function (hit) { return hit.text(); })
.then(function (text) {
  rec('add=' + text);
  return settle('add-404', cache.add('/missing.txt'));
}).then(function () {
  return settle('addAll-duplicate',
    cache.addAll(['/data.txt', '/data.txt']));
}).then(function () {
  return settle('addAll-post', cache.addAll([
    new Request('/data.txt',
      { method: 'POST', body: 'x' })]));
}).then(function () {
  return cache.addAll([]);
}).then(function (v) {
  rec('addAll-empty=' + String(v));
  return settle('put-206', cache.put('/p.txt',
    new Response('part', { status: 206 })));
}).then(function () {
  return settle('put-vary-star', cache.put('/p.txt',
    new Response('x', { headers: { vary: '*' } })));
}).then(function () {
  return settle('put-post', cache.put(
    new Request('/p.txt', { method: 'POST', body: 'x' }),
    new Response('x')));
}).then(function () {
  return settle('put-fake', cache.put('/p.txt',
    { status: 200, arrayBuffer: function () {
        return Promise.resolve(new ArrayBuffer(0));
      } }));
}).then(function () {
  var used = new Response('used');
  return used.text().then(function () {
    return settle('put-bodyUsed',
      cache.put('/p.txt', used));
  });
}).then(function () {
  return settle('put-scheme',
    cache.put('ftp://example.com/x', new Response('x')));
}).then(function () {
  return cache.match('ftp://example.com/x');
}).then(function (hit) {
  rec('match-scheme=' + String(hit));
  return caches.match('/a.txt?x=1',
    { cacheName: 'v1' });
}).then(function (hit) {
  rec('storage-match-cacheName=' + !!hit);
  return caches.match('/a.txt?x=1',
    { cacheName: 'nope' });
}).then(function (hit) {
  rec('storage-match-cacheName-miss=' + String(hit));
  return caches.open('v2');
}).then(function (c2) {
  return c2.put('/only-v2.txt', new Response('v2'))
    .then(function () { return caches.keys(); });
}).then(function (keys) {
  rec('storage-keys2=' + keys.join(','));
  return caches.delete('v2');
}).then(function (deleted) {
  rec('storage-delete=' + deleted);
  return caches.has('v2');
}).then(function (has) {
  rec('storage-has-after=' + has);
  return cache.keys();
}).then(function (keys) {
  rec('keys=' + keys.map(function (k) {
    return k.url + '/' + k.method + '/' +
      k.constructor.name + '/' +
      Object.prototype.toString.call(k);
  }).sort().join('~'));
  return reg.update();
}).then(function (updated) {
  rec('update=' + (updated === reg) + '/' +
    updated.active.state);
  return reg.unregister();
}).then(function (removed) {
  rec('unregister=' + removed);
  return sw.getRegistration();
}).then(function (found) {
  rec('after-unregister=' + String(found) + '/' +
    String(sw.controller));
  rec('events=' + events.join('~'));
  globalThis.__r = globalThis.__out.join('\n');
}).catch(function (e) {
  globalThis.__err = errText(e) + '\n' +
    globalThis.__out.join('\n');
});
function r0(r) { return r; }
"#,
    );
    engine.wait_for("__r !== 'pending' || __err !== ''", "page async");
    assert_eq!(engine.read("__err"), "", "page async error");
    out.push(engine.read("__r"));

    // Reset hook: listeners cleared, shape restored.
    engine.eval(
        r#"
globalThis.__reset = (function () {
  var seen = [];
  navigator.serviceWorker.addEventListener('messageerror',
    function () { seen.push('hit'); });
  globalThis.__plutoResetServiceWorker();
  navigator.serviceWorker.dispatchEvent(
    new Event('messageerror'));
  return 'reset-seen=' + seen.length + '/' +
    Object.prototype.toString.call(
      navigator.serviceWorker) + '/' +
    Object.prototype.toString.call(caches) + '/' +
    isSecureContext;
})();
"#,
    );
    out.push(engine.read("__reset"));
    out
}

// ------------------------------------------------------------ worker phase

const WORKER_SCRIPT: &str = r#"
onmessage = function (e) {
  var out = [];
  try { runWorker(out); } catch (err) {
    postMessage('worker-throw:' + err.name + ':' +
      err.message + '\n' + out.join('\n'));
  }
};
function runWorker(out) {
  function rec(t) { out.push(t); }
  function errText(err) { return err.name + ':' + err.message; }
  rec('shape=' + SHAPE_LINES);
  rec('navSW=' + typeof navigator.serviceWorker + '/' +
    typeof registration + '/' + typeof clients + '/' +
    typeof skipWaiting);
  rec('scope=' + (self instanceof DedicatedWorkerGlobalScope) +
    '/' + (self instanceof WorkerGlobalScope) + '/' +
    (self instanceof EventTarget) + '/' +
    Object.prototype.toString.call(self));
  rec('location=' + location.href + '/' + location.origin);
  var req = new Request('/data.txt',
    { headers: { 'x-w': '1' } });
  rec('request=' + req.url + '/' + req.method + '/' +
    req.headers.get('x-w') + '/' +
    Object.prototype.toString.call(req));
  var res = new Response('worker-body',
    { status: 201, headers: { 'x-r': '2' } });
  rec('response=' + res.status + '/' + res.ok + '/' +
    res.headers.get('x-r') + '/' +
    Object.prototype.toString.call(res));
  var cache = null;
  caches.open('worker-cache').then(function (c) {
    cache = c;
    rec('cache=' + Object.prototype.toString.call(c));
    return c.put('/from-worker.txt',
      new Response('worker-wrote'));
  }).then(function () {
    return cache.match('/from-worker.txt');
  }).then(function (hit) { return hit.text(); })
  .then(function (text) {
    rec('cache-match=' + text);
    return cache.add('/data.txt');
  }).then(function () {
    return cache.keys();
  }).then(function (keys) {
    rec('cache-keys=' + keys.map(function (k) {
      return k.url;
    }).sort().join('~'));
    return fetch('/data.txt');
  }).then(function (r) {
    rec('fetch=' + r.status + '/' +
      Object.prototype.toString.call(r) + '/' +
      r.headers.get('content-type'));
    return r.text();
  }).then(function (text) {
    rec('fetch-text=' + text);
    postMessage(out.join('\n'));
  }).catch(function (err) {
    postMessage('worker-err:' + errText(err) + '\n' +
      out.join('\n'));
  });
}
"#;

fn worker_phase(engine: &mut Engine) -> Vec<String> {
    engine.eval(
        r#"
globalThis.__r = 'pending'; globalThis.__err = '';
var w = new Worker('/w.js');
w.onmessage = function (e) {
  globalThis.__r = e.data; w.terminate();
};
w.onerror = function (e) {
  globalThis.__err = 'worker-error:' + e.message;
};
w.postMessage('go');
"#,
    );
    engine.wait_for("__r !== 'pending' || __err !== ''", "worker phase");
    assert_eq!(engine.read("__err"), "", "worker phase error");
    let worker_out = engine.read("__r");
    // The worker's cache is the page's cache (same origin
    // store through the shared manager).
    engine.eval(
        r#"
globalThis.__r = 'pending'; globalThis.__err = '';
caches.match('/from-worker.txt').then(function (hit) {
  return hit ? hit.text() : 'miss';
}).then(function (text) {
  globalThis.__r = 'page-sees-worker-cache=' + text;
}).catch(function (e) {
  globalThis.__err = e.name + ':' + e.message;
});
"#,
    );
    engine.wait_for(
        "__r !== 'pending' || __err !== ''",
        "worker cache visibility",
    );
    assert_eq!(engine.read("__err"), "");
    vec![worker_out, engine.read("__r")]
}

// ------------------------------------------------------------ SW phase

const SW_SCRIPT: &str = r#"
var lifecycle = [];
self.addEventListener('install', function (e) {
  lifecycle.push('install:' + e.type + ':' +
    (e instanceof InstallEvent) + ':' +
    (e instanceof ExtendableEvent) + ':' +
    Object.prototype.toString.call(e) + ':' +
    typeof e.waitUntil);
  e.waitUntil(caches.open('v1').then(function (c) {
    return c.addAll(['/data.txt', '/page.html']);
  }));
});
self.addEventListener('activate', function (e) {
  lifecycle.push('activate:' + e.type + ':' +
    (e instanceof ActivateEvent) + ':' +
    (e instanceof ExtendableEvent));
  e.waitUntil(clients.claim());
});
self.addEventListener('fetch', function (e) {
  var url = new URL(e.request.url);
  if (url.pathname === '/api') {
    e.respondWith(new Response('synthetic', {
      status: 201, headers: { 'x-sw': 'yes' } }));
  } else if (url.pathname === '/data.txt') {
    e.respondWith(caches.match(e.request).then(
      function (hit) { return hit || fetch(e.request); }));
  } else if (url.pathname === '/boom') {
    e.respondWith(Promise.reject(new Error('nope')));
  } else if (url.pathname === '/bypass') {
    e.respondWith(fetch('/api').then(function (r) {
      return r.text().then(function (text) {
        return new Response('bypass:' + r.status + ':' +
          text);
      });
    }));
  } else if (url.pathname === '/whoami') {
    e.respondWith(new Response([
      'fetch-event=' + (e instanceof FetchEvent) + '/' +
        (e instanceof ExtendableEvent) + '/' +
        Object.prototype.toString.call(e),
      'request=' + e.request.method + '/' +
        e.request.mode + '/' + e.request.url,
      'clientId=' + e.clientId + '/' +
        e.resultingClientId,
      'preload=' + typeof e.preloadResponse.then + '/' +
        typeof e.handled.then,
      'registration=' + registration.scope + '/' +
        (registration.active &&
         registration.active.state) + '/' +
        (registration instanceof
         ServiceWorkerRegistration),
      'clients=' + Object.prototype.toString.call(clients),
      'skipWaiting=' + typeof skipWaiting,
      'scope=' + (self instanceof
        ServiceWorkerGlobalScope) + '/' +
        (self instanceof WorkerGlobalScope) + '/' +
        Object.prototype.toString.call(self),
      'lifecycle=' + lifecycle.join('~')
    ].join('|')));
  }
});
self.addEventListener('message', function (e) {
  function reply(text) { e.source.postMessage(text); }
  function errText(err) {
    return err.name + ':' + err.message;
  }
  if (e.data === 'shape') {
    reply('shape=' + SHAPE_LINES + '\n' + MEMBER_LINES);
  } else if (e.data === 'event') {
    reply([
      'event=' + (e instanceof ExtendableMessageEvent) +
        '/' + (e instanceof MessageEvent) + '/' +
        Object.prototype.toString.call(e),
      'data=' + e.data + ' origin=' + e.origin +
        ' lastEventId=' + JSON.stringify(e.lastEventId),
      'source=' + (e.source &&
        Object.prototype.toString.call(e.source)) + '/' +
        (e.source instanceof WindowClient) + '/' +
        (e.source instanceof Client) + '/' +
        e.source.id + '/' + e.source.url + '/' +
        e.source.type + '/' + e.source.frameType + '/' +
        e.source.focused + '/' +
        e.source.visibilityState,
      'ports=' + Array.isArray(e.ports) + '/' +
        e.ports.length,
      'waitUntil=' + typeof e.waitUntil
    ].join('\n'));
  } else if (e.data === 'clients') {
    clients.matchAll({ includeUncontrolled: true })
      .then(function (list) {
        var first = list[0];
        return clients.get(first.id).then(function (got) {
          return clients.matchAll({ type: 'worker' })
            .then(function (workers) {
              return clients.matchAll({ type: 'all' })
                .then(function (all) {
                  reply('clients=' + list.length + '/' +
                    first.url + '/' +
                    (got && got.id === first.id) + '/' +
                    workers.length + '/' + all.length);
                });
            });
        });
      }).catch(function (err) {
        reply('clients-err:' + errText(err));
      });
  } else if (e.data === 'honest') {
    var out = [];
    function settle(label, promise) {
      return Promise.resolve(promise).then(function (v) {
        out.push(label + '=ok:' + String(v));
      }, function (err) {
        out.push(label + '=rej:' + errText(err));
      });
    }
    settle('openWindow', clients.openWindow('/'))
    .then(function () {
      return clients.matchAll();
    }).then(function (list) {
      return settle('focus', list[0].focus())
        .then(function () {
          return settle('navigate',
            list[0].navigate('/x'));
        });
    }).then(function () {
      return settle('claim', clients.claim());
    }).then(function () {
      return settle('skipWaiting', skipWaiting());
    }).then(function () {
      return settle('get-missing', clients.get('nope'));
    }).then(function () {
      reply(out.join('\n'));
    });
  } else if (e.data === 'ctors') {
    var out = [];
    function brand(label, fn) {
      try {
        out.push(label + '=ok:' + String(fn()));
      } catch (err) {
        out.push(label + '=' + errText(err));
      }
    }
    var ee = new ExtendableEvent('install');
    out.push('ee=' + (ee instanceof ExtendableEvent) +
      '/' + (ee instanceof Event) + '/' + ee.type);
    brand('ee-waitUntil-inactive', function () {
      return ee.waitUntil(Promise.resolve());
    });
    var fe = new FetchEvent('fetch', {
      request: new Request('/api'), clientId: '7' });
    out.push('fe=' + (fe instanceof FetchEvent) + '/' +
      fe.request.url + '/' + fe.clientId + '/' +
      fe.resultingClientId);
    brand('fe-respondWith-inactive', function () {
      return fe.respondWith(new Response('x'));
    });
    brand('fe-no-request', function () {
      return new FetchEvent('fetch', {});
    });
    var me = new ExtendableMessageEvent('message', {
      data: 42, origin: 'https://example.com' });
    out.push('me=' + (me instanceof
      ExtendableMessageEvent) + '/' + me.data + '/' +
      me.origin + '/' + String(me.source));
    function SubInstall() {
      return Reflect.construct(InstallEvent,
        ['install'], SubInstall);
    }
    SubInstall.prototype =
      Object.create(InstallEvent.prototype);
    var sub = new SubInstall();
    out.push('subclass=' + (sub instanceof SubInstall) +
      '/' + (sub instanceof InstallEvent) + '/' +
      (sub instanceof ExtendableEvent) + '/' + sub.type);
    brand('clients-matchAll-brand', function () {
      return Clients.prototype.matchAll.call({});
    });
    brand('client-postMessage-brand', function () {
      return Client.prototype.postMessage.call({}, 'x');
    });
    reply(out.join('\n'));
  } else if (e.data === 'cache-put') {
    caches.open('shared').then(function (c) {
      return c.put('/from-sw.txt',
        new Response('sw-wrote'));
    }).then(function () {
      reply('cache-put-done');
    }).catch(function (err) {
      reply('cache-put-err:' + errText(err));
    });
  }
});
"#;

fn sw_phase(engine: &mut Engine, phase: &Phase) -> Vec<String> {
    let mut out = Vec::new();
    engine.eval(
        r#"
globalThis.__r = 'pending'; globalThis.__err = '';
globalThis.__msgs = [];
navigator.serviceWorker.addEventListener('message',
  function (e) { globalThis.__msgs.push(e.data); });
navigator.serviceWorker.register('/sw.js').then(
  function (reg) {
    globalThis.__reg = reg;
    return navigator.serviceWorker.ready;
  }).then(function () {
    globalThis.__r = 'registered';
  }).catch(function (e) {
    globalThis.__err = e.name + ':' + e.message;
  });
"#,
    );
    engine.wait_for("__r !== 'pending' || __err !== ''", "sw register");
    assert_eq!(engine.read("__err"), "", "sw register error");
    out.push(engine.read("__r"));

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

    for (index, message) in ["shape", "event", "clients", "honest", "ctors", "cache-put"]
        .iter()
        .enumerate()
    {
        engine.eval(&format!(
            "globalThis.__msgs = []; \
             navigator.serviceWorker.controller.postMessage({message:?});"
        ));
        engine.wait_for("__msgs.length === 1", "sw message reply");
        out.push(format!("{index}:{message}\n{}", engine.read("__msgs[0]")));
    }

    engine.eval(
        r#"
globalThis.__r = 'pending'; globalThis.__err = '';
caches.match('/from-sw.txt').then(function (hit) {
  return hit ? hit.text() : 'miss';
}).then(function (text) {
  globalThis.__r = 'page-sees-sw-cache=' + text;
}).catch(function (e) {
  globalThis.__err = e.name + ':' + e.message;
});
"#,
    );
    engine.wait_for("__r !== 'pending' || __err !== ''", "sw cache visibility");
    assert_eq!(engine.read("__err"), "");
    out.push(engine.read("__r"));
    out
}

// ------------------------------------------------------------ the test

fn assert_same(label: &str, left: &[String], right: &[String]) {
    if left == right {
        return;
    }
    let mut diff = String::new();
    for index in 0..left.len().max(right.len()) {
        let l = left.get(index).map(String::as_str).unwrap_or("<missing>");
        let r = right.get(index).map(String::as_str).unwrap_or("<missing>");
        if l == r {
            continue;
        }
        let l_lines: Vec<&str> = l.lines().collect();
        let r_lines: Vec<&str> = r.lines().collect();
        for line in 0..l_lines.len().max(r_lines.len()) {
            let ll = l_lines.get(line).copied().unwrap_or("<missing>");
            let rr = r_lines.get(line).copied().unwrap_or("<missing>");
            if ll != rr {
                diff.push_str(&format!(
                    "block {index} line {line}:\n  quick: {ll}\n  tok:   {rr}\n"
                ));
            }
        }
    }
    panic!("{label} differential:\n{diff}");
}

#[test]
fn dom_stage_serviceworker_differential() {
    let _exe = worker_exe();
    let mut realm = TokJsRealm::new().expect("claim tok-js realm");

    let page_routes = vec![
        ("https://example.com/sw.js", 200, SW_SIMPLE),
        ("https://example.com/data.txt", 200, "cached-data"),
        ("https://example.com/sub/sw.js", 200, SW_SIMPLE),
    ];
    let (quick_tab, _phase) = setup_quick(&page_routes, SwWorkerEngine::Quick);
    let mut quick = Engine::Quick(quick_tab);
    let quick_page = page_phase(&mut quick);
    drop(quick);

    let _phase = setup_tok(&mut realm, &page_routes, SwWorkerEngine::Tok);
    let mut tok = Engine::Tok(&mut realm);
    let tok_page = page_phase(&mut tok);
    drop(tok);

    assert_same("page serviceworker/cache", &quick_page, &tok_page);
    assert!(
        tok_page[0].contains("ServiceWorkerContainer:function/ServiceWorkerContainer/0"),
        "{}",
        tok_page[0]
    );
    assert!(tok_page[3].contains("vary-en=english"), "{}", tok_page[3]);
    assert!(
        tok_page[3].contains("vary-ignoreVary=english"),
        "{}",
        tok_page[3]
    );

    // Dedicated worker realm.
    let worker_script = WORKER_SCRIPT.replace(
        "SHAPE_LINES",
        &format!(
            "(function () {{ {SHAPE_JS} \
             return shapeLines().join('\\\\n'); }})()"
        ),
    );
    let worker_routes = vec![
        ("https://example.com/w.js", 200, worker_script.as_str()),
        ("https://example.com/data.txt", 200, "worker-data"),
    ];
    let (quick_tab, _phase) = setup_quick(&worker_routes, SwWorkerEngine::Quick);
    let mut quick = Engine::Quick(quick_tab);
    let quick_worker = worker_phase(&mut quick);
    drop(quick);

    let _phase = setup_tok(&mut realm, &worker_routes, SwWorkerEngine::Tok);
    let mut tok = Engine::Tok(&mut realm);
    let tok_worker = worker_phase(&mut tok);
    drop(tok);

    assert_same("worker cache", &quick_worker, &tok_worker);
    assert!(
        tok_worker[0].contains("cache-match=worker-wrote"),
        "{}",
        tok_worker[0]
    );
    assert_eq!(tok_worker[1], "page-sees-worker-cache=worker-wrote");

    // Service worker realm.
    let sw_script = SW_SCRIPT
        .replace(
            "SHAPE_LINES",
            &format!(
                "(function () {{ {SHAPE_JS} \
                 return shapeLines().join('\\\\n'); }})()"
            ),
        )
        .replace(
            "MEMBER_LINES",
            &format!(
                "(function () {{ {SHAPE_JS} \
                 return ({SW_MEMBERS_JS}); }})()"
            ),
        );
    let sw_routes = vec![
        ("https://example.com/sw.js", 200, sw_script.as_str()),
        ("https://example.com/data.txt", 200, "cached-data"),
        ("https://example.com/page.html", 200, "<p>cached page</p>"),
        ("https://example.com/api", 200, "network-api"),
    ];
    let (quick_tab, quick_phase) = setup_quick(&sw_routes, SwWorkerEngine::Quick);
    let mut quick = Engine::Quick(quick_tab);
    let quick_sw = sw_phase(&mut quick, &quick_phase);
    drop(quick);

    let tok_phase = setup_tok(&mut realm, &sw_routes, SwWorkerEngine::Tok);
    let mut tok = Engine::Tok(&mut realm);
    let tok_sw = sw_phase(&mut tok, &tok_phase);
    drop(tok);

    assert_same("service worker realm", &quick_sw, &tok_sw);
    assert!(tok_sw[1].contains("201"), "{:?}", tok_sw[1]);
    assert!(tok_sw[2].contains("cached-data"), "{:?}", tok_sw[2]);
    assert!(
        tok_sw[5].contains("bypass:200:network-api"),
        "{:?}",
        tok_sw[5]
    );
    assert!(
        tok_sw[6].contains("fetch-event=true/true"),
        "{:?}",
        tok_sw[6]
    );
}
