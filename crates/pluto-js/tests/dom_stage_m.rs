//! DOM stage M differential tests (worker/service-worker/
//! indexeddb/subtle/webgl/media/fonts/permissions/api178
//! remainder), own test process like dom_stage_l.rs. One
//! deterministic mock FetchBackend plus fresh
//! MemoryIdbBackend / SwManager(MemorySwBackend) per engine
//! run serve BOTH engines through the same seams QuickJS
//! uses (TabJs setters / TokJsRealm setters), so the
//! ordering log + console + error count compare directly.
//! See TOK-JS-EMBEDDING.md stage M.

use std::sync::Mutex;

use pluto_js::{EvalKind, JsEngine, JsValue, RealmConfig, TabJs, TokJsRealm};

static LOCK: Mutex<()> = Mutex::new(());

fn realm() -> (std::sync::MutexGuard<'static, ()>, TokJsRealm) {
    ensure_tok_worker_exe();
    let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    (guard, TokJsRealm::new().expect("claim tok-js realm"))
}

/// Worker cases spawn the real `--tok-worker` child; point
/// PLUTO_TOK_WORKER_EXE at the built example like
/// dom_stage_worker_canvas / tok_worker_sw do, else the
/// spawn re-execs this test binary and silently deopts to
/// the closure fallback.
fn ensure_tok_worker_exe() {
    if std::env::var_os("PLUTO_TOK_WORKER_EXE").is_some() {
        return;
    }
    let exe = std::env::current_exe().expect("current exe");
    let mut dir = exe.parent().expect("exe dir");
    let worker_exe = loop {
        let candidate = dir.join("examples").join("tok_worker_host");
        if candidate.exists() {
            break candidate;
        }
        match dir.parent() {
            Some(parent) => dir = parent,
            None => break candidate,
        }
    };
    assert!(
        worker_exe.exists(),
        "tok_worker_host example not built at {}; run: \
         cargo build -p pluto-js --features tok-js \
         --example tok_worker_host",
        worker_exe.display()
    );
    unsafe { std::env::set_var("PLUTO_TOK_WORKER_EXE", &worker_exe) };
}

const DIFF_DOC: &str = "<!doctype html><html><head><title>Test Page</title><link id=\"lk\" rel=\"stylesheet\" href=\"/s.css\"></head><body><div id=\"app\"><p id=\"para\">Hello</p><canvas id=\"cv\" width=\"4\" height=\"3\"></canvas><img id=\"im\" src=\"/i.png\" alt=\"hi\" width=\"10\"><a id=\"an\" href=\"/page?x=1#frag\" name=\"top\">link</a><form id=\"f\" action=\"/submit\"></form><video id=\"v\" src=\"/v.mp4\"></video><audio id=\"au\" src=\"/a.mp3\"></audio><iframe id=\"fr\" src=\"/frame.html\"></iframe><embed id=\"em\" src=\"/e.swf\"><map><area id=\"ar\" href=\"/area\"></map><script id=\"sc\" src=\"/s.js\"></script></div></body></html>";
const DIFF_ORIGIN: &str = "https://example.com/";

fn diff_host() -> pluto_js::bindings::test_host::TestHost {
    pluto_js::bindings::test_host::TestHost::from_html(DIFF_DOC)
}

/// Deterministic fetch mock: /sw.js (install listener),
/// /worker.js (echo worker), /beacon, /text; else 404.
struct MockFetchBackend {
    origin: Option<pluto_ipc::Origin>,
}

impl MockFetchBackend {
    fn new() -> Self {
        Self {
            origin: Some(pluto_ipc::Origin::from_url(DIFF_ORIGIN)),
        }
    }
}

impl pluto_js::bindings::fetch::FetchBackend for MockFetchBackend {
    fn document_origin(&self) -> Option<pluto_ipc::Origin> {
        self.origin.clone()
    }

    fn start_fetch(
        &self,
        request: pluto_js::bindings::fetch::FetchRequest,
        done: std::sync::mpsc::Sender<pluto_js::bindings::fetch::FetchCompletion>,
    ) {
        let id = request.id;
        let (tx, rx) = std::sync::mpsc::channel();
        self.start_stream_fetch(request, tx);
        let mut body = Vec::new();
        let mut status = 0;
        let mut error = None;
        for event in rx {
            match event {
                pluto_js::bindings::fetch::FetchStreamEvent::Headers { status: s, .. } => {
                    status = s
                }
                pluto_js::bindings::fetch::FetchStreamEvent::Chunk { bytes, .. } => {
                    body.extend_from_slice(&bytes)
                }
                pluto_js::bindings::fetch::FetchStreamEvent::Done { .. } => break,
                pluto_js::bindings::fetch::FetchStreamEvent::Error { error: e, .. } => {
                    error = Some(e);
                    break;
                }
            }
        }
        let result = match error {
            Some(e) => Err(e),
            None => Ok(pluto_js::bindings::fetch::FetchResponse {
                status,
                status_text: String::new(),
                headers: Vec::new(),
                body,
                response_type: pluto_js::bindings::fetch::ResponseType::Basic,
            }),
        };
        let _ = done.send(pluto_js::bindings::fetch::FetchCompletion { id, result });
    }

    fn start_stream_fetch(
        &self,
        request: pluto_js::bindings::fetch::FetchRequest,
        stream_tx: std::sync::mpsc::Sender<pluto_js::bindings::fetch::FetchStreamEvent>,
    ) {
        use pluto_js::bindings::fetch::{FetchStreamEvent, ResponseType};
        let id = request.id;
        let path = request
            .url
            .split("://")
            .nth(1)
            .map(|rest| match rest.find('/') {
                Some(at) => &rest[at..],
                None => "/",
            })
            .unwrap_or(&request.url)
            .to_string();
        let path = path.split(['?', '#']).next().unwrap_or("/").to_string();
        let fmp4: Vec<u8>;
        let (status, body): (u16, &[u8]) = match path.as_str() {
            // MSE differential fixture (real fragmented MP4).
            "/fmp4-av.mp4" => {
                fmp4 = decode_fixture_b64(include_str!(
                    "../../pluto-media/tests/fixtures/fmp4-tiny.mp4.b64"
                ));
                (200, &fmp4)
            }
            "/sw.js" => (
                200,
                b"self.addEventListener('install', function (e) {});",
            ),
            "/worker.js" => (
                200,
                b"postMessage('ready'); onmessage = function (e) { postMessage('echo:' + e.data); };",
            ),
            "/beacon" | "/text" => (200, b"hello"),
            _ => (404, b"nope"),
        };
        let _ = stream_tx.send(FetchStreamEvent::Headers {
            id,
            status,
            status_text: String::new(),
            headers: vec![("Content-Type".to_string(), "text/javascript".to_string())],
            response_type: ResponseType::Basic,
        });
        let _ = stream_tx.send(FetchStreamEvent::Chunk {
            id,
            bytes: body.to_vec(),
        });
        let _ = stream_tx.send(FetchStreamEvent::Done { id });
    }
}

fn decode_fixture_b64(input: &str) -> Vec<u8> {
    fn val(c: u8) -> u8 {
        match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => 0,
        }
    }
    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let mut out = Vec::with_capacity(clean.len() * 3 / 4);
    for chunk in clean.as_chunks::<4>().0 {
        let pad = chunk.iter().rev().take_while(|&&b| b == b'=').count();
        let n = ((val(chunk[0]) as u32) << 18)
            | ((val(chunk[1]) as u32) << 12)
            | ((val(chunk[2]) as u32) << 6)
            | (val(chunk[3]) as u32);
        out.push((n >> 16) as u8);
        if pad < 2 {
            out.push((n >> 8) as u8);
        }
        if pad < 1 {
            out.push(n as u8);
        }
    }
    out
}

fn fresh_idb() -> std::sync::Arc<dyn pluto_js::bindings::indexed_db::IdbBackend> {
    std::sync::Arc::new(pluto_js::bindings::indexed_db::MemoryIdbBackend::new())
}

fn fresh_sw() -> std::sync::Arc<pluto_js::bindings::service_worker::SwManager> {
    pluto_js::bindings::service_worker::SwManager::new(std::sync::Arc::new(
        pluto_js::bindings::service_worker::MemorySwBackend::new(),
    ))
}

fn diff_wrap(script: &str) -> String {
    format!(
        "(function () {{ try {{ var __r = (function () {{ {script} }})(); \
         return 'ok:' + String(__r); }} catch (e) {{ \
         return 'throw:' + (e && e.name) + ':' + (e && e.message) + \
         ':' + (e && e.code); }} }})()"
    )
}

fn diff_quick(script: &str) -> String {
    let mut tab = TabJs::new(&RealmConfig::default()).expect("quickjs tab");
    tab.set_dom_host(Box::new(diff_host()));
    tab.set_fetch_backend(std::sync::Arc::new(MockFetchBackend::new()));
    tab.set_sw_bypass_backend(std::sync::Arc::new(MockFetchBackend::new()));
    tab.set_idb_backend(fresh_idb());
    tab.set_service_worker_manager(fresh_sw());
    tab.set_sw_client(1);
    let value = tab
        .eval_value(&diff_wrap(script))
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    let console = tab.take_console_lines();
    format!("{value:?}|{console:?}")
}

fn diff_tok(realm: &mut TokJsRealm, script: &str) -> String {
    realm.set_dom_host(Box::new(diff_host()));
    realm.set_fetch_backend(std::sync::Arc::new(MockFetchBackend::new()));
    realm.set_sw_bypass_backend(std::sync::Arc::new(MockFetchBackend::new()));
    realm.set_idb_backend(fresh_idb());
    realm.set_service_worker_manager(fresh_sw());
    realm.set_sw_client(1);
    realm.set_virtual_clock(false);
    realm.set_visible(true);
    realm.take_script_errors();
    realm.take_console_lines();
    realm.reset_observers_custom_elements_selection();
    let _ = realm.eval_expr("__plutoResetStageL()");
    let _ = realm.eval_expr("__plutoResetStageM()");
    let value = realm
        .eval_expr(&diff_wrap(script))
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    let console = realm.take_console_lines();
    realm.reset_observers_custom_elements_selection();
    let _ = realm.eval_expr("__plutoResetStageL()");
    let _ = realm.eval_expr("__plutoResetStageM()");
    realm.clear_fetch_backend();
    realm.clear_idb_backend();
    realm.clear_dom_host();
    format!("{value:?}|{console:?}")
}

fn diff_async_wrap(script: &str) -> String {
    format!(
        "globalThis.__diffOut = []; \
         (function () {{ var out = globalThis.__diffOut; \
         try {{ {script} }} catch (e) {{ \
         out.push('throw:' + (e && e.name) + ':' + \
         (e && e.message)); }} }})();"
    )
}

fn normalize_console(console: Vec<(String, String)>) -> Vec<(String, String)> {
    console
        .into_iter()
        .filter(|(level, _)| level != "error")
        .collect()
}

fn diff_async_quick(script: &str) -> String {
    let mut tab = TabJs::new(&RealmConfig::default()).expect("quickjs tab");
    tab.set_dom_host(Box::new(diff_host()));
    tab.set_fetch_backend(std::sync::Arc::new(MockFetchBackend::new()));
    tab.set_sw_bypass_backend(std::sync::Arc::new(MockFetchBackend::new()));
    tab.set_idb_backend(fresh_idb());
    tab.set_service_worker_manager(fresh_sw());
    tab.set_sw_client(1);
    let _ = tab.eval_script(&diff_async_wrap(script), "diff.js");
    let idle = tab.run_until_idle();
    let value = tab
        .eval_value("__diffOut.join('|')")
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    let console = tab.take_console_lines();
    let errors = tab.script_errors().len();
    format!(
        "{value:?}|{:?}|errors={errors}|idle_ok={}",
        normalize_console(console),
        idle.is_ok()
    )
}

fn diff_async_tok(realm: &mut TokJsRealm, script: &str) -> String {
    realm.set_dom_host(Box::new(diff_host()));
    realm.set_fetch_backend(std::sync::Arc::new(MockFetchBackend::new()));
    realm.set_sw_bypass_backend(std::sync::Arc::new(MockFetchBackend::new()));
    realm.set_idb_backend(fresh_idb());
    realm.set_service_worker_manager(fresh_sw());
    realm.set_sw_client(1);
    realm.set_visible(true);
    realm.take_script_errors();
    realm.take_console_lines();
    realm.reset_observers_custom_elements_selection();
    let _ = realm.eval_expr("__plutoResetStageL()");
    let _ = realm.eval_expr("__plutoResetStageM()");
    realm.set_virtual_clock(true);
    let _ = realm.eval(EvalKind::Classic, &diff_async_wrap(script), "diff.js");
    let _ = realm.script_task_checkpoint();
    let idle = realm.run_until_idle();
    let value = realm
        .eval_expr("__diffOut.join('|')")
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    let console = realm.take_console_lines();
    let errors = realm.take_script_errors().len();
    realm.set_virtual_clock(false);
    realm.reset_timers();
    realm.reset_observers_custom_elements_selection();
    let _ = realm.eval_expr("__plutoResetStageL()");
    let _ = realm.eval_expr("__plutoResetStageM()");
    realm.clear_fetch_backend();
    realm.clear_idb_backend();
    realm.clear_dom_host();
    format!(
        "{value:?}|{:?}|errors={errors}|idle_ok={}",
        normalize_console(console),
        idle.is_ok()
    )
}

fn run_differential(
    realm: &mut TokJsRealm,
    scripts: &[(&str, &str)],
    async_scripts: bool,
) -> Vec<(String, String, String)> {
    let mut mismatches = Vec::new();
    for (name, script) in scripts {
        let (quick, tok) = if async_scripts {
            {
                let q = diff_async_quick(script);
                let t = diff_async_tok(realm, script);
                (q, t)
            }
        } else {
            {
                let q = diff_quick(script);
                let t = diff_tok(realm, script);
                (q, t)
            }
        };
        if quick != tok {
            mismatches.push((name.to_string(), quick, tok));
        }
    }
    mismatches
}

const DOM_STAGE_M_SYNC: &[(&str, &str)] = &[
    (
        "globals-typeof",
        r##"
        var names = ["Worker","MessageChannel","MessagePort",
          "BroadcastChannel","ServiceWorker",
          "ServiceWorkerRegistration","ServiceWorkerContainer",
          "Cache","CacheStorage","caches","indexedDB",
          "IDBFactory","IDBDatabase","IDBTransaction",
          "IDBObjectStore","IDBIndex","IDBRequest",
          "IDBOpenDBRequest","IDBCursor","IDBCursorWithValue",
          "IDBKeyRange","SubtleCrypto","CryptoKey",
          "WebGLRenderingContext","WebGLBuffer","WebGLShader",
          "WebGLProgram","WebGLTexture","WebGLUniformLocation",
          "WebGLActiveInfo","HTMLMediaElement","HTMLVideoElement",
          "HTMLAudioElement","HTMLImageElement",
          "HTMLAnchorElement","HTMLAreaElement","HTMLLinkElement",
          "HTMLScriptElement","HTMLIFrameElement","Image",
          "Audio","FontFace","FontFaceSet","LockManager","Lock",
          "Intl","DOMParser","XMLSerializer","DOMRect",
          "DOMPoint","DOMMatrix","scheduler","CSSStyleSheet",
          "DataTransfer","Option","SharedWorker","getBattery"];
        return names.map(function (n) {
          return n + "=" + typeof globalThis[n];
        }).join(",");
        "##,
    ),
    (
        "media-defaults",
        r##"
        var v = document.getElementById("v");
        var a = document.getElementById("au");
        return [v.tagName, v.paused, v.ended, v.currentTime,
          String(v.duration), v.volume, v.muted,
          typeof v.playbackRate, v.readyState, v.networkState,
          v.preload, v.controls, v.autoplay, v.loop, v.src,
          JSON.stringify(v.currentSrc),
          v.canPlayType("video/mp4"), v.canPlayType("bogus"),
          typeof v.play, typeof v.pause, typeof v.load,
          a.tagName, a.paused, v.videoWidth, v.videoHeight,
          JSON.stringify(v.poster), String(v.error),
          v.textTracks.length, String(v.buffered),
          typeof v.defaultPlaybackRate, typeof v.seekable,
          typeof v.onplay].join(",");
        "##,
    ),
    (
        "media-unregistered-setters",
        r##"
        var v = document.getElementById("v");
        v.volume = 0.5; v.muted = true; v.currentTime = 5;
        var played;
        try {
          var promise = v.play();
          // R15: play() with no source rejects
          // NotSupportedError in both engines; leaving it
          // unhandled made tok surface an
          // UnhandledPromiseRejection host error while
          // QuickJS swallowed it — catch and record.
          if (promise && promise.catch) {
            promise.catch(function (e) {
              globalThis.__playRejected = e.name;
            });
          }
          played = "no-throw:" + typeof (promise && promise.then);
        } catch (e) { played = e.name + ":" + e.message; }
        return [v.volume, v.muted, v.currentTime, played]
          .join(",");
        "##,
    ),
    (
        "audio-ctor",
        r##"
        var a = new Audio("/x.mp3");
        var b = new Audio();
        return [a.tagName, a.src, a.preload, b.tagName,
          JSON.stringify(b.src), a.paused].join(",");
        "##,
    ),
    (
        "image-defaults",
        r##"
        var im = document.getElementById("im");
        var made = new Image(5, 6);
        return [im.src, im.alt, im.width, im.height,
          im.complete, im.naturalWidth, im.naturalHeight,
          typeof im.decode, im.loading,
          JSON.stringify(im.crossOrigin), im.currentSrc,
          made.tagName, made.width, made.height,
          made.complete].join(",");
        "##,
    ),
    (
        "image-src-set",
        r##"
        var im = document.getElementById("im");
        im.src = "/other.png";
        return [im.src, im.currentSrc, im.complete,
          im.getAttribute("src")].join(",");
        "##,
    ),
    (
        "reflection",
        r##"
        var an = document.getElementById("an");
        var lk = document.getElementById("lk");
        var sc = document.getElementById("sc");
        var fr = document.getElementById("fr");
        var ar = document.getElementById("ar");
        var f = document.getElementById("f");
        return [an.href, typeof an.protocol, typeof an.host,
          lk.href, typeof lk.rel, lk.disabled, sc.src,
          typeof sc.type, typeof sc.async, fr.src,
          typeof fr.contentWindow, ar.href, typeof ar.alt,
          f.action].join(",");
        "##,
    ),
    (
        "document-collections",
        r##"
        return [document.images.length, document.links.length,
          document.forms.length, document.scripts.length,
          document.embeds.length, document.anchors.length,
          document.applets.length, document.plugins.length,
          document.all.length,
          document.images[0].id, document.links[0].id]
          .join(",");
        "##,
    ),
    (
        "webgl-shapes",
        r##"
        // Stage 1C: WebGL2RenderingContext hidden
        // (typeof below is "undefined"); getContext
        // ('webgl2') still null + error event.
        // R15: no GPU adapter in the sandbox means an
        // honest null + webglcontextcreationerror in both
        // engines (the old script dereferenced the null,
        // and engine TypeError text was the whole
        // "differential"). With an adapter the real
        // context is exercised the same way.
        var cv = document.getElementById("cv");
        var events = [];
        cv.addEventListener("webglcontextcreationerror",
          function (e) {
            events.push(e.type + ":" +
              e.constructor.name + ":" +
              (e.statusMessage.length > 0));
          });
        var gl = cv.getContext("webgl");
        var again = cv.getContext("webgl");
        var named = typeof WebGLRenderingContext;
        if (gl === null) {
          return ["null", named, again === null,
            events.join("+"),
            typeof WebGL2RenderingContext,
            cv.getContext("webgl2") === null,
            events.length].join(",");
        }
        var twoD = cv.getContext("2d");
        var px = new Uint8Array(4);
        gl.clearColor(1, 0, 0, 1);
        gl.clear(gl.COLOR_BUFFER_BIT);
        gl.readPixels(0, 0, 1, 1, gl.RGBA,
          gl.UNSIGNED_BYTE, px);
        return [typeof gl, gl.constructor.name,
          gl.canvas === cv, gl.drawingBufferWidth,
          gl.drawingBufferHeight, gl.TRIANGLES, gl.VERSION,
          gl.getParameter(gl.VERSION),
          gl.getParameter(gl.VENDOR),
          gl.getSupportedExtensions().join("+"),
          Array.from(px).join("."), again === gl,
          String(twoD), events.length].join(",");
        "##,
    ),
    (
        "fonts-shapes",
        r##"
        var face = new FontFace("X", "url(/x.woff2)");
        return [typeof document.fonts,
          document.fonts.constructor.name,
          document.fonts.status, typeof document.fonts.check,
          typeof document.fonts.load,
          typeof document.fonts.forEach, document.fonts.size,
          document.fonts.check("12px sans-serif"),
          face.family, face.status, typeof face.load].join(",");
        "##,
    ),
    (
        "permissions-unknown",
        r##"
        var seen;
        try {
          navigator.permissions.query({ name: "bogus" });
          seen = "no-throw";
        } catch (e) { seen = e.name + ":" + e.message; }
        return [typeof navigator.permissions.query, seen,
          typeof navigator.geolocation.getCurrentPosition,
          typeof navigator.mediaDevices.enumerateDevices,
          typeof navigator.clipboard.readText,
          typeof navigator.clipboard.writeText].join(",");
        "##,
    ),
    (
        "navigator-remainder",
        r##"
        return [navigator.vibrate(10), navigator.canShare(),
          typeof navigator.sendBeacon,
          typeof navigator.getBattery,
          JSON.stringify(navigator.userAgentData.toJSON()),
          typeof navigator.locks.request,
          typeof navigator.locks.query,
          navigator.userAgentData.mobile,
          navigator.userAgentData.platform].join(",");
        "##,
    ),
    (
        "api178-shapes",
        r##"
        var rect = new DOMRect(1, 2, 3, 4);
        var point = new DOMPoint(1, 2);
        var matrix = new DOMMatrix();
        var parsed = new DOMParser().parseFromString(
          "<p>hi</p>", "text/html");
        var serialized = new XMLSerializer()
          .serializeToString(document.getElementById("im"));
        return [JSON.stringify(rect), JSON.stringify(point),
          [matrix.a, matrix.b, matrix.c, matrix.d, matrix.e,
           matrix.f, matrix.is2D].join("."),
          parsed.body.innerHTML, serialized,
          Object.keys(Intl).join("+"),
          new Intl.DateTimeFormat("en-US").format(0),
          new Intl.NumberFormat("en-US").format(1234.5),
          typeof scheduler.postTask, typeof scheduler.yield,
          typeof AbortSignal.timeout, typeof AbortSignal.any,
          typeof AbortSignal.abort,
          document.styleSheets.length,
          document.adoptedStyleSheets.length,
          visualViewport.width, screen.width, screen.height,
          screen.orientation.type, typeof find,
          typeof reportError, typeof open, typeof close,
          JSON.stringify(name)].join(",");
        "##,
    ),
    (
        "css-stylesheet",
        r##"
        var sheet = new CSSStyleSheet();
        sheet.replaceSync("a { color: red; }");
        var rule = sheet.cssRules[0];
        return [sheet.cssRules.length, rule.selectorText,
          rule.style.color, typeof sheet.insertRule,
          typeof sheet.deleteRule].join(",");
        "##,
    ),
    (
        "illegal-ctors",
        r##"
        var names = ["ServiceWorker",
          "ServiceWorkerRegistration", "ServiceWorkerContainer",
          "SubtleCrypto", "CryptoKey", "LockManager", "Lock",
          "Animation", "KeyframeEffect"];
        return names.map(function (n) {
          try { new globalThis[n](); return n + ":built"; }
          catch (e) { return n + ":" + e.name; }
        }).join(",");
        "##,
    ),
    (
        "event-ctors",
        r##"
        var names = ["MouseEvent","KeyboardEvent",
          "PointerEvent","WheelEvent","TouchEvent",
          "FocusEvent","InputEvent","CompositionEvent",
          "ClipboardEvent","DragEvent","HashChangeEvent",
          "PopStateEvent","PageTransitionEvent","StorageEvent",
          "BeforeUnloadEvent","PromiseRejectionEvent",
          "ErrorEvent","MessageEvent","AnimationEvent",
          "TransitionEvent","DeviceMotionEvent",
          "DeviceOrientationEvent","GamepadEvent",
          "SecurityPolicyViolationEvent"];
        return names.map(function (n) {
          var e = new globalThis[n]("x");
          return n + "=" + e.type;
        }).join(",");
        "##,
    ),
    (
        "worker-ctor-errors",
        r##"
        var seen = [];
        function attempt(label, fn) {
          try { fn(); seen.push(label + ":built"); }
          catch (e) {
            seen.push(label + ":" + e.name + ":" + e.message);
          }
        }
        attempt("cross", function () {
          return new Worker("https://other.example/w.js");
        });
        attempt("type", function () {
          return new Worker("/w.js", { type: "bogus" });
        });
        attempt("nonew", function () { return Worker("/w.js"); });
        attempt("blob", function () {
          return new Worker("blob:https://example.com/nope");
        });
        attempt("scheme", function () {
          return new Worker("ftp://example.com/w.js");
        });
        return seen.join(",");
        "##,
    ),
    (
        "subtle-shapes",
        r##"
        return [typeof crypto.subtle, typeof crypto.subtle.digest,
          typeof crypto.subtle.generateKey,
          typeof crypto.subtle.importKey,
          typeof crypto.subtle.exportKey,
          typeof crypto.subtle.sign,
          typeof crypto.subtle.verify,
          typeof crypto.subtle.encrypt,
          typeof crypto.subtle.decrypt,
          typeof crypto.subtle.deriveBits,
          typeof crypto.subtle.deriveKey,
          typeof crypto.subtle.wrapKey,
          typeof crypto.subtle.unwrapKey].join(",");
        "##,
    ),
    (
        "idb-shapes",
        r##"
        return [typeof indexedDB,
          indexedDB.constructor.name, typeof indexedDB.open,
          typeof indexedDB.deleteDatabase,
          typeof indexedDB.databases,
          typeof IDBKeyRange.only,
          typeof IDBKeyRange.bound,
          IDBKeyRange.bound(1, 5).lower,
          IDBKeyRange.bound(1, 5).upper].join(",");
        "##,
    ),
    (
        "sw-container-shapes",
        r##"
        var sw = navigator.serviceWorker;
        return [sw.constructor.name, typeof sw.register,
          typeof sw.getRegistration,
          typeof sw.getRegistrations, String(sw.controller),
          typeof sw.ready, typeof sw.startMessages].join(",");
        "##,
    ),
];

const DOM_STAGE_M_ASYNC: &[(&str, &str)] = &[
    (
        "worker-blob-echo",
        r##"
        var url = URL.createObjectURL(new Blob([
          "postMessage('ready'); onmessage = function (e) {" +
          " postMessage('echo:' + e.data); };"]));
        var w = new Worker(url);
        w.onmessage = function (e) {
          out.push("msg:" + e.data + ":" + e.origin);
          if (e.data === "ready") w.postMessage("hi");
          else w.terminate();
        };
        w.onerror = function (e) {
          out.push("err:" + e.message);
        };
        "##,
    ),
    (
        "worker-url-echo",
        r##"
        var w = new Worker("/worker.js");
        w.postMessage("early");
        w.onmessage = function (e) {
          out.push("msg:" + e.data + ":" + e.origin);
          if (e.data !== "ready") w.terminate();
        };
        w.onerror = function (e) {
          out.push("err:" + e.message);
        };
        "##,
    ),
    (
        "worker-data-error",
        r##"
        var w = new Worker(
          "data:text/javascript,throw new Error('boom')");
        w.onmessage = function (e) {
          out.push("msg:" + e.data);
        };
        w.onerror = function (e) {
          out.push("err:" + e.message + ":" +
            (e.filename.indexOf("data:") === 0));
        };
        "##,
    ),
    (
        "worker-404",
        r##"
        var w = new Worker("/missing.js");
        w.onerror = function (e) {
          out.push("err:" + e.message);
        };
        w.onmessage = function (e) {
          out.push("msg:" + e.data);
        };
        "##,
    ),
    (
        "worker-terminate",
        r##"
        var url = URL.createObjectURL(new Blob([
          "onmessage = function (e) { postMessage(e.data); };"]));
        var w = new Worker(url);
        w.onmessage = function (e) {
          out.push("msg:" + e.data);
        };
        w.terminate();
        w.postMessage("late");
        out.push("terminated");
        "##,
    ),
    (
        "sw-register",
        r##"
        navigator.serviceWorker.getRegistration()
          .then(function (before) {
            out.push("before:" + String(before));
            return navigator.serviceWorker.register("/sw.js");
          })
          .then(function (reg) {
            out.push("scope:" + reg.scope);
            out.push("active:" + (reg.active &&
              reg.active.state) + ":" + (reg.active &&
              reg.active.scriptURL));
            out.push("installing:" + String(reg.installing));
            out.push("waiting:" + String(reg.waiting));
            out.push("controller:" +
              !!navigator.serviceWorker.controller);
            return navigator.serviceWorker.ready;
          })
          .then(function (reg) {
            out.push("ready:" + reg.scope);
            return navigator.serviceWorker.getRegistrations();
          })
          .then(function (regs) {
            out.push("regs:" + regs.length);
          })
          .catch(function (e) {
            out.push("reject:" + e.name + ":" + e.message);
          });
        "##,
    ),
    (
        "sw-unregister",
        r##"
        navigator.serviceWorker.register("/sw.js")
          .then(function (reg) { return reg.unregister(); })
          .then(function (gone) {
            out.push("unregistered:" + gone);
            return navigator.serviceWorker.getRegistration();
          })
          .then(function (reg) {
            out.push("after:" + String(reg));
          })
          .catch(function (e) {
            out.push("reject:" + e.name + ":" + e.message);
          });
        "##,
    ),
    (
        "sw-register-404",
        r##"
        navigator.serviceWorker.register("/missing-sw.js")
          .then(function () { out.push("registered"); })
          .catch(function (e) {
            out.push("reject:" + e.name + ":" + e.message);
          });
        "##,
    ),
    (
        "sw-register-cross-origin",
        r##"
        navigator.serviceWorker
          .register("https://other.example/sw.js")
          .then(function () { out.push("registered"); })
          .catch(function (e) {
            out.push("reject:" + e.name + ":" + e.message);
          });
        "##,
    ),
    (
        "caches-basic",
        r##"
        caches.open("c1").then(function (cache) {
          out.push("cache:" + cache.constructor.name);
          return cache.put("/text", new Response("hello"))
            .then(function () {
              return cache.match("/text");
            })
            .then(function (res) { return res.text(); })
            .then(function (text) {
              out.push("text:" + text);
              return caches.keys();
            })
            .then(function (keys) {
              out.push("keys:" + keys.join("+"));
              return caches.has("c1");
            })
            .then(function (has) {
              out.push("has:" + has);
              return caches.delete("c1");
            })
            .then(function (gone) {
              out.push("deleted:" + gone);
            });
        }).catch(function (e) {
          out.push("reject:" + e.name + ":" + e.message);
        });
        "##,
    ),
    (
        "caches-add-matchall",
        r##"
        caches.open("c2").then(function (cache) {
          return cache.add("/text").then(function () {
            return cache.matchAll();
          }).then(function (all) {
            out.push("all:" + all.length);
            return cache.keys();
          }).then(function (keys) {
            out.push("keys:" + keys.map(function (r) {
              return r.url;
            }).join("+"));
            return cache.delete("/text");
          }).then(function (gone) {
            out.push("entry-deleted:" + gone);
            return cache.match("/text");
          }).then(function (res) {
            out.push("after:" + String(res));
          });
        }).catch(function (e) {
          out.push("reject:" + e.name + ":" + e.message);
        });
        "##,
    ),
    (
        "caches-errors",
        r##"
        caches.open("c3").then(function (cache) {
          return cache.add("/missing").then(function () {
            out.push("added-missing");
          }, function (e) {
            out.push("add-404:" + e.name + ":" + e.message);
          }).then(function () {
            return cache.put("/text",
              new Response("x", { status: 206 }));
          }).then(function () {
            out.push("put-206");
          }, function (e) {
            out.push("put-206-reject:" + e.name + ":" +
              e.message);
          });
        }).catch(function (e) {
          out.push("reject:" + e.name + ":" + e.message);
        });
        "##,
    ),
    (
        "idb-basic",
        r##"
        var req = indexedDB.open("db1", 1);
        req.onupgradeneeded = function (e) {
          out.push("upgrade:" + e.oldVersion + ":" +
            e.newVersion);
          var db = req.result;
          var store = db.createObjectStore("s",
            { keyPath: "id" });
          store.createIndex("byName", "name");
        };
        req.onsuccess = function () {
          var db = req.result;
          out.push("db:" + db.name + ":" + db.version + ":" +
            Array.from(db.objectStoreNames).join("+"));
          var tx = db.transaction("s", "readwrite");
          tx.objectStore("s").put({ id: 1, name: "a" });
          tx.oncomplete = function () {
            out.push("tx-complete");
            var get = db.transaction("s").objectStore("s")
              .get(1);
            get.onsuccess = function () {
              out.push("got:" + JSON.stringify(get.result));
            };
          };
        };
        req.onerror = function () {
          out.push("error:" + req.error.name);
        };
        "##,
    ),
    (
        "idb-crud-count",
        r##"
        var req = indexedDB.open("db2", 1);
        req.onupgradeneeded = function () {
          req.result.createObjectStore("s", { keyPath: "id" });
        };
        req.onsuccess = function () {
          var db = req.result;
          var tx = db.transaction("s", "readwrite");
          var store = tx.objectStore("s");
          store.add({ id: 1, name: "a" });
          store.add({ id: 2, name: "b" });
          store.put({ id: 2, name: "bb" });
          store.delete(1);
          tx.oncomplete = function () {
            var read = db.transaction("s").objectStore("s");
            var count = read.count();
            count.onsuccess = function () {
              out.push("count:" + count.result);
            };
            var all = read.getAll();
            all.onsuccess = function () {
              out.push("all:" + JSON.stringify(all.result));
            };
            var keys = read.getAllKeys();
            keys.onsuccess = function () {
              out.push("keys:" + JSON.stringify(keys.result));
            };
          };
        };
        "##,
    ),
    (
        "idb-index-cursor",
        r##"
        var req = indexedDB.open("db3", 1);
        req.onupgradeneeded = function () {
          var store = req.result.createObjectStore("s",
            { keyPath: "id" });
          store.createIndex("byName", "name");
        };
        req.onsuccess = function () {
          var db = req.result;
          var tx = db.transaction("s", "readwrite");
          var store = tx.objectStore("s");
          store.put({ id: 1, name: "b" });
          store.put({ id: 2, name: "a" });
          store.put({ id: 3, name: "a" });
          tx.oncomplete = function () {
            var index = db.transaction("s").objectStore("s")
              .index("byName");
            var got = index.getAll("a");
            got.onsuccess = function () {
              out.push("index-all:" +
                JSON.stringify(got.result));
            };
            var cursorReq = index.openCursor();
            var seen = [];
            cursorReq.onsuccess = function () {
              var cursor = cursorReq.result;
              if (cursor) {
                seen.push(cursor.key + "=" + cursor.value.id);
                cursor.continue();
              } else {
                out.push("cursor:" + seen.join("+"));
              }
            };
          };
        };
        "##,
    ),
    (
        "idb-keyrange-autoincrement",
        r##"
        var req = indexedDB.open("db4", 1);
        req.onupgradeneeded = function () {
          req.result.createObjectStore("s",
            { autoIncrement: true });
        };
        req.onsuccess = function () {
          var db = req.result;
          var tx = db.transaction("s", "readwrite");
          var store = tx.objectStore("s");
          var k1 = store.add("one");
          var k2 = store.add("two");
          var k3 = store.add("three");
          k1.onsuccess = function () {
            out.push("k1:" + k1.result);
          };
          k2.onsuccess = function () {
            out.push("k2:" + k2.result);
          };
          k3.onsuccess = function () {
            out.push("k3:" + k3.result);
          };
          tx.oncomplete = function () {
            var range = IDBKeyRange.bound(2, 3);
            var all = db.transaction("s").objectStore("s")
              .getAll(range);
            all.onsuccess = function () {
              out.push("range:" + JSON.stringify(all.result));
            };
          };
        };
        "##,
    ),
    (
        "idb-abort-clear",
        r##"
        var req = indexedDB.open("db5", 1);
        req.onupgradeneeded = function () {
          req.result.createObjectStore("s", { keyPath: "id" });
        };
        req.onsuccess = function () {
          var db = req.result;
          var tx = db.transaction("s", "readwrite");
          tx.objectStore("s").put({ id: 1 });
          tx.onabort = function () { out.push("aborted"); };
          tx.abort();
          var check = db.transaction("s").objectStore("s")
            .count();
          check.onsuccess = function () {
            out.push("count-after-abort:" + check.result);
            var clearTx = db.transaction("s", "readwrite");
            clearTx.objectStore("s").put({ id: 2 });
            clearTx.objectStore("s").clear();
            clearTx.oncomplete = function () {
              var after = db.transaction("s")
                .objectStore("s").count();
              after.onsuccess = function () {
                out.push("count-after-clear:" + after.result);
              };
            };
          };
        };
        "##,
    ),
    (
        "idb-delete-databases",
        r##"
        var req = indexedDB.open("db6", 1);
        req.onupgradeneeded = function () {
          req.result.createObjectStore("s");
        };
        req.onsuccess = function () {
          req.result.close();
          indexedDB.databases().then(function (list) {
            out.push("databases:" + list.map(function (d) {
              return d.name + "@" + d.version;
            }).join("+"));
            var del = indexedDB.deleteDatabase("db6");
            del.onsuccess = function () {
              out.push("deleted");
              indexedDB.databases().then(function (after) {
                out.push("after:" + after.length);
              });
            };
          });
        };
        "##,
    ),
    (
        "idb-versionchange",
        r##"
        var first = indexedDB.open("db7", 1);
        first.onupgradeneeded = function () {
          first.result.createObjectStore("s");
        };
        first.onsuccess = function () {
          var db = first.result;
          db.onversionchange = function (e) {
            out.push("versionchange:" + e.oldVersion + ":" +
              e.newVersion);
            db.close();
          };
          var second = indexedDB.open("db7", 2);
          second.onupgradeneeded = function (e) {
            out.push("upgrade2:" + e.oldVersion + ":" +
              e.newVersion);
            second.result.createObjectStore("t");
          };
          second.onsuccess = function () {
            out.push("v2:" + second.result.version + ":" +
              Array.from(second.result.objectStoreNames)
                .join("+"));
          };
        };
        "##,
    ),
    (
        "subtle-digest",
        r##"
        function hex(buf) {
          return Array.from(new Uint8Array(buf)).map(
            function (b) {
              return b.toString(16).padStart(2, "0");
            }).join("");
        }
        crypto.subtle.digest("SHA-256",
          new TextEncoder().encode("abc"))
          .then(function (buf) {
            out.push("sha256:" + hex(buf));
            return crypto.subtle.digest("SHA-1",
              new TextEncoder().encode("abc"));
          })
          .then(function (buf) {
            out.push("sha1:" + hex(buf));
            return crypto.subtle.digest("MD5",
              new Uint8Array(0));
          })
          .then(function () { out.push("md5-ok"); },
            function (e) {
              out.push("md5:" + e.name + ":" + e.message);
            });
        "##,
    ),
    (
        "subtle-aes-gcm",
        r##"
        function bytes(buf) {
          return Array.from(new Uint8Array(buf)).join(".");
        }
        crypto.subtle.importKey("raw", new Uint8Array(32),
          "AES-GCM", true, ["encrypt", "decrypt"])
          .then(function (key) {
            out.push("key:" + key.type + ":" +
              key.extractable + ":" +
              JSON.stringify(key.algorithm) + ":" +
              key.usages.join("+"));
            return crypto.subtle.encrypt(
              { name: "AES-GCM", iv: new Uint8Array(12) },
              key, new TextEncoder().encode("hello"))
              .then(function (cipher) {
                out.push("cipher:" + bytes(cipher));
                return crypto.subtle.decrypt(
                  { name: "AES-GCM", iv: new Uint8Array(12) },
                  key, cipher);
              });
          })
          .then(function (plain) {
            out.push("plain:" +
              new TextDecoder().decode(plain));
          })
          .catch(function (e) {
            out.push("reject:" + e.name + ":" + e.message);
          });
        "##,
    ),
    (
        "subtle-aes-cbc-hmac",
        r##"
        function bytes(buf) {
          return Array.from(new Uint8Array(buf)).join(".");
        }
        crypto.subtle.importKey("raw",
          new Uint8Array(16).fill(7), "AES-CBC", true,
          ["encrypt", "decrypt"])
          .then(function (key) {
            return crypto.subtle.encrypt(
              { name: "AES-CBC", iv: new Uint8Array(16) },
              key, new TextEncoder().encode("hello world!"))
              .then(function (cipher) {
                out.push("cbc:" + bytes(cipher));
                return crypto.subtle.decrypt(
                  { name: "AES-CBC", iv: new Uint8Array(16) },
                  key, cipher);
              });
          })
          .then(function (plain) {
            out.push("cbc-plain:" +
              new TextDecoder().decode(plain));
            return crypto.subtle.importKey("raw",
              new Uint8Array(32).fill(3),
              { name: "HMAC", hash: "SHA-256" }, true,
              ["sign", "verify"]);
          })
          .then(function (key) {
            return crypto.subtle.sign("HMAC", key,
              new TextEncoder().encode("msg"))
              .then(function (sig) {
                out.push("hmac:" + bytes(sig));
                return crypto.subtle.verify("HMAC", key, sig,
                  new TextEncoder().encode("msg"));
              });
          })
          .then(function (ok) { out.push("verify:" + ok); })
          .catch(function (e) {
            out.push("reject:" + e.name + ":" + e.message);
          });
        "##,
    ),
    (
        "subtle-generate-export",
        r##"
        crypto.subtle.generateKey(
          { name: "AES-GCM", length: 128 }, true,
          ["encrypt", "decrypt"])
          .then(function (key) {
            out.push("generated:" + key.type + ":" +
              key.algorithm.name + ":" + key.algorithm.length +
              ":" + key.usages.join("+"));
            return crypto.subtle.exportKey("raw", key);
          })
          .then(function (raw) {
            out.push("raw-length:" + raw.byteLength);
            return crypto.subtle.generateKey(
              { name: "HMAC", hash: "SHA-256" }, true,
              ["sign", "verify"]);
          })
          .then(function (key) {
            out.push("hmac-key:" + key.type + ":" +
              key.algorithm.name);
            return crypto.subtle.exportKey("jwk", key);
          })
          .then(function (jwk) {
            out.push("jwk:" + jwk.kty + ":" + jwk.alg + ":" +
              typeof jwk.k);
          })
          .catch(function (e) {
            out.push("reject:" + e.name + ":" + e.message);
          });
        "##,
    ),
    (
        "subtle-derive",
        r##"
        function bytes(buf) {
          return Array.from(new Uint8Array(buf)).join(".");
        }
        crypto.subtle.importKey("raw",
          new TextEncoder().encode("password"), "PBKDF2",
          false, ["deriveBits"])
          .then(function (key) {
            return crypto.subtle.deriveBits(
              { name: "PBKDF2", salt: new Uint8Array(8),
                iterations: 100, hash: "SHA-256" },
              key, 128);
          })
          .then(function (bits) {
            out.push("pbkdf2:" + bytes(bits));
            return crypto.subtle.importKey("raw",
              new Uint8Array(32).fill(9), "HKDF", false,
              ["deriveBits"]);
          })
          .then(function (key) {
            return crypto.subtle.deriveBits(
              { name: "HKDF", hash: "SHA-256",
                salt: new Uint8Array(4),
                info: new Uint8Array(4) }, key, 128);
          })
          .then(function (bits) {
            out.push("hkdf:" + bytes(bits));
          })
          .catch(function (e) {
            out.push("reject:" + e.name + ":" + e.message);
          });
        "##,
    ),
    (
        "subtle-errors",
        r##"
        crypto.subtle.generateKey({ name: "RSA-OAEP" }, true,
          ["encrypt"])
          .then(function () { out.push("rsa-ok"); },
            function (e) {
              out.push("rsa:" + e.name + ":" + e.message);
            })
          .then(function () {
            return crypto.subtle.importKey("raw",
              new Uint8Array(32), "AES-GCM", true,
              ["encrypt"]);
          })
          .then(function (key) {
            return crypto.subtle.wrapKey("raw", key, key,
              "AES-GCM");
          })
          .then(function () { out.push("wrap-ok"); },
            function (e) {
              out.push("wrap:" + e.name + ":" + e.message);
            })
          .then(function () {
            return crypto.subtle.encrypt(
              { name: "AES-GCM" }, {}, new Uint8Array(1));
          })
          .then(function () { out.push("badkey-ok"); },
            function (e) {
              out.push("badkey:" + e.name + ":" + e.message);
            });
        "##,
    ),
    (
        "fonts-ready-load",
        r##"
        document.fonts.ready.then(function (set) {
          out.push("ready:" + (set === document.fonts) + ":" +
            set.status);
          return document.fonts.load("12px sans-serif");
        }).then(function (faces) {
          out.push("loaded:" + faces.length);
          var face = new FontFace("Y", "url(/y.woff2)");
          document.fonts.add(face);
          out.push("size:" + document.fonts.size + ":" +
            document.fonts.has(face));
          document.fonts.delete(face);
          out.push("after-delete:" + document.fonts.size);
        }).catch(function (e) {
          out.push("reject:" + e.name + ":" + e.message);
        });
        "##,
    ),
    (
        "locks-request",
        r##"
        navigator.locks.request("a", function (lock) {
          out.push("lock:" + lock.name + ":" + lock.mode);
          return navigator.locks.query();
        }).then(function (state) {
          out.push("held:" + state.held.length + ":" +
            state.pending.length);
          return navigator.locks.request("a",
            { ifAvailable: true }, function (lock) {
              out.push("second:" + (lock && lock.name));
            });
        }).catch(function (e) {
          out.push("reject:" + e.name + ":" + e.message);
        });
        "##,
    ),
    (
        "sendbeacon-share",
        r##"
        out.push("beacon:" +
          navigator.sendBeacon("/beacon", "hi"));
        out.push("beacon-number:" +
          navigator.sendBeacon("/beacon", 42));
        out.push("canShare:" + navigator.canShare({}));
        navigator.share({ title: "x" })
          .then(function () { out.push("shared"); },
            function (e) {
              out.push("share:" + e.name + ":" + e.message);
            });
        "##,
    ),
    (
        "message-channel",
        r##"
        var channel = new MessageChannel();
        channel.port1.onmessage = function (e) {
          out.push("port1:" + e.data);
        };
        channel.port2.onmessage = function (e) {
          out.push("port2:" + e.data);
          channel.port2.postMessage("pong");
        };
        channel.port1.postMessage("ping");
        out.push("sent");
        "##,
    ),
    (
        "broadcast-channel",
        r##"
        var a = new BroadcastChannel("room");
        var b = new BroadcastChannel("room");
        a.onmessage = function (e) {
          out.push("a:" + e.data);
        };
        b.onmessage = function (e) {
          out.push("b:" + e.data);
        };
        a.postMessage("hello");
        out.push("sent");
        "##,
    ),
    (
        "permissions-query",
        r##"
        navigator.permissions.query({ name: "geolocation" })
          .then(function (status) {
            out.push("geo:" + status.state + ":" +
              String(status.name));
            return navigator.permissions.query(
              { name: "notifications" });
          })
          .then(function (status) {
            out.push("notifications:" + status.state);
          })
          .catch(function (e) {
            out.push("reject:" + e.name + ":" + e.message);
          });
        "##,
    ),
    (
        "webgl-program",
        r##"
        var cv = document.getElementById("cv");
        var gl = cv.getContext("webgl");
        out.push("named:" + typeof WebGLBuffer);
        if (gl === null) {
          out.push("context:null");
        } else {
        var vs = gl.createShader(gl.VERTEX_SHADER);
        gl.shaderSource(vs,
          "attribute vec2 p; void main() {" +
          " gl_Position = vec4(p, 0.0, 1.0); }");
        gl.compileShader(vs);
        out.push("vs:" +
          gl.getShaderParameter(vs, gl.COMPILE_STATUS));
        var fs = gl.createShader(gl.FRAGMENT_SHADER);
        gl.shaderSource(fs,
          "precision mediump float; void main() {" +
          " gl_FragColor = vec4(0.0, 1.0, 0.0, 1.0); }");
        gl.compileShader(fs);
        out.push("fs:" +
          gl.getShaderParameter(fs, gl.COMPILE_STATUS));
        var program = gl.createProgram();
        gl.attachShader(program, vs);
        gl.attachShader(program, fs);
        gl.linkProgram(program);
        out.push("link:" +
          gl.getProgramParameter(program, gl.LINK_STATUS));
        gl.useProgram(program);
        var buffer = gl.createBuffer();
        gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
        gl.bufferData(gl.ARRAY_BUFFER,
          new Float32Array([-1, -1, 3, -1, -1, 3]),
          gl.STATIC_DRAW);
        var loc = gl.getAttribLocation(program, "p");
        out.push("attrib:" + loc);
        gl.enableVertexAttribArray(loc);
        gl.vertexAttribPointer(loc, 2, gl.FLOAT, false, 0, 0);
        gl.viewport(0, 0, 4, 3);
        gl.clearColor(0, 0, 1, 1);
        gl.clear(gl.COLOR_BUFFER_BIT);
        gl.drawArrays(gl.TRIANGLES, 0, 3);
        var px = new Uint8Array(4);
        gl.readPixels(0, 0, 1, 1, gl.RGBA,
          gl.UNSIGNED_BYTE, px);
        out.push("pixel:" + Array.from(px).join("."));
        out.push("error:" + gl.getError());
        }
        "##,
    ),
    (
        "image-decode-pending",
        r##"
        var im = document.getElementById("im");
        var settled = "pending";
        im.decode().then(function () { settled = "resolved"; },
          function (e) { settled = "rejected:" + e.name; });
        setTimeout(function () {
          out.push("decode:" + settled);
        }, 0);
        "##,
    ),
];

#[test]
fn dom_stage_m_sync_differential() {
    let (_guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, DOM_STAGE_M_SYNC, false);
    assert!(
        mismatches.is_empty(),
        "stage M sync mismatches ({} of {}):\n{}",
        mismatches.len(),
        DOM_STAGE_M_SYNC.len(),
        mismatches
            .iter()
            .map(|(name, quick, tok)| format!("{name}\n  quick: {quick}\n  tok:   {tok}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn dom_stage_m_async_differential() {
    let (_guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, DOM_STAGE_M_ASYNC, true);
    assert!(
        mismatches.is_empty(),
        "stage M async mismatches ({} of {}):\n{}",
        mismatches.len(),
        DOM_STAGE_M_ASYNC.len(),
        mismatches
            .iter()
            .map(|(name, quick, tok)| format!("{name}\n  quick: {quick}\n  tok:   {tok}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// Registered media: the shell calls register_media_elements
/// after parsing; both engines then start resource
/// selection against the same TestHost (request_media is a
/// recorded no-op there, so selection state is what shows).
#[test]
fn dom_stage_m_registered_media() {
    let (_guard, mut realm) = realm();
    let script = r##"
        globalThis.__diffOut = [];
        var out = globalThis.__diffOut;
        var v = document.getElementById("v");
        out.push("currentSrc:" + v.currentSrc);
        out.push("networkState:" + v.networkState);
        out.push("readyState:" + v.readyState);
        out.push("paused:" + v.paused);
        v.volume = 0.5;
        out.push("volume:" + v.volume);
        v.muted = true;
        out.push("muted:" + v.muted);
        v.pause();
        out.push("after-pause:" + v.paused);
        "##;
    let mut tab = TabJs::new(&RealmConfig::default()).expect("quickjs tab");
    tab.set_dom_host(Box::new(diff_host()));
    tab.set_fetch_backend(std::sync::Arc::new(MockFetchBackend::new()));
    tab.register_media_elements();
    let _ = tab.eval_script(script, "diff.js");
    let _ = tab.run_until_idle();
    let quick = tab
        .eval_value("__diffOut.join('|')")
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));

    realm.set_dom_host(Box::new(diff_host()));
    realm.set_fetch_backend(std::sync::Arc::new(MockFetchBackend::new()));
    realm.set_visible(true);
    realm.take_script_errors();
    realm.take_console_lines();
    let _ = realm.eval_expr("__plutoResetStageM()");
    realm.register_media_elements();
    realm.set_virtual_clock(true);
    let _ = realm.eval(EvalKind::Classic, script, "diff.js");
    let _ = realm.script_task_checkpoint();
    let _ = realm.run_until_idle();
    let tok = realm
        .eval_expr("__diffOut.join('|')")
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    realm.set_virtual_clock(false);
    realm.reset_timers();
    let _ = realm.eval_expr("__plutoResetStageM()");
    realm.clear_fetch_backend();
    realm.clear_dom_host();
    assert_eq!(format!("{quick:?}"), format!("{tok:?}"));
}

/// Tok-only pins: surface the tok realm carries beyond (or
/// honestly short of) QuickJS, asserted directly so a
/// regression names itself instead of hiding in a
/// differential exclusion.
#[test]
fn dom_stage_m_tok_only() {
    let (_guard, mut realm) = realm();
    realm.set_dom_host(Box::new(diff_host()));
    realm.set_fetch_backend(std::sync::Arc::new(MockFetchBackend::new()));
    realm.set_sw_bypass_backend(std::sync::Arc::new(MockFetchBackend::new()));
    realm.set_idb_backend(fresh_idb());
    realm.set_service_worker_manager(fresh_sw());
    realm.set_sw_client(1);
    realm.set_visible(true);
    realm.take_script_errors();
    realm.take_console_lines();
    let _ = realm.eval_expr("__plutoResetStageM()");
    realm.set_virtual_clock(true);
    let script = r##"
        globalThis.__diffOut = [];
        var out = globalThis.__diffOut;
        // Worker closure deopt still honours name/location
        // and structured-clone shapes.
        var url = URL.createObjectURL(new Blob([
          "postMessage([name, location.href, typeof self," +
          " typeof importScripts]);"]));
        var w = new Worker(url, { name: "named" });
        w.onmessage = function (e) {
          out.push("worker:" + e.data.join(":"));
          w.terminate();
        };
        var req = indexedDB.open("dbg", 1);
        req.onupgradeneeded = function () {
          out.push("idbpin-upgrade");
          req.result.createObjectStore("s", { keyPath: "id" });
        };
        req.onsuccess = function () {
          out.push("idbpin-success");
          var db = req.result;
          try {
            var tx = db.transaction("s", "readwrite");
            out.push("idbpin-tx");
            var put = tx.objectStore("s").put({ id: 1 });
            put.onsuccess = function () {
              out.push("idbpin-put:" + put.result);
            };
            put.onerror = function () {
              out.push("idbpin-put-err:" + put.error.name);
            };
            tx.oncomplete = function () {
              out.push("idbpin-complete");
            };
            tx.onerror = function () {
              out.push("idbpin-tx-err:" +
                (tx.error && tx.error.name));
            };
            tx.onabort = function () {
              out.push("idbpin-abort:" +
                (tx.error && tx.error.name));
            };
          } catch (e) {
            out.push("idbpin-throw:" + e.name + ":" + e.message);
          }
        };
        req.onerror = function () {
          out.push("idbpin-req-err:" + req.error.name);
        };
        // Subtle deriveKey + AES-CTR honesty (QuickJS has no
        // CTR either; pinned here so the gap is explicit).
        crypto.subtle.importKey("raw", new Uint8Array(16),
          "AES-CTR", true, ["encrypt"])
          .then(function () { out.push("ctr:ok"); },
            function (e) {
              out.push("ctr:" + e.name + ":" + e.message);
            });
        "##;
    let _ = realm.eval(EvalKind::Classic, script, "diff.js");
    let _ = realm.script_task_checkpoint();
    let _ = realm.run_until_idle();
    let value = realm
        .eval_expr("__diffOut.join('|')")
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    realm.set_virtual_clock(false);
    realm.reset_timers();
    let _ = realm.eval_expr("__plutoResetStageM()");
    realm.clear_fetch_backend();
    realm.clear_idb_backend();
    realm.clear_dom_host();
    let text = format!("{value:?}");
    assert!(text.contains("idbpin-complete"), "{text}");
    assert!(text.contains("worker:named:"), "{text}");
    assert!(text.contains("ctr:"), "{text}");
}

/// MSE differential (MSE record): the same MediaSource
/// script — real fragmented MP4 fixture fetched from the
/// mock backend, sourceopen, addSourceBuffer, appendBuffer
/// event order, buffered, endOfStream — must produce the
/// identical log on QuickJS (bindings/mse.rs + mse.js) and
/// tok-js (prelude shim over op 1099).
#[test]
fn dom_stage_m_mediasource_differential() {
    let (_guard, mut realm) = realm();
    let script = r##"
        globalThis.__diffOut = [];
        var out = globalThis.__diffOut;
        function log(s) { out.push(s); }
        log("supported-avc:" + MediaSource.isTypeSupported(
          'video/mp4; codecs="avc1.640028, mp4a.40.2"'));
        log("supported-vp9:" + MediaSource.isTypeSupported(
          'video/webm; codecs="vp9"'));
        log("supported-opus:" + MediaSource.isTypeSupported(
          'audio/webm; codecs="opus"'));
        fetch("/fmp4-av.mp4").then(function (r) {
          return r.arrayBuffer();
        }).then(function (buf) {
          var bytes = new Uint8Array(buf);
          log("decoded:" + bytes.length);
          var split = 0;
          for (var at = 0; at + 8 <= bytes.length;) {
            var size = (bytes[at] << 24) | (bytes[at+1] << 16) |
              (bytes[at+2] << 8) | bytes[at+3];
            if (String.fromCharCode(bytes[at+4], bytes[at+5],
                bytes[at+6], bytes[at+7]) === "moof") {
              split = at; break;
            }
            at += size;
          }
          var init = bytes.slice(0, split);
          var media = bytes.slice(split);
          var v = document.createElement("video");
          document.body.appendChild(v);
          var ms = new MediaSource();
          log("ready:" + ms.readyState);
          try { ms.addSourceBuffer("video/mp4");
            log("add-closed:no-throw"); }
          catch (e) { log("add-closed:" + e.name); }
          ["loadedmetadata", "canplay"].forEach(function (name) {
            v.addEventListener(name, function () {
              log("video:" + name);
            });
          });
          var opened = false;
          ms.addEventListener("sourceopen", function () {
            log("sourceopen:" + ms.readyState);
            if (opened) return;
            opened = true;
            try { ms.addSourceBuffer(
                'video/webm; codecs="vp9"');
              log("add-vp9:no-throw"); }
            catch (e) { log("add-vp9:" + e.name); }
            var sb = ms.addSourceBuffer(
              'video/mp4; codecs="avc1.640028, mp4a.40.2"');
            log("buffers:" + ms.sourceBuffers.length + "/" +
              ms.activeSourceBuffers.length);
            ["updatestart", "update", "updateend", "error"]
              .forEach(function (name) {
                sb.addEventListener(name, function () {
                  log("sb:" + name);
                });
              });
            sb.appendBuffer(init);
            log("updating:" + sb.updating);
            try { sb.appendBuffer(media);
              log("append-updating:no-throw"); }
            catch (e) { log("append-updating:" + e.name); }
            sb.addEventListener("updateend", function once() {
              sb.removeEventListener("updateend", once);
              log("tracks:" + sb.videoTracks.length + "/" +
                sb.audioTracks.length);
              log("video-size:" + v.videoWidth + "x" +
                v.videoHeight);
              sb.appendBuffer(media);
              sb.addEventListener("updateend", function done() {
                sb.removeEventListener("updateend", done);
                try {
                log("buffered:" + sb.buffered.length + ":" +
                  (Math.round(sb.buffered.start(0)*100)/100) + "-" +
                  (Math.round(sb.buffered.end(0)*100)/100));
                log("video-buffered:" + v.buffered.length);
                log("duration:" + ms.duration);
                log("video-duration:" + v.duration);
                ms.endOfStream();
                log("ended:" + ms.readyState + ":" +
                  (Math.round(ms.duration*100)/100));
                sb.remove(0, 1);
                sb.addEventListener("updateend",
                  function removed() {
                    sb.removeEventListener("updateend", removed);
                    log("after-remove:" + sb.buffered.length +
                      ":" + (Math.round(sb.buffered.start(0)*100)/100));
                    log("reopened:" + ms.readyState);
                  });
                } catch (e) {
                  log("done-error:" + e.name + ":" + e.message);
                }
              });
            });
          });
          ms.addEventListener("sourceended", function () {
            log("sourceended");
          });
          v.src = URL.createObjectURL(ms);
          log("src:" + (v.src.indexOf("blob:") === 0));
        }).catch(function (e) {
          log("fetch-error:" + e.name + ":" + e.message);
        });
        "##;
    let mut tab = TabJs::new(&RealmConfig::default()).expect("quickjs tab");
    tab.set_dom_host(Box::new(diff_host()));
    tab.set_fetch_backend(std::sync::Arc::new(MockFetchBackend::new()));
    tab.register_media_elements();
    let _ = tab.eval_script(script, "diff.js");
    let _ = tab.run_until_idle();
    let quick = tab
        .eval_value("__diffOut.join('|')")
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));

    realm.set_dom_host(Box::new(diff_host()));
    realm.set_fetch_backend(std::sync::Arc::new(MockFetchBackend::new()));
    realm.set_sw_bypass_backend(std::sync::Arc::new(MockFetchBackend::new()));
    realm.set_idb_backend(fresh_idb());
    realm.set_service_worker_manager(fresh_sw());
    realm.set_sw_client(1);
    realm.set_visible(true);
    realm.take_script_errors();
    realm.take_console_lines();
    let _ = realm.eval_expr("__plutoResetStageL()");
    let _ = realm.eval_expr("__plutoResetStageM()");
    realm.register_media_elements();
    realm.set_virtual_clock(true);
    let _ = realm.eval(EvalKind::Classic, script, "diff.js");
    let _ = realm.script_task_checkpoint();
    let _ = realm.run_until_idle();
    let tok = realm
        .eval_expr("__diffOut.join('|')")
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    realm.set_virtual_clock(false);
    realm.reset_timers();
    let _ = realm.eval_expr("__plutoResetStageM()");
    realm.clear_fetch_backend();
    realm.clear_dom_host();
    let quick_text = format!("{quick:?}");
    assert!(
        quick_text.contains("sourceopen:open"),
        "quick log: {quick_text}"
    );
    let errors = realm.take_script_errors();
    assert_eq!(quick_text, format!("{tok:?}"), "tok errors: {errors:?}");
}
