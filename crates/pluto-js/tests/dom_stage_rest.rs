//! REST family round 1 differential tests (Erin 2026-12-18:
//! whole REST API family, interfaces included). fetch /
//! Headers / Request / Response / URL / URLSearchParams /
//! FormData / Blob / File / FileReader / AbortController /
//! AbortSignal / XMLHttpRequest / WebSocket / EventSource /
//! streams / TextEncoder / TextDecoder / atob / btoa /
//! crypto. One deterministic mock FetchBackend + mock
//! WebSocketBackend serve BOTH engines through the same
//! seams; CSP/CORS stay authoritative in the Rust backend.
//! See tok-js docs/WEB-API-TOP50.md round R1.

use std::sync::Mutex;

use pluto_js::{EvalKind, JsEngine, JsValue, RealmConfig, TabJs, TokJsRealm};

static LOCK: Mutex<()> = Mutex::new(());

fn realm() -> (std::sync::MutexGuard<'static, ()>, TokJsRealm) {
    let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    (guard, TokJsRealm::new().expect("claim tok-js realm"))
}

const DIFF_DOC: &str = "<!doctype html><html><head><title>Test Page</title></head><body><form id=\"f\"><input name=\"a\" value=\"1\"><input name=\"b\" value=\"two\"></form></body></html>";
const DIFF_ORIGIN: &str = "https://example.com/";

fn diff_host() -> pluto_js::bindings::test_host::TestHost {
    pluto_js::bindings::test_host::TestHost::from_html(DIFF_DOC)
}

/// Deterministic fetch mock. /text, /json, /echo (method |
/// sorted interesting headers | body), /events-utf8 (SSE
/// split mid-codepoint across chunks), /hang (never answers;
/// sender kept alive so abort is the only way out).
struct MockFetchBackend {
    origin: Option<pluto_ipc::Origin>,
    hang: Mutex<Vec<std::sync::mpsc::Sender<pluto_js::bindings::fetch::FetchStreamEvent>>>,
}

impl MockFetchBackend {
    fn new() -> Self {
        Self {
            origin: Some(pluto_ipc::Origin::from_url(DIFF_ORIGIN)),
            hang: Mutex::new(Vec::new()),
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
        let headers = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(n, v)| (n.to_string(), v.to_string()))
                .collect::<Vec<_>>()
        };
        let send = |event: FetchStreamEvent| {
            let _ = stream_tx.send(event);
        };
        match path.as_str() {
            "/hang" => {
                self.hang.lock().unwrap().push(stream_tx);
            }
            "/text" => {
                send(FetchStreamEvent::Headers {
                    id,
                    status: 200,
                    status_text: "OK".into(),
                    headers: headers(&[
                        ("Content-Type", "text/plain"),
                        ("X-One", "1"),
                        ("Set-Cookie", "a=1"),
                        ("Set-Cookie", "b=2"),
                    ]),
                    response_type: ResponseType::Basic,
                });
                send(FetchStreamEvent::Chunk {
                    id,
                    bytes: b"hello ".to_vec(),
                });
                send(FetchStreamEvent::Chunk {
                    id,
                    bytes: b"world".to_vec(),
                });
                send(FetchStreamEvent::Done { id });
            }
            "/json" => {
                send(FetchStreamEvent::Headers {
                    id,
                    status: 201,
                    status_text: "Created".into(),
                    headers: headers(&[("Content-Type", "application/json")]),
                    response_type: ResponseType::Basic,
                });
                send(FetchStreamEvent::Chunk {
                    id,
                    bytes: b"{\"a\":1,\"b\":[true,null]}".to_vec(),
                });
                send(FetchStreamEvent::Done { id });
            }
            "/echo" => {
                let mut interesting: Vec<String> = request
                    .headers
                    .iter()
                    .filter(|(n, _)| {
                        matches!(
                            n.to_ascii_lowercase().as_str(),
                            "content-type" | "x-custom" | "accept"
                        )
                    })
                    .map(|(n, v)| format!("{}={}", n.to_ascii_lowercase(), v))
                    .collect();
                interesting.sort();
                let body = request
                    .body
                    .as_deref()
                    .map(|b| String::from_utf8_lossy(b).into_owned())
                    .unwrap_or_else(|| "-".to_string());
                let text = format!("{}|{}|{}", request.method, interesting.join(","), body);
                send(FetchStreamEvent::Headers {
                    id,
                    status: 200,
                    status_text: "OK".into(),
                    headers: headers(&[("Content-Type", "text/plain")]),
                    response_type: ResponseType::Basic,
                });
                send(FetchStreamEvent::Chunk {
                    id,
                    bytes: text.into_bytes(),
                });
                send(FetchStreamEvent::Done { id });
            }
            "/events-utf8" => {
                send(FetchStreamEvent::Headers {
                    id,
                    status: 200,
                    status_text: "OK".into(),
                    headers: headers(&[("Content-Type", "text/event-stream")]),
                    response_type: ResponseType::Basic,
                });
                // "data: caf\u{e9}\r\nid: 9\r\n\r\n" split inside
                // the two-byte UTF-8 for e-acute, then a named
                // multi-line event; stay open until close().
                let full = "data: caf\u{e9}\r\nid: 9\r\n\r\nevent: ping\ndata: one\ndata: two\n\n"
                    .as_bytes()
                    .to_vec();
                let split = full.iter().position(|b| *b == 0xc3).unwrap() + 1;
                send(FetchStreamEvent::Chunk {
                    id,
                    bytes: full[..split].to_vec(),
                });
                send(FetchStreamEvent::Chunk {
                    id,
                    bytes: full[split..].to_vec(),
                });
                self.hang.lock().unwrap().push(stream_tx);
            }
            _ => {
                send(FetchStreamEvent::Headers {
                    id,
                    status: 404,
                    status_text: "Not Found".into(),
                    headers: Vec::new(),
                    response_type: ResponseType::Basic,
                });
                send(FetchStreamEvent::Chunk {
                    id,
                    bytes: b"nope".to_vec(),
                });
                send(FetchStreamEvent::Done { id });
            }
        }
    }
}

/// Deterministic WebSocket mock (stage L shape): /echo opens
/// selecting the first subprotocol, greets, echoes sends.
struct MockWsBackend {
    senders: Mutex<
        std::collections::HashMap<
            u64,
            std::sync::mpsc::Sender<pluto_js::bindings::websocket::WsEvent>,
        >,
    >,
}

impl MockWsBackend {
    fn new() -> Self {
        Self {
            senders: Mutex::new(std::collections::HashMap::new()),
        }
    }
}

impl pluto_js::bindings::websocket::WebSocketBackend for MockWsBackend {
    fn connect(
        &self,
        request: pluto_js::bindings::websocket::WsConnectRequest,
        events: std::sync::mpsc::Sender<pluto_js::bindings::websocket::WsEvent>,
    ) {
        use pluto_js::bindings::websocket::WsEvent;
        let id = request.id;
        self.senders.lock().unwrap().insert(id, events.clone());
        let _ = events.send(WsEvent::Opened {
            id,
            protocol: request.protocols.first().cloned().unwrap_or_default(),
        });
        let _ = events.send(WsEvent::Message {
            id,
            data: b"welcome".to_vec(),
            is_binary: false,
        });
    }

    fn send(&self, id: u64, data: Vec<u8>, is_binary: bool) {
        use pluto_js::bindings::websocket::WsEvent;
        if let Some(tx) = self.senders.lock().unwrap().get(&id) {
            let _ = tx.send(WsEvent::Message {
                id,
                data,
                is_binary,
            });
        }
    }

    fn close(&self, id: u64, code: Option<u16>, reason: String) {
        use pluto_js::bindings::websocket::WsEvent;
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
    tab.set_websocket_backend(std::sync::Arc::new(MockWsBackend::new()));
    let value = tab
        .eval_value(&diff_wrap(script))
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    let console = tab.take_console_lines();
    format!("{value:?}|{console:?}")
}

fn diff_tok(realm: &mut TokJsRealm, script: &str) -> String {
    realm.set_dom_host(Box::new(diff_host()));
    realm.set_fetch_backend(std::sync::Arc::new(MockFetchBackend::new()));
    realm.set_websocket_backend(std::sync::Arc::new(MockWsBackend::new()));
    realm.set_virtual_clock(false);
    realm.set_visible(true);
    realm.take_script_errors();
    realm.take_console_lines();
    realm.reset_observers_custom_elements_selection();
    let _ = realm.eval_expr("__plutoResetStageL()");
    let value = realm
        .eval_expr(&diff_wrap(script))
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    let console = realm.take_console_lines();
    realm.reset_observers_custom_elements_selection();
    let _ = realm.eval_expr("__plutoResetStageL()");
    realm.clear_fetch_backend();
    realm.clear_websocket_backend();
    realm.clear_dom_host();
    format!("{value:?}|{console:?}")
}

fn diff_async_wrap(script: &str) -> String {
    format!(
        "globalThis.__diffOut = []; \
         (function () {{ var out = globalThis.__diffOut; \
         function T(label, fn) {{ try {{ out.push(label + ':' + fn()); }} \
         catch (e) {{ out.push(label + ':throw:' + e.name + ':' + e.message); }} }} \
         globalThis.__T = T; \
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
    tab.set_websocket_backend(std::sync::Arc::new(MockWsBackend::new()));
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
    realm.set_websocket_backend(std::sync::Arc::new(MockWsBackend::new()));
    realm.set_visible(true);
    realm.take_script_errors();
    realm.take_console_lines();
    realm.reset_observers_custom_elements_selection();
    let _ = realm.eval_expr("__plutoResetStageL()");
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
    realm.clear_fetch_backend();
    realm.clear_websocket_backend();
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
            let q = diff_async_quick(script);
            let t = diff_async_tok(realm, script);
            (q, t)
        } else {
            let q = diff_quick(script);
            let t = diff_tok(realm, script);
            (q, t)
        };
        if quick != tok {
            mismatches.push((name.to_string(), quick, tok));
        }
    }
    mismatches
}

const REST_SYNC: &[(&str, &str)] = &[
    (
        "ctor-shape-all",
        concat!(
            r##"
        var out = [];
        var names = ["Headers","Request","Response","URL",
          "URLSearchParams","FormData","Blob","File","FileReader",
          "AbortController","AbortSignal","XMLHttpRequest",
          "WebSocket","EventSource","ReadableStream",
          "WritableStream","TransformStream","TextEncoder",
          "TextDecoder","Crypto","SubtleCrypto","CryptoKey",
          "ReadableStreamDefaultReader",
          "WritableStreamDefaultWriter","CountQueuingStrategy",
          "ByteLengthQueuingStrategy","TextEncoderStream",
          "TextDecoderStream"];
        names.forEach(function (n) {
          var C = globalThis[n];
          var d = Object.getOwnPropertyDescriptor(globalThis, n);
          var pd = C && Object.getOwnPropertyDescriptor(C, "prototype");
          out.push(n + "=" + typeof C + "/" + (C && C.name) + "/" +
            (C && C.length) + "/tag=" +
            (C && C.prototype && C.prototype[Symbol.toStringTag]) +
            "/ctor=" + (C && C.prototype && C.prototype.constructor === C) +
            "/g=" + (d && [d.writable, d.enumerable, d.configurable].join("")) +
            "/p=" + (pd && [pd.writable, pd.enumerable, pd.configurable].join("")));
        });
        out.push("fetch=" + typeof fetch + "/" + fetch.name + "/" + fetch.length);
        out.push("atob=" + typeof atob + "/" + atob.length +
          ",btoa=" + typeof btoa + "/" + btoa.length);
        out.push("crypto=" + typeof crypto + "/" +
          Object.prototype.toString.call(crypto) + "/" +
          (crypto instanceof Crypto));
        out.push("subtle=" + typeof crypto.subtle + "/" +
          Object.prototype.toString.call(crypto.subtle));
        return out.join(",");
        "##
        ),
    ),
    (
        "illegal-and-no-new",
        concat!(
            r##"
        var out = [];
        function T(label, fn) { try { out.push(label + ":" + fn()); }
          catch (e) { out.push(label + ":throw:" + e.name); } }
        ["Headers","Request","Response","URL","URLSearchParams",
         "FormData","Blob","File","FileReader","AbortController",
         "AbortSignal","XMLHttpRequest","WebSocket","EventSource",
         "ReadableStream","WritableStream","TransformStream",
         "TextEncoder","TextDecoder","Crypto","SubtleCrypto",
         "CryptoKey"].forEach(function (n) {
          T(n + "()", function () { return typeof globalThis[n](); });
          T("new " + n + "()", function () {
            var v = new globalThis[n]();
            return Object.prototype.toString.call(v);
          });
        });
        return out.join(",");
        "##
        ),
    ),
    (
        "instanceof-tags",
        concat!(
            r##"
        var out = [];
        function tag(v) { return Object.prototype.toString.call(v); }
        var f = new File(["x"], "a.txt", { type: "text/plain" });
        var ac = new AbortController();
        var xhr = new XMLHttpRequest();
        var ws = new WebSocket("wss://example.com/echo");
        var es = new EventSource("/text");
        var rs = new ReadableStream(), wsx = new WritableStream();
        var ts = new TransformStream();
        var pairs = [
          ["file", f, [File, Blob, Object]],
          ["blob", new Blob([]), [Blob, File]],
          ["fr", new FileReader(), [FileReader, EventTarget]],
          ["ac", ac, [AbortController, EventTarget]],
          ["signal", ac.signal, [AbortSignal, EventTarget]],
          ["xhr", xhr, [XMLHttpRequest, EventTarget]],
          ["ws", ws, [WebSocket, EventTarget]],
          ["es", es, [EventSource, EventTarget]],
          ["rs", rs, [ReadableStream]],
          ["wrs", wsx, [WritableStream]],
          ["ts", ts, [TransformStream]],
          ["headers", new Headers(), [Headers]],
          ["req", new Request("https://example.com/"), [Request]],
          ["resp", new Response(), [Response]],
          ["url", new URL("https://example.com/"), [URL]],
          ["usp", new URLSearchParams(), [URLSearchParams]],
          ["fd", new FormData(), [FormData]],
          ["te", new TextEncoder(), [TextEncoder]],
          ["td", new TextDecoder(), [TextDecoder]]
        ];
        pairs.forEach(function (p) {
          out.push(p[0] + "=" + tag(p[1]) + "/" +
            p[2].map(function (C) { return p[1] instanceof C; }).join(""));
        });
        out.push("fileProtoChain=" +
          (Object.getPrototypeOf(File.prototype) === Blob.prototype));
        out.push("frProtoChain=" +
          (Object.getPrototypeOf(FileReader.prototype) === EventTarget.prototype));
        out.push("signalProtoChain=" +
          (Object.getPrototypeOf(AbortSignal.prototype) === EventTarget.prototype));
        out.push("xhrProtoChain=" +
          (Object.getPrototypeOf(XMLHttpRequest.prototype) === EventTarget.prototype));
        ws.close(); es.close();
        return out.join(",");
        "##
        ),
    ),
    (
        "proto-vs-instance-descriptors",
        concat!(
            r##"
        var out = [];
        function probe(label, inst, C, members) {
          members.forEach(function (m) {
            var onProto = Object.prototype.hasOwnProperty.call(C.prototype, m);
            var onInst = Object.prototype.hasOwnProperty.call(inst, m);
            var d = Object.getOwnPropertyDescriptor(C.prototype, m);
            var kind = !d ? "-" : (d.get || d.set)
              ? "acc" + (d.get ? "g" : "") + (d.set ? "s" : "")
              : "data";
            out.push(label + "." + m + "=" + typeof inst[m] + "/" +
              (onProto ? "P" : "") + (onInst ? "I" : "") + "/" + kind +
              "/" + (d ? [d.writable, d.enumerable, d.configurable]
                .map(function (b) { return b === undefined ? "-" : b ? "1" : "0"; })
                .join("") : "-"));
          });
        }
        probe("h", new Headers(), Headers,
          ["get","set","append","delete","has","entries","keys",
           "values","forEach","getSetCookie"]);
        probe("req", new Request("https://example.com/"), Request,
          ["url","method","headers","signal","clone","text","json",
           "blob","arrayBuffer","formData","body","bodyUsed",
           "mode","credentials","cache","redirect","referrer",
           "integrity","keepalive","destination"]);
        probe("resp", new Response("x"), Response,
          ["status","statusText","ok","headers","url","type",
           "redirected","clone","text","json","blob","arrayBuffer",
           "formData","body","bodyUsed"]);
        probe("url", new URL("https://example.com/"), URL,
          ["href","origin","protocol","host","hostname","port",
           "pathname","search","hash","username","password",
           "searchParams","toString","toJSON"]);
        probe("usp", new URLSearchParams(), URLSearchParams,
          ["append","delete","get","getAll","has","set","sort",
           "size","entries","keys","values","forEach","toString"]);
        probe("fd", new FormData(), FormData,
          ["append","delete","get","getAll","has","set","entries",
           "keys","values","forEach"]);
        probe("blob", new Blob([]), Blob,
          ["size","type","slice","text","arrayBuffer","stream","bytes"]);
        probe("file", new File([], "a"), File,
          ["name","lastModified","webkitRelativePath","size","type"]);
        probe("ac", new AbortController(), AbortController,
          ["signal","abort"]);
        probe("sig", new AbortController().signal, AbortSignal,
          ["aborted","reason","throwIfAborted","onabort"]);
        probe("xhr", new XMLHttpRequest(), XMLHttpRequest,
          ["readyState","status","statusText","responseText",
           "response","responseType","responseURL","responseXML",
           "timeout","withCredentials","upload","open","send",
           "abort","setRequestHeader","getResponseHeader",
           "getAllResponseHeaders","overrideMimeType",
           "onreadystatechange","onload","onerror"]);
        probe("te", new TextEncoder(), TextEncoder,
          ["encoding","encode","encodeInto"]);
        probe("td", new TextDecoder(), TextDecoder,
          ["encoding","fatal","ignoreBOM","decode"]);
        probe("rs", new ReadableStream(), ReadableStream,
          ["locked","getReader","cancel","tee","pipeTo","pipeThrough"]);
        probe("wsx", new WritableStream(), WritableStream,
          ["locked","getWriter","close","abort"]);
        probe("ts", new TransformStream(), TransformStream,
          ["readable","writable"]);
        out.push("statics=" + ["json","redirect","error"].map(function (m) {
          return m + ":" + typeof Response[m] + "/" +
            (Response[m] && Response[m].length);
        }).join(","));
        out.push("signalStatics=" + ["abort","timeout","any"].map(function (m) {
          return m + ":" + typeof AbortSignal[m];
        }).join(","));
        out.push("urlStatics=" + ["canParse","parse","createObjectURL",
          "revokeObjectURL"].map(function (m) {
          return m + ":" + typeof URL[m];
        }).join(","));
        out.push("cryptoMembers=" + ["getRandomValues","randomUUID",
          "subtle"].map(function (m) {
          return m + ":" + typeof crypto[m] + "/" +
            Object.prototype.hasOwnProperty.call(crypto, m) + "/" +
            Object.prototype.hasOwnProperty.call(Crypto.prototype, m);
        }).join(","));
        out.push("subtleMembers=" + ["digest","sign","verify",
          "encrypt","decrypt","generateKey","importKey","exportKey",
          "deriveKey","deriveBits","wrapKey","unwrapKey"].map(function (m) {
          return m + ":" + typeof crypto.subtle[m];
        }).join(","));
        return out.join(",");
        "##
        ),
    ),
    (
        "subclassing",
        concat!(
            r##"
        var out = [];
        function T(label, fn) { try { out.push(label + ":" + fn()); }
          catch (e) { out.push(label + ":throw:" + e.name + ":" + e.message); } }
        T("Headers", function () {
          class H extends Headers {}
          var h = new H([["x-a", "1"]]);
          return (h instanceof H) + "/" + (h instanceof Headers) +
            "/" + h.get("x-a") + "/" + Object.prototype.toString.call(h);
        });
        T("URL", function () {
          class U extends URL {}
          var u = new U("https://example.com/p");
          return (u instanceof U) + "/" + (u instanceof URL) + "/" + u.pathname;
        });
        T("Blob", function () {
          class B extends Blob {}
          var b = new B(["hi"]);
          return (b instanceof B) + "/" + (b instanceof Blob) + "/" + b.size;
        });
        T("File", function () {
          class F extends File {}
          var f = new F(["hi"], "a.txt");
          return (f instanceof F) + "/" + (f instanceof File) + "/" + f.name;
        });
        T("FormData", function () {
          class F extends FormData {}
          var f = new F(); f.append("a", "1");
          return (f instanceof F) + "/" + f.get("a");
        });
        T("USP", function () {
          class U extends URLSearchParams {}
          var u = new U("a=1");
          return (u instanceof U) + "/" + u.get("a");
        });
        T("Response", function () {
          class R extends Response {}
          var r = new R("hi", { status: 201 });
          return (r instanceof R) + "/" + (r instanceof Response) + "/" + r.status;
        });
        T("Request", function () {
          class R extends Request {}
          var r = new R("https://example.com/");
          return (r instanceof R) + "/" + (r instanceof Request) + "/" + r.method;
        });
        T("AbortController", function () {
          class A extends AbortController {}
          var a = new A();
          return (a instanceof A) + "/" + a.signal.aborted;
        });
        T("TextEncoder", function () {
          class E extends TextEncoder {}
          var e = new E();
          return (e instanceof E) + "/" + e.encode("a").length;
        });
        T("ReadableStream", function () {
          class R extends ReadableStream {}
          var r = new R();
          return (r instanceof R) + "/" + r.locked;
        });
        T("XMLHttpRequest", function () {
          class X extends XMLHttpRequest {}
          var x = new X();
          return (x instanceof X) + "/" + x.readyState;
        });
        T("FileReader", function () {
          class F extends FileReader {}
          var f = new F();
          return (f instanceof F) + "/" + f.readyState;
        });
        return out.join(",");
        "##
        ),
    ),
    (
        "headers-behaviour",
        concat!(
            r##"
        var out = [];
        function T(label, fn) { try { out.push(label + ":" + fn()); }
          catch (e) { out.push(label + ":throw:" + e.name + ":" + e.message); } }
        var h = new Headers();
        h.append("X-One", "a"); h.append("x-one", "b");
        h.append("Accept", "text/html");
        h.set("X-Two", "  spaced  ");
        T("get", function () { return h.get("X-ONE"); });
        T("has", function () { return h.has("accept") + "/" + h.has("nope"); });
        T("entries", function () {
          return Array.from(h.entries()).map(function (p) {
            return p.join("=");
          }).join(";");
        });
        T("keys-values", function () {
          return Array.from(h.keys()).join(".") + "/" +
            Array.from(h.values()).join(".");
        });
        T("forEach", function () {
          var seen = [], self = { tag: "self" };
          h.forEach(function (v, k, parent) {
            seen.push(k + "=" + v + "/" + (this === self) + "/" +
              (parent === h));
          }, self);
          return seen.join(";");
        });
        T("iter-eq", function () {
          return (h[Symbol.iterator] === h.entries) + "/" +
            Array.from(h).length;
        });
        h.set("x-one", "only");
        T("after-set", function () { return h.get("x-one"); });
        h.delete("X-TWO");
        T("after-delete", function () {
          return h.has("x-two") + "/" + h.get("x-two");
        });
        T("init-object", function () {
          var x = new Headers({ "B-2": "2", "a-1": "1" });
          return Array.from(x.entries()).map(function (p) {
            return p.join("=");
          }).join(";");
        });
        T("init-pairs", function () {
          var x = new Headers([["X-A", "1"], ["x-a", "2"]]);
          return x.get("x-a");
        });
        T("init-copy", function () {
          var x = new Headers(h); x.set("x-one", "changed");
          return h.get("x-one") + "/" + x.get("x-one");
        });
        T("init-bad-pair", function () {
          return new Headers([["only-one"]]).get("only-one");
        });
        T("init-number", function () { return typeof new Headers(42); });
        T("bad-name", function () { h.append("bad name", "v"); return "ok"; });
        T("empty-name", function () { h.append("", "v"); return "ok"; });
        T("bad-value", function () { h.append("x-a", "a\nb"); return "ok"; });
        T("get-bad-name", function () { return h.get("bad name"); });
        T("cookie", function () {
          var x = new Headers();
          x.append("Set-Cookie", "a=1"); x.append("set-cookie", "b=2");
          return x.get("set-cookie") + " // " +
            JSON.stringify(x.getSetCookie());
        });
        T("brand", function () {
          return Headers.prototype.get.call({}, "x-a");
        });
        T("value-coerce", function () {
          var x = new Headers(); x.append("x-n", 42);
          x.append(123, "v");
          return x.get("x-n") + "/" + x.get("123");
        });
        return out.join(",");
        "##
        ),
    ),
    (
        "request-behaviour",
        concat!(
            r##"
        var out = [];
        function T(label, fn) { try { out.push(label + ":" + fn()); }
          catch (e) { out.push(label + ":throw:" + e.name + ":" + e.message); } }
        T("defaults", function () {
          var r = new Request("https://example.com/p?q=1");
          return [r.url, r.method, r.mode, r.credentials, r.cache,
            r.redirect, JSON.stringify(r.referrer), r.integrity,
            r.keepalive, r.destination, r.bodyUsed,
            typeof r.body, typeof r.signal,
            r.headers instanceof Headers].join("/");
        });
        T("relative", function () {
          return new Request("/rel").url;
        });
        T("method-normalize", function () {
          return ["get","post","put","delete","head","options","patch"]
            .map(function (m) {
              return new Request("https://example.com/",
                { method: m }).method;
            }).join(".");
        });
        T("custom-method", function () {
          return new Request("https://example.com/",
            { method: "purge" }).method;
        });
        T("forbidden-method", function () {
          return new Request("https://example.com/",
            { method: "CONNECT" }).method;
        });
        T("bad-method", function () {
          return new Request("https://example.com/",
            { method: "GE T" }).method;
        });
        T("get-body", function () {
          return new Request("https://example.com/",
            { method: "GET", body: "x" }).method;
        });
        T("head-body", function () {
          return new Request("https://example.com/",
            { method: "HEAD", body: "x" }).method;
        });
        T("bad-url", function () { return new Request("http://[invalid").url; });
        T("relative-url", function () { return new Request("::bad").url; });
        T("no-arg", function () { return new Request().url; });
        T("from-request", function () {
          var a = new Request("https://example.com/a",
            { method: "POST", body: "hi",
              headers: { "x-a": "1" } });
          var b = new Request(a, { headers: { "x-b": "2" } });
          return [b.url, b.method, b.headers.get("x-a"),
            b.headers.get("x-b")].join("/");
        });
        T("clone", function () {
          var a = new Request("https://example.com/a",
            { method: "POST", body: "hi" });
          var c = a.clone();
          return (c instanceof Request) + "/" + c.url + "/" + c.method;
        });
        T("init-fields", function () {
          var r = new Request("https://example.com/", {
            mode: "no-cors", credentials: "include",
            cache: "no-store", redirect: "manual",
            referrer: "https://example.com/from",
            integrity: "sha256-x", keepalive: true });
          return [r.mode, r.credentials, r.cache, r.redirect,
            r.referrer, r.integrity, r.keepalive].join("/");
        });
        T("bad-mode", function () {
          return new Request("https://example.com/",
            { mode: "bogus" }).mode;
        });
        T("signal", function () {
          var ac = new AbortController();
          var r = new Request("https://example.com/",
            { signal: ac.signal });
          return (r.signal === ac.signal) + "/" + r.signal.aborted;
        });
        T("bad-signal", function () {
          return typeof new Request("https://example.com/",
            { signal: {} }).signal;
        });
        T("body-types", function () {
          var fd = new FormData(); fd.append("a", "1");
          var kinds = ["str", new URLSearchParams("a=1"), fd,
            new Blob(["x"], { type: "text/plain" }),
            new Uint8Array([65]), new ArrayBuffer(2)];
          return kinds.map(function (b) {
            var r = new Request("https://example.com/echo",
              { method: "POST", body: b });
            return r.headers.get("content-type");
          }).join(";");
        });
        return out.join(",");
        "##
        ),
    ),
    (
        "response-behaviour",
        concat!(
            r##"
        var out = [];
        function T(label, fn) { try { out.push(label + ":" + fn()); }
          catch (e) { out.push(label + ":throw:" + e.name + ":" + e.message); } }
        T("defaults", function () {
          var r = new Response();
          return [r.status, JSON.stringify(r.statusText), r.ok,
            JSON.stringify(r.url), r.type, r.redirected, r.bodyUsed,
            typeof r.body, r.headers instanceof Headers,
            r.headers.get("content-type")].join("/");
        });
        T("string-body", function () {
          var r = new Response("hi");
          return r.headers.get("content-type") + "/" + typeof r.body +
            "/" + (r.body instanceof ReadableStream);
        });
        T("status-range", function () {
          return [199, 200, 299, 300, 404, 599, 600].map(function (s) {
            try { return s + "=" + new Response(null, { status: s }).ok; }
            catch (e) { return s + "=" + e.name; }
          }).join(".");
        });
        T("null-body-status", function () {
          return [204, 205, 304].map(function (s) {
            try {
              var r = new Response("x", { status: s });
              return s + "=ok";
            } catch (e) { return s + "=" + e.name; }
          }).join(".");
        });
        T("statusText", function () {
          var r = new Response(null,
            { status: 418, statusText: "Teapot" });
          return r.status + "/" + r.statusText;
        });
        T("bad-statusText", function () {
          return new Response(null,
            { statusText: "bad\ntext" }).statusText;
        });
        T("headers-init", function () {
          var r = new Response("x",
            { headers: { "x-a": "1", "content-type": "text/html" } });
          return r.headers.get("x-a") + "/" +
            r.headers.get("content-type");
        });
        T("clone", function () {
          var r = new Response("hi", { status: 201 });
          var c = r.clone();
          return (c instanceof Response) + "/" + c.status + "/" +
            (c.headers !== r.headers);
        });
        T("static-json", function () {
          var r = Response.json({ a: 1 }, { status: 202 });
          return [r instanceof Response, r.status,
            r.headers.get("content-type")].join("/");
        });
        T("static-json-circular", function () {
          var o = {}; o.self = o;
          try { return typeof Response.json(o); }
          catch (e) { throw { name: e.name, message: "" }; }
        });
        T("static-redirect", function () {
          var r = Response.redirect("https://example.com/new", 301);
          return [r.status, r.headers.get("location")].join("/");
        });
        T("static-redirect-bad", function () {
          return Response.redirect("https://example.com/", 200).status;
        });
        T("static-error", function () {
          var r = Response.error();
          return [r.status, r.type, r.ok].join("/");
        });
        T("brand", function () {
          return Response.prototype.clone.call({});
        });
        return out.join(",");
        "##
        ),
    ),
    (
        "url-edges",
        concat!(
            r##"
        var out = [];
        function T(label, fn) { try { out.push(label + ":" + fn()); }
          catch (e) { out.push(label + ":throw:" + e.name + ":" + e.message); } }
        T("fields", function () {
          var u = new URL(
            "https://user:pass@EXAMPLE.com:8443/a/b?x=1#frag");
          return [u.href, u.origin, u.protocol, u.host, u.hostname,
            u.port, u.pathname, u.search, u.hash, u.username,
            u.password].join("/");
        });
        T("default-port", function () {
          return new URL("https://example.com:443/").href + " " +
            new URL("http://example.com:80/").href + " " +
            new URL("http://example.com:8080/").port;
        });
        T("relative", function () {
          return new URL("../c", "https://example.com/a/b").href +
            " " + new URL("?q=2", "https://example.com/a?x=1").href +
            " " + new URL("#h", "https://example.com/a").href +
            " " + new URL("//other.com/p", "https://example.com/").href;
        });
        T("opaque", function () {
          var u = new URL("mailto:someone@example.com");
          return [u.href, u.origin, u.protocol, u.pathname,
            JSON.stringify(u.host)].join("/");
        });
        T("file", function () {
          var u = new URL("file:///tmp/a b.txt");
          return [u.href, u.origin, u.pathname].join("/");
        });
        T("bad", function () { return new URL("::bad").href; });
        T("bad-base", function () {
          return new URL("/p", "::bad").href;
        });
        T("canParse-parse", function () {
          return [URL.canParse("https://example.com/"),
            URL.canParse("::bad"), URL.canParse("/p",
              "https://example.com/"),
            URL.parse("https://example.com/x").pathname,
            URL.parse("::bad")].join("/");
        });
        T("setters", function () {
          var u = new URL("https://example.com/a?x=1#h");
          u.pathname = "/b c"; u.search = "y=2"; u.hash = "frag";
          u.port = "8443"; u.hostname = "other.com";
          return u.href;
        });
        T("setter-invalid", function () {
          var u = new URL("https://example.com/a");
          u.port = "99999"; var a = u.href;
          u.hostname = "bad host"; var b = u.href;
          u.protocol = "http:"; var c = u.href;
          return a + " " + b + " " + c;
        });
        T("search-hash-clear", function () {
          var u = new URL("https://example.com/a?x=1#h");
          u.search = ""; u.hash = "";
          return u.href;
        });
        T("credentials-set", function () {
          var u = new URL("https://example.com/");
          u.username = "u@x"; u.password = "p:ss";
          return u.href;
        });
        T("toJSON", function () {
          var u = new URL("https://example.com/a");
          return u.toJSON() + "/" + JSON.stringify(u) + "/" +
            String(u);
        });
        T("searchParams-live", function () {
          var u = new URL("https://example.com/?a=1");
          var sp = u.searchParams;
          sp.append("b", "2");
          var same = u.searchParams === sp;
          u.search = "?c=3";
          return [same, u.href, sp.toString()].join("/");
        });
        T("object-url", function () {
          var url = URL.createObjectURL(new Blob(["x"]));
          var shape = /^blob:/.test(url);
          URL.revokeObjectURL(url);
          URL.revokeObjectURL("blob:nope");
          return shape + "/" + typeof url;
        });
        T("object-url-bad", function () {
          return URL.createObjectURL({});
        });
        T("percent", function () {
          var u = new URL("https://example.com/a%2fb?x=%zz");
          return u.pathname + "/" + u.search;
        });
        T("ipv6", function () {
          var u = new URL("http://[::1]:8080/p");
          return u.hostname + "/" + u.host + "/" + u.origin;
        });
        return out.join(",");
        "##
        ),
    ),
    (
        "usp-edges",
        concat!(
            r##"
        var out = [];
        function T(label, fn) { try { out.push(label + ":" + fn()); }
          catch (e) { out.push(label + ":throw:" + e.name + ":" + e.message); } }
        T("parse", function () {
          var p = new URLSearchParams("?a=1&b=two+words&a=3&c&d=%41%zz&e=%C3%A9");
          return [p.get("a"), p.getAll("a").join("."), p.get("b"),
            JSON.stringify(p.get("c")), p.get("d"), p.get("e"),
            p.size, p.has("a"), p.has("a", "3"), p.has("a", "9"),
            p.get("nope")].join("/");
        });
        T("init-forms", function () {
          var a = new URLSearchParams({ x: "1", y: "2" });
          var b = new URLSearchParams([["x", "1"], ["x", "2"]]);
          var c = new URLSearchParams(a);
          c.append("z", "3");
          return [a.toString(), b.toString(), a.toString(),
            c.toString()].join(";");
        });
        T("mutate", function () {
          var p = new URLSearchParams("a=1&b=2&a=3");
          p.set("a", "9");
          var s1 = p.toString();
          p.delete("a", "9");
          var s2 = p.toString();
          p.append("b", "5"); p.delete("b");
          return s1 + ";" + s2 + ";" + p.toString() + ";" + p.size;
        });
        T("sort", function () {
          var p = new URLSearchParams("b=2&a=1&b=1&a=2");
          p.sort();
          return p.toString();
        });
        T("encode", function () {
          var p = new URLSearchParams();
          p.append("a b", "x*y-z.w_q~!'()");
          p.append("uni", "caf\u00e9");
          return p.toString();
        });
        T("iterate", function () {
          var p = new URLSearchParams("a=1&b=2");
          var seen = [];
          p.forEach(function (v, k) { seen.push(k + "=" + v); });
          return seen.join(".") + "/" +
            Array.from(p.keys()).join(".") + "/" +
            Array.from(p.values()).join(".") + "/" +
            (p[Symbol.iterator] === p.entries);
        });
        T("semicolon", function () {
          var p = new URLSearchParams("a=1;b=2");
          return p.toString() + "/" + p.get("a");
        });
        T("bad-init", function () {
          return typeof new URLSearchParams(42);
        });
        T("brand", function () {
          return URLSearchParams.prototype.get.call({}, "a");
        });
        return out.join(",");
        "##
        ),
    ),
    (
        "formdata-behaviour",
        concat!(
            r##"
        var out = [];
        function T(label, fn) { try { out.push(label + ":" + fn()); }
          catch (e) { out.push(label + ":throw:" + e.name + ":" + e.message); } }
        T("basic", function () {
          var fd = new FormData();
          fd.append("a", "1"); fd.append("a", "2"); fd.append("b", "x");
          var r = [fd.get("a"), fd.getAll("a").join("."),
            fd.has("b"), fd.get("nope")].join("/");
          fd.set("a", "9");
          r += ";" + fd.getAll("a").join(".");
          fd.delete("a");
          return r + ";" + fd.has("a") + ";" +
            Array.from(fd.entries()).map(function (p) {
              return p.join("=");
            }).join(".");
        });
        T("file-entry", function () {
          var fd = new FormData();
          var f = new File(["data"], "note.txt",
            { type: "text/plain" });
          fd.append("upload", f);
          var got = fd.get("upload");
          return [got instanceof File, got instanceof Blob, got.name,
            got.size, got.type].join("/");
        });
        T("blob-entry", function () {
          var fd = new FormData();
          fd.append("upload", new Blob(["data"],
            { type: "text/plain" }));
          var got = fd.get("upload");
          return [typeof got, got instanceof File, got instanceof Blob,
            got && got.name, got && got.size].join("/");
        });
        T("blob-named", function () {
          var fd = new FormData();
          fd.append("upload", new Blob(["data"]), "custom.bin");
          var got = fd.get("upload");
          return [got instanceof File, got && got.name].join("/");
        });
        T("string-filename-arg", function () {
          var fd = new FormData();
          fd.append("a", "1", "ignored.txt");
          return fd.get("a");
        });
        T("from-form", function () {
          var fd = new FormData(document.getElementById("f"));
          return Array.from(fd.entries()).map(function (p) {
            return p.join("=");
          }).join(".");
        });
        T("bad-arg", function () {
          return typeof new FormData({});
        });
        T("iterate", function () {
          var fd = new FormData();
          fd.append("a", "1"); fd.append("b", "2");
          var seen = [];
          fd.forEach(function (v, k) { seen.push(k + "=" + v); });
          return seen.join(".") + "/" +
            Array.from(fd.keys()).join(".") + "/" +
            (fd[Symbol.iterator] === fd.entries);
        });
        T("brand", function () {
          return FormData.prototype.get.call({}, "a");
        });
        return out.join(",");
        "##
        ),
    ),
    (
        "blob-file-edges",
        concat!(
            r##"
        var out = [];
        function T(label, fn) { try { out.push(label + ":" + fn()); }
          catch (e) { out.push(label + ":throw:" + e.name + ":" + e.message); } }
        T("parts", function () {
          var b = new Blob(["ab", new Uint8Array([99, 100]),
            new Blob(["ef"]), new ArrayBuffer(2), 42, null]);
          return b.size + "/" + JSON.stringify(b.type);
        });
        T("dataview-part", function () {
          var buf = new Uint8Array([1, 2, 3, 4]).buffer;
          var b = new Blob([new DataView(buf, 1, 2)]);
          return b.size;
        });
        T("type-normalize", function () {
          return [new Blob([], { type: "TEXT/Plain" }).type,
            new Blob([], { type: "not a type!" }).type,
            new Blob([], { type: "text/plain;charset=utf-8" }).type]
            .join(";");
        });
        T("slice", function () {
          var b = new Blob(["hello world"], { type: "text/plain" });
          return [b.slice(6).size, b.slice(-5).size,
            b.slice(6, 8).size, b.slice(50).size,
            b.slice(0, 5, "TEXT/HTML").type,
            b.slice(0, 5) instanceof Blob,
            b.slice(0, 5) instanceof File].join("/");
        });
        T("no-parts", function () {
          return new Blob().size + "/" + new Blob(null).size;
        });
        T("bad-parts", function () {
          return new Blob("notarray").size;
        });
        T("file", function () {
          var f = new File(["hi"], "a.txt",
            { type: "text/plain", lastModified: 1234567890 });
          return [f.name, f.size, f.type, f.lastModified,
            JSON.stringify(f.webkitRelativePath)].join("/");
        });
        T("file-defaults", function () {
          var f = new File([], "b.bin");
          return [f.name, f.size, JSON.stringify(f.type),
            typeof f.lastModified, f.lastModified > 0].join("/");
        });
        T("file-no-name", function () {
          return new File([]).name;
        });
        T("brand", function () {
          return Blob.prototype.slice.call({});
        });
        return out.join(",");
        "##
        ),
    ),
    (
        "abort-behaviour",
        concat!(
            r##"
        var out = [];
        function T(label, fn) { try { out.push(label + ":" + fn()); }
          catch (e) { out.push(label + ":throw:" + e.name + ":" + e.message); } }
        T("basic", function () {
          var ac = new AbortController();
          var before = ac.signal.aborted;
          var seen = [];
          ac.signal.addEventListener("abort", function (e) {
            seen.push(e.type + "/" + (e.target === ac.signal));
          });
          ac.signal.onabort = function () { seen.push("onabort"); };
          ac.abort();
          ac.abort();
          return [before, ac.signal.aborted, ac.signal.reason.name,
            ac.signal.reason instanceof DOMException,
            seen.join(".")].join("/");
        });
        T("custom-reason", function () {
          var ac = new AbortController();
          var reason = new Error("custom");
          ac.abort(reason);
          var thrown;
          try { ac.signal.throwIfAborted(); }
          catch (e) { thrown = e === reason; }
          return (ac.signal.reason === reason) + "/" + thrown;
        });
        T("throwIfAborted-ok", function () {
          var ac = new AbortController();
          return String(ac.signal.throwIfAborted());
        });
        T("signal-identity", function () {
          var ac = new AbortController();
          return ac.signal === ac.signal;
        });
        T("static-abort", function () {
          var s = AbortSignal.abort();
          var s2 = AbortSignal.abort("why");
          return [s instanceof AbortSignal, s.aborted, s.reason.name,
            s2.reason].join("/");
        });
        T("static-timeout", function () {
          var s = AbortSignal.timeout(10000);
          return [s instanceof AbortSignal, s.aborted].join("/");
        });
        T("static-any", function () {
          var a = new AbortController(), b = new AbortController();
          var s = AbortSignal.any([a.signal, b.signal]);
          var before = s.aborted;
          b.abort("b-reason");
          return [s instanceof AbortSignal, before, s.aborted,
            s.reason].join("/");
        });
        T("static-any-preaborted", function () {
          var s = AbortSignal.any([AbortSignal.abort("pre")]);
          return s.aborted + "/" + s.reason;
        });
        T("static-any-bad", function () {
          return typeof AbortSignal.any([{}]);
        });
        T("brand", function () {
          return AbortController.prototype.abort.call({});
        });
        return out.join(",");
        "##
        ),
    ),
    (
        "text-codec-edges",
        concat!(
            r##"
        var out = [];
        function T(label, fn) { try { out.push(label + ":" + fn()); }
          catch (e) { out.push(label + ":throw:" + e.name + ":" + e.message); } }
        function hex(bytes) {
          return Array.from(bytes).map(function (b) {
            return ("0" + b.toString(16)).slice(-2);
          }).join("");
        }
        T("encode", function () {
          var e = new TextEncoder();
          return [e.encoding, hex(e.encode("a\u00e9\u20ac\ud83d\ude00")),
            e.encode() instanceof Uint8Array,
            hex(e.encode("\ud800"))].join("/");
        });
        T("encodeInto", function () {
          var e = new TextEncoder();
          var buf = new Uint8Array(4);
          var r = e.encodeInto("a\u00e9b", buf);
          return [r.read, r.written, hex(buf)].join("/");
        });
        T("encodeInto-small", function () {
          var e = new TextEncoder();
          var buf = new Uint8Array(2);
          var r = e.encodeInto("\u20ac\u20ac", buf);
          return [r.read, r.written, hex(buf)].join("/");
        });
        T("decode", function () {
          var d = new TextDecoder();
          return [d.encoding, d.fatal, d.ignoreBOM,
            d.decode(new Uint8Array([97, 0xc3, 0xa9])),
            JSON.stringify(d.decode())].join("/");
        });
        T("decode-invalid", function () {
          var d = new TextDecoder();
          var s = d.decode(new Uint8Array([0xff, 0xfe, 0x61, 0xc3]));
          return s.length + "/" + Array.from(s).map(function (c) {
            return c.charCodeAt(0).toString(16);
          }).join(".");
        });
        T("decode-fatal", function () {
          var d = new TextDecoder("utf-8", { fatal: true });
          return d.decode(new Uint8Array([0xff]));
        });
        T("decode-bom", function () {
          var bytes = new Uint8Array([0xef, 0xbb, 0xbf, 97]);
          return JSON.stringify(new TextDecoder().decode(bytes)) +
            "/" + JSON.stringify(new TextDecoder("utf-8",
              { ignoreBOM: true }).decode(bytes));
        });
        T("decode-stream-split", function () {
          var d = new TextDecoder();
          var a = d.decode(new Uint8Array([0xc3]), { stream: true });
          var b = d.decode(new Uint8Array([0xa9]));
          return JSON.stringify(a) + "/" + JSON.stringify(b);
        });
        T("labels", function () {
          return ["utf-8", "UTF8", "unicode-1-1-utf-8", "utf-16le",
            "utf-16be", "iso-8859-1", "windows-1252", "shift_jis"]
            .map(function (l) {
              try { return l + "=" + new TextDecoder(l).encoding; }
              catch (e) { return l + "=" + e.name; }
            }).join(";");
        });
        T("bad-label", function () {
          return new TextDecoder("bogus-label").encoding;
        });
        T("decode-views", function () {
          var d = new TextDecoder();
          var buf = new Uint8Array([120, 97, 98, 121]).buffer;
          return d.decode(buf) + "/" +
            d.decode(new DataView(buf, 1, 2)) + "/" +
            d.decode(new Uint16Array([0x6261]));
        });
        T("brand", function () {
          return TextEncoder.prototype.encode.call({}, "a");
        });
        return out.join(",");
        "##
        ),
    ),
    (
        "base64-edges",
        concat!(
            r##"
        var out = [];
        function T(label, fn) { try { out.push(label + ":" + fn()); }
          catch (e) { out.push(label + ":throw:" + e.name + ":" + e.message); } }
        T("roundtrip", function () {
          return btoa("hello") + "/" + atob("aGVsbG8=") + "/" +
            btoa("") + "/" + JSON.stringify(atob(""));
        });
        T("binary", function () {
          var s = "";
          for (var i = 0; i < 256; i++) s += String.fromCharCode(i);
          var back = atob(btoa(s));
          return back === s && back.length;
        });
        T("whitespace", function () {
          return JSON.stringify(atob(" aGVs\nbG8= "));
        });
        T("no-padding", function () {
          return atob("aGVsbG8") + "/" + atob("YQ") + "/" + atob("YWI");
        });
        T("invalid", function () {
          return ["!", "a", "a===", "YQ=Y", "aGVsbG8===", String.fromCharCode(35,35,35,35)]
            .map(function (s) {
              try { return JSON.stringify(atob(s)); }
              catch (e) { return e.name; }
            }).join(";");
        });
        T("btoa-nonlatin1", function () {
          return btoa("caf\u00e9") + "/" + btoa("\u0100");
        });
        T("coerce", function () {
          return btoa(42) + "/" + atob(1234);
        });
        return out.join(",");
        "##
        ),
    ),
    (
        "crypto-sync",
        concat!(
            r##"
        var out = [];
        function T(label, fn) { try { out.push(label + ":" + fn()); }
          catch (e) { out.push(label + ":throw:" + e.name + ":" + e.message); } }
        T("getRandomValues", function () {
          var a = new Uint8Array(16);
          var r = crypto.getRandomValues(a);
          var b = new Int32Array(4);
          crypto.getRandomValues(b);
          return [r === a, a.length, typeof a[0],
            b.length].join("/");
        });
        T("grv-types", function () {
          return ["Uint8Array","Int8Array","Uint16Array","Int32Array",
            "Uint32Array","Float64Array","BigInt64Array"].map(function (n) {
            try {
              crypto.getRandomValues(new globalThis[n](2));
              return n + "=ok";
            } catch (e) { return n + "=" + e.name; }
          }).join(";");
        });
        T("grv-too-big", function () {
          crypto.getRandomValues(new Uint8Array(65537));
          return "ok";
        });
        T("grv-bad", function () {
          return crypto.getRandomValues([1, 2, 3]);
        });
        T("randomUUID", function () {
          var u = crypto.randomUUID();
          return [typeof u, u.length,
            /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(u),
            crypto.randomUUID() !== u].join("/");
        });
        T("brand", function () {
          return Crypto.prototype.getRandomValues.call({},
            new Uint8Array(1));
        });
        return out.join(",");
        "##
        ),
    ),
    (
        "xhr-shape",
        concat!(
            r##"
        var out = [];
        function T(label, fn) { try { out.push(label + ":" + fn()); }
          catch (e) { out.push(label + ":throw:" + e.name + ":" + e.message); } }
        T("constants", function () {
          var x = new XMLHttpRequest();
          return [XMLHttpRequest.UNSENT, XMLHttpRequest.OPENED,
            XMLHttpRequest.HEADERS_RECEIVED, XMLHttpRequest.LOADING,
            XMLHttpRequest.DONE, x.UNSENT, x.DONE].join("/");
        });
        T("defaults", function () {
          var x = new XMLHttpRequest();
          return [x.readyState, x.status, JSON.stringify(x.statusText),
            JSON.stringify(x.responseText), JSON.stringify(x.response),
            JSON.stringify(x.responseType),
            JSON.stringify(x.responseURL), x.timeout,
            x.withCredentials, typeof x.upload,
            x.upload instanceof EventTarget,
            typeof x.responseXML].join("/");
        });
        T("responseType-set", function () {
          var x = new XMLHttpRequest();
          return ["", "text", "json", "arraybuffer", "blob",
            "document", "bogus"].map(function (t) {
            try { x.responseType = t; return t + "=" + x.responseType; }
            catch (e) { return t + "=" + e.name + ":" + e.message; }
          }).join(";");
        });
        T("open-validation", function () {
          var x = new XMLHttpRequest();
          var r = [];
          [["GET", "/text", true], ["get", "/text", true],
           ["GE T", "/text", true], ["CONNECT", "/text", true],
           ["GET", "::bad", true], ["GET", "/text", false],
           ["POST", "/echo", true]].forEach(function (a) {
            try {
              x.open(a[0], a[1], a[2]);
              r.push(a[0] + "=" + x.readyState);
            } catch (e) { r.push(a[0] + "=" + e.name + ":" + e.message); }
          });
          return r.join(";");
        });
        T("setRequestHeader", function () {
          var x = new XMLHttpRequest();
          var r = [];
          try { x.setRequestHeader("x-a", "1"); r.push("pre=ok"); }
          catch (e) { r.push("pre=" + e.name); }
          x.open("GET", "/text");
          x.setRequestHeader("X-A", "1");
          x.setRequestHeader("x-a", "2");
          try { x.setRequestHeader("bad name", "v"); r.push("bad=ok"); }
          catch (e) { r.push("bad=" + e.name); }
          return r.join(";");
        });
        T("headers-before-send", function () {
          var x = new XMLHttpRequest();
          return [x.getResponseHeader("content-type"),
            JSON.stringify(x.getAllResponseHeaders())].join("/");
        });
        T("timeout-credentials", function () {
          var x = new XMLHttpRequest();
          x.timeout = 250; x.withCredentials = true;
          var a = x.timeout + "/" + x.withCredentials;
          x.timeout = -5;
          return a + ";" + x.timeout;
        });
        T("overrideMimeType", function () {
          var x = new XMLHttpRequest();
          x.open("GET", "/text");
          return String(x.overrideMimeType("text/plain"));
        });
        T("send-before-open", function () {
          var x = new XMLHttpRequest();
          return String(x.send());
        });
        T("abort-before-send", function () {
          var x = new XMLHttpRequest();
          x.open("GET", "/text");
          x.abort();
          return x.readyState;
        });
        T("brand", function () {
          return XMLHttpRequest.prototype.open.call({}, "GET", "/text");
        });
        return out.join(",");
        "##
        ),
    ),
    (
        "ws-es-shape",
        concat!(
            r##"
        var out = [];
        function T(label, fn) { try { out.push(label + ":" + fn()); }
          catch (e) { out.push(label + ":throw:" + e.name + ":" + e.message); } }
        T("ws-constants", function () {
          var ws = new WebSocket("wss://example.com/echo", ["chat"]);
          var r = [WebSocket.CONNECTING, WebSocket.OPEN,
            WebSocket.CLOSING, WebSocket.CLOSED, ws.CONNECTING,
            ws.readyState, ws.url, ws.binaryType, ws.bufferedAmount,
            JSON.stringify(ws.protocol), JSON.stringify(ws.extensions),
            ws.onopen, ws.onmessage, ws.onerror, ws.onclose].join("/");
          ws.close();
          return r + ";" + ws.readyState;
        });
        T("ws-validation", function () {
          return [["https://example.com/", undefined],
            ["::bad", undefined],
            ["ws://example.com/", ["a", "a"]],
            ["ws://example.com/", ["bad proto"]],
            ["ws://example.com/", 42]].map(function (a) {
            try {
              var ws = new WebSocket(a[0], a[1]);
              ws.close();
              return "ok";
            } catch (e) { return e.name + ":" + e.message; }
          }).join(";");
        });
        T("ws-send-early", function () {
          var ws = new WebSocket("wss://example.com/echo");
          var r;
          try { ws.send("early"); r = "ok"; }
          catch (e) { r = e.name + ":" + e.message; }
          ws.close();
          return r;
        });
        T("ws-close-validation", function () {
          var ws = new WebSocket("wss://example.com/echo");
          var r = [1000, 1001, 2999, 3000, 4999, 5000].map(function (c) {
            try { ws.close(c); return c + "=ok"; }
            catch (e) { return c + "=" + e.name; }
          }).join(";");
          try { ws.close(1000, new Array(200).join("x")); r += ";long=ok"; }
          catch (e) { r += ";long=" + e.name; }
          return r;
        });
        T("es-shape", function () {
          var es = new EventSource("/text", { withCredentials: true });
          var r = [EventSource.CONNECTING, EventSource.OPEN,
            EventSource.CLOSED, es.CONNECTING, es.readyState, es.url,
            es.withCredentials, es.onopen, es.onmessage,
            es.onerror].join("/");
          es.close();
          return r + ";" + es.readyState;
        });
        T("es-validation", function () {
          return [["ws://example.com/", undefined],
            ["::bad", undefined], ["/text", 42]].map(function (a) {
            try {
              var es = new EventSource(a[0], a[1]);
              es.close();
              return "ok";
            } catch (e) { return e.name + ":" + e.message; }
          }).join(";");
        });
        return out.join(",");
        "##
        ),
    ),
    (
        "streams-shape",
        concat!(
            r##"
        var out = [];
        function T(label, fn) { try { out.push(label + ":" + fn()); }
          catch (e) { out.push(label + ":throw:" + e.name + ":" + e.message); } }
        T("readable", function () {
          var rs = new ReadableStream();
          var reader = rs.getReader();
          var r = [rs.locked, reader instanceof ReadableStreamDefaultReader,
            Object.prototype.toString.call(reader),
            typeof reader.read, typeof reader.cancel,
            typeof reader.releaseLock, typeof reader.closed].join("/");
          var locked;
          try { rs.getReader(); locked = "ok"; }
          catch (e) { locked = e.name + ":" + e.message; }
          reader.releaseLock();
          return r + ";" + locked + ";" + rs.locked;
        });
        T("byob", function () {
          var rs = new ReadableStream({ type: "bytes" });
          var reader = rs.getReader({ mode: "byob" });
          return Object.prototype.toString.call(reader) + "/" +
            typeof reader.read;
        });
        T("writable", function () {
          var ws = new WritableStream();
          var writer = ws.getWriter();
          var r = [ws.locked,
            writer instanceof WritableStreamDefaultWriter,
            Object.prototype.toString.call(writer), writer.desiredSize,
            typeof writer.write, typeof writer.close,
            typeof writer.abort, typeof writer.ready,
            typeof writer.closed].join("/");
          writer.releaseLock();
          return r + ";" + ws.locked;
        });
        T("transform", function () {
          var ts = new TransformStream();
          return [ts.readable instanceof ReadableStream,
            ts.writable instanceof WritableStream,
            ts.readable.locked, ts.writable.locked].join("/");
        });
        T("strategies", function () {
          var c = new CountQueuingStrategy({ highWaterMark: 3 });
          var b = new ByteLengthQueuingStrategy({ highWaterMark: 10 });
          return [c.highWaterMark, c.size("anything"),
            b.highWaterMark, b.size(new Uint8Array(4)),
            Object.prototype.toString.call(c)].join("/");
        });
        T("strategy-defaults", function () {
          return new CountQueuingStrategy().highWaterMark + "/" +
            new CountQueuingStrategy({}).highWaterMark;
        });
        T("controller-ctors", function () {
          return ["ReadableStreamDefaultController",
            "WritableStreamDefaultController",
            "TransformStreamDefaultController",
            "ReadableByteStreamController",
            "ReadableStreamBYOBReader",
            "ReadableStreamBYOBRequest"].map(function (n) {
            var C = globalThis[n];
            if (typeof C !== "function") return n + "=" + typeof C;
            try { new C(); return n + "=ok"; }
            catch (e) { return n + "=" + e.name + ":" + e.message; }
          }).join(";");
        });
        T("text-streams", function () {
          var enc = new TextEncoderStream();
          var dec = new TextDecoderStream();
          return [enc.readable instanceof ReadableStream,
            enc.writable instanceof WritableStream,
            Object.prototype.toString.call(enc), dec.encoding,
            dec.fatal, dec.ignoreBOM].join("/");
        });
        T("brand", function () {
          return ReadableStream.prototype.getReader.call({});
        });
        return out.join(",");
        "##
        ),
    ),
];

const REST_ASYNC: &[(&str, &str)] = &[
    (
        "fetch-text-headers-clone",
        r##"
        fetch("/text").then(function (r) {
          out.push("resp:" + [r.status, r.statusText, r.ok, r.url,
            r.type, r.redirected, r.bodyUsed,
            r.headers.get("content-type"), r.headers.get("x-one"),
            JSON.stringify(r.headers.getSetCookie &&
              r.headers.getSetCookie()),
            r.body instanceof ReadableStream].join("/"));
          var c = r.clone();
          return r.text().then(function (t) {
            out.push("text:" + t + "/used=" + r.bodyUsed);
            return c.text().then(function (t2) {
              out.push("clone-text:" + t2);
              return r.text().then(function (t3) {
                out.push("second-text:" + t3);
              }, function (e) {
                out.push("second-text:reject:" + e.name + ":" + e.message);
              });
            });
          });
        }, function (e) { out.push("fetch-reject:" + e.name); });
        "##,
    ),
    (
        "fetch-json-404",
        r##"
        fetch("/json").then(function (r) {
          out.push("json-resp:" + r.status + "/" + r.ok);
          return r.json().then(function (j) {
            out.push("json:" + JSON.stringify(j));
          });
        });
        fetch("/nope").then(function (r) {
          out.push("404:" + r.status + "/" + r.ok);
          return r.text().then(function (t) {
            out.push("404-text:" + t);
          });
        });
        fetch("/text").then(function (r) {
          return r.json().then(function () {
            out.push("bad-json:ok");
          }, function (e) {
            out.push("bad-json:reject:" + e.name);
          });
        });
        "##,
    ),
    (
        "fetch-echo-bodies",
        r##"
        function echo(label, init) {
          return fetch("/echo", init).then(function (r) {
            return r.text().then(function (t) {
              out.push(label + ":" + t);
            });
          }, function (e) {
            out.push(label + ":reject:" + e.name + ":" + e.message);
          });
        }
        var fd = new FormData();
        fd.append("a", "1"); fd.append("b", "two words");
        echo("string", { method: "POST", body: "hi",
          headers: { "x-custom": "v1" } })
        .then(function () {
          return echo("usp", { method: "POST",
            body: new URLSearchParams("a=1&b=two+words") });
        }).then(function () {
          return echo("formdata", { method: "POST", body: fd });
        }).then(function () {
          return echo("blob", { method: "POST",
            body: new Blob(["blobby"], { type: "text/plain" }) });
        }).then(function () {
          return echo("bytes", { method: "POST",
            body: new Uint8Array([65, 66]) });
        }).then(function () {
          return fetch(new Request("https://example.com/echo",
              { method: "PUT", body: "via-request" }))
            .then(function (r) { return r.text(); })
            .then(function (t) { out.push("request-obj:" + t); });
        });
        "##,
    ),
    (
        "fetch-errors-abort",
        r##"
        fetch("http://[invalid").then(function () {
          out.push("bad-url:ok");
        }, function (e) {
          out.push("bad-url:reject:" + e.name + ":" + e.message);
        });
        var pre = new AbortController();
        pre.abort();
        fetch("/text", { signal: pre.signal }).then(function () {
          out.push("preaborted:ok");
        }, function (e) {
          out.push("preaborted:reject:" + e.name);
        });
        var ac = new AbortController();
        fetch("/hang", { signal: ac.signal }).then(function () {
          out.push("inflight:ok");
        }, function (e) {
          out.push("inflight:reject:" + e.name);
        });
        setTimeout(function () { ac.abort(); }, 0);
        fetch("/text", { method: "GET", body: "x" }).then(function () {
          out.push("get-body:ok");
        }, function (e) {
          out.push("get-body:reject:" + e.name + ":" + e.message);
        });
        "##,
    ),
    (
        "response-body-reads",
        r##"
        var r = new Response("hello");
        out.push("body:" + (r.body instanceof ReadableStream) +
          "/" + r.bodyUsed);
        r.blob().then(function (b) {
          out.push("blob:" + (b instanceof Blob) + "/" + b.size +
            "/" + b.type + "/" + Object.prototype.toString.call(b));
          return b.text();
        }).then(function (t) {
          out.push("blob-text:" + t);
        }, function (e) { out.push("blob:reject:" + e.name); });
        new Response(new Uint8Array([65, 66, 67])).arrayBuffer()
          .then(function (buf) {
            out.push("arrayBuffer:" + (buf instanceof ArrayBuffer) +
              "/" + buf.byteLength + "/" +
              Array.from(new Uint8Array(buf)).join("."));
          }, function (e) {
            out.push("arrayBuffer:reject:" + e.name);
          });
        new Response("a=1&b=two+words", { headers: {
          "content-type": "application/x-www-form-urlencoded" } })
          .formData().then(function (fd) {
            out.push("formData:" + (fd instanceof FormData) + "/" +
              fd.get("a") + "/" + fd.get("b"));
          }, function (e) {
            out.push("formData:reject:" + e.name + ":" + e.message);
          });
        var boundary = "----restboundary";
        var mp = "--" + boundary + "\r\n" +
          "Content-Disposition: form-data; name=\"a\"\r\n\r\n1\r\n" +
          "--" + boundary + "\r\n" +
          "Content-Disposition: form-data; name=\"f\"; " +
          "filename=\"n.txt\"\r\nContent-Type: text/plain\r\n\r\n" +
          "filebody\r\n--" + boundary + "--\r\n";
        new Response(mp, { headers: { "content-type":
          "multipart/form-data; boundary=" + boundary } })
          .formData().then(function (fd) {
            var f = fd.get("f");
            out.push("multipart:" + fd.get("a") + "/" +
              (f instanceof File) + "/" + (f && f.name) + "/" +
              (f && f.size));
          }, function (e) {
            out.push("multipart:reject:" + e.name + ":" + e.message);
          });
        new Response("plain").formData().then(function () {
          out.push("formData-plain:ok");
        }, function (e) {
          out.push("formData-plain:reject:" + e.name + ":" + e.message);
        });
        "##,
    ),
    (
        "request-body-reads",
        r##"
        var r = new Request("https://example.com/echo",
          { method: "POST", body: "payload" });
        out.push("req:" + typeof r.body + "/" + r.bodyUsed + "/" +
          (r.body instanceof ReadableStream));
        var c = r.clone();
        r.text().then(function (t) {
          out.push("req-text:" + t + "/used=" + r.bodyUsed);
          return c.text();
        }).then(function (t) {
          out.push("req-clone-text:" + t);
          return r.text().then(function (t2) {
            out.push("req-second:" + t2);
          }, function (e) {
            out.push("req-second:reject:" + e.name);
          });
        }, function (e) { out.push("req:reject:" + e.name); });
        new Request("https://example.com/",
          { method: "POST", body: "{\"k\":2}" }).json()
          .then(function (j) { out.push("req-json:" + j.k); });
        new Request("https://example.com/",
          { method: "POST", body: "abc" }).blob()
          .then(function (b) {
            out.push("req-blob:" + (b instanceof Blob) + "/" + b.size);
          }, function (e) {
            out.push("req-blob:reject:" + e.name);
          });
        "##,
    ),
    (
        "fetch-body-stream-reader",
        r##"
        fetch("/text").then(function (r) {
          var reader = r.body.getReader();
          out.push("locked:" + r.body.locked);
          var chunks = [];
          function step() {
            return reader.read().then(function (res) {
              if (res.done) {
                out.push("chunks:" + chunks.join(";"));
                reader.releaseLock();
                out.push("unlocked:" + r.body.locked);
                return;
              }
              chunks.push(new TextDecoder().decode(res.value));
              return step();
            });
          }
          return step();
        });
        fetch("/text").then(function (r) {
          return r.body.cancel("no thanks").then(function () {
            out.push("cancel:ok");
          }, function (e) {
            out.push("cancel:reject:" + e.name);
          });
        });
        "##,
    ),
    (
        "xhr-text-events",
        r##"
        var x = new XMLHttpRequest();
        var events = [];
        ["readystatechange", "loadstart", "progress", "load",
         "loadend", "error", "abort", "timeout"].forEach(function (n) {
          x.addEventListener(n, function (e) {
            events.push(n + "@" + x.readyState +
              (e.loaded !== undefined
                ? "(" + e.loaded + "/" + e.total + "/" +
                  e.lengthComputable + ")" : ""));
          });
        });
        x.open("GET", "/text");
        out.push("opened:" + x.readyState);
        x.setRequestHeader("x-custom", "v");
        x.send();
        x.addEventListener("loadend", function () {
          out.push("events:" + events.join(","));
          out.push("result:" + [x.status, x.statusText,
            x.responseText, x.response, x.responseURL,
            x.getResponseHeader("content-type"),
            x.getResponseHeader("x-one"),
            x.getResponseHeader("nope")].join("/"));
          out.push("all-headers:" +
            JSON.stringify(x.getAllResponseHeaders()));
        });
        "##,
    ),
    (
        "xhr-json-and-post",
        r##"
        var x = new XMLHttpRequest();
        x.open("GET", "/json");
        x.responseType = "json";
        x.onload = function () {
          out.push("json:" + x.status + "/" +
            JSON.stringify(x.response) + "/" +
            JSON.stringify(x.responseText));
          var fd = new FormData();
          fd.append("a", "1"); fd.append("b", "two words");
          var y = new XMLHttpRequest();
          y.open("POST", "/echo");
          y.setRequestHeader("x-custom", "one");
          y.setRequestHeader("X-Custom", "two");
          y.onload = function () {
            out.push("fd-echo:" + y.responseText);
            var z = new XMLHttpRequest();
            z.open("POST", "/echo");
            z.onload = function () {
              out.push("usp-echo:" + z.responseText);
              var w = new XMLHttpRequest();
              w.open("POST", "/echo");
              w.onload = function () {
                out.push("blob-echo:" + w.responseText);
              };
              w.onerror = function () { out.push("blob-echo:error"); };
              try {
                w.send(new Blob(["blobby"], { type: "text/plain" }));
              } catch (e) {
                out.push("blob-send:throw:" + e.name + ":" + e.message);
              }
            };
            z.send(new URLSearchParams("a=1&b=two+words"));
          };
          y.send(fd);
        };
        x.send();
        "##,
    ),
    (
        "xhr-response-types",
        r##"
        function attempt(label, type) {
          var x = new XMLHttpRequest();
          x.open("GET", "/text");
          try { x.responseType = type; }
          catch (e) {
            out.push(label + ":set-throw:" + e.name + ":" + e.message);
            return;
          }
          x.onload = function () {
            var r = x.response;
            var desc = r === null ? "null"
              : r instanceof ArrayBuffer ? "ab:" + r.byteLength
              : r instanceof Blob ? "blob:" + r.size + "/" + r.type
              : typeof r + ":" + String(r).slice(0, 30);
            out.push(label + ":" + desc);
          };
          x.onerror = function () { out.push(label + ":error"); };
          x.send();
        }
        attempt("arraybuffer", "arraybuffer");
        attempt("blob", "blob");
        attempt("document", "document");
        attempt("text", "text");
        "##,
    ),
    (
        "xhr-abort-404",
        r##"
        var x = new XMLHttpRequest();
        x.open("GET", "/nope");
        x.onload = function () {
          out.push("404:" + x.status + "/" + x.responseText);
        };
        x.send();
        var y = new XMLHttpRequest();
        var events = [];
        ["abort", "load", "loadend", "error"].forEach(function (n) {
          y.addEventListener(n, function () { events.push(n); });
        });
        y.open("GET", "/hang");
        y.send();
        setTimeout(function () {
          y.abort();
          out.push("abort:" + events.join(",") + "/" + y.readyState +
            "/" + y.status);
        }, 0);
        "##,
    ),
    (
        "filereader-modes",
        r##"
        var blob = new Blob(["hello"], { type: "text/plain" });
        var fr = new FileReader();
        var events = [];
        ["loadstart", "progress", "load", "loadend", "error",
         "abort"].forEach(function (n) {
          fr.addEventListener(n, function (e) {
            events.push(n + "@" + fr.readyState +
              (e.loaded !== undefined
                ? "(" + e.loaded + "/" + e.total + ")" : ""));
          });
        });
        out.push("fr-consts:" + [FileReader.EMPTY, FileReader.LOADING,
          FileReader.DONE, fr.EMPTY, fr.DONE].join("/"));
        fr.onloadend = function () {
          out.push("events:" + events.join(","));
          out.push("text:" + fr.result + "/" + fr.error);
          var fr2 = new FileReader();
          fr2.onload = function () {
            out.push("dataurl:" + fr2.result);
            var fr3 = new FileReader();
            fr3.onload = function () {
              out.push("arraybuffer:" +
                (fr3.result instanceof ArrayBuffer) + "/" +
                fr3.result.byteLength);
              var fr4 = new FileReader();
              fr4.onload = function () {
                out.push("binary:" + fr4.result);
                var fr5 = new FileReader();
                fr5.onload = function () {
                  out.push("latin1:" + fr5.result);
                };
                fr5.onerror = function () {
                  out.push("latin1:error:" + fr5.error.name);
                };
                fr5.readAsText(new Blob([new Uint8Array([0xe9])]),
                  "iso-8859-1");
              };
              fr4.readAsBinaryString(blob);
            };
            fr3.readAsArrayBuffer(blob);
          };
          fr2.readAsDataURL(blob);
        };
        fr.readAsText(blob);
        out.push("busy-state:" + fr.readyState);
        try { fr.readAsText(blob); out.push("busy:ok"); }
        catch (e) { out.push("busy:throw:" + e.name + ":" + e.message); }
        "##,
    ),
    (
        "blob-file-async",
        r##"
        var f = new File(["hello world"], "a.txt",
          { type: "text/plain" });
        f.text().then(function (t) { out.push("file-text:" + t); });
        f.slice(6).text().then(function (t) {
          out.push("slice-text:" + t);
        });
        f.arrayBuffer().then(function (buf) {
          out.push("file-ab:" + buf.byteLength + "/" +
            new TextDecoder().decode(buf));
        });
        var reader = f.stream().getReader();
        var parts = [];
        (function step() {
          reader.read().then(function (res) {
            if (res.done) {
              out.push("file-stream:" + parts.join(";"));
              return;
            }
            parts.push(new TextDecoder().decode(res.value));
            step();
          });
        })();
        if (typeof f.bytes === "function") {
          f.bytes().then(function (b) {
            out.push("file-bytes:" + (b instanceof Uint8Array) +
              "/" + b.length);
          });
        } else {
          out.push("file-bytes:missing");
        }
        "##,
    ),
    (
        "streams-tee-pipe-cancel",
        r##"
        var src = new ReadableStream({
          start: function (c) {
            c.enqueue("a"); c.enqueue("b"); c.close();
          }
        });
        var pair = src.tee();
        out.push("tee:" + (pair[0] instanceof ReadableStream) + "/" +
          (pair[1] instanceof ReadableStream) + "/" + src.locked);
        function drain(rs, label) {
          var reader = rs.getReader();
          var got = [];
          return (function step() {
            return reader.read().then(function (res) {
              if (res.done) { out.push(label + ":" + got.join("")); return; }
              got.push(res.value);
              return step();
            });
          })();
        }
        drain(pair[0], "tee0").then(function () {
          return drain(pair[1], "tee1");
        }).then(function () {
          var collected = [];
          var ts = new TransformStream({
            transform: function (chunk, c) {
              c.enqueue(chunk.toUpperCase());
            },
            flush: function (c) { c.enqueue("!"); }
          });
          var input = new ReadableStream({
            start: function (c) {
              c.enqueue("x"); c.enqueue("y"); c.close();
            }
          });
          return input.pipeThrough(ts).pipeTo(new WritableStream({
            write: function (chunk) { collected.push(chunk); }
          })).then(function () {
            out.push("pipe:" + collected.join(""));
          });
        }).then(function () {
          var cancelled = "no";
          var rs = new ReadableStream({
            start: function (c) { c.enqueue("z"); },
            cancel: function (reason) { cancelled = reason; }
          });
          var reader = rs.getReader();
          return reader.read().then(function (res) {
            out.push("pre-cancel:" + res.value);
            return reader.cancel("bye");
          }).then(function () {
            out.push("cancelled:" + cancelled);
            return reader.read();
          }).then(function (res) {
            out.push("after-cancel:" + res.done + "/" +
              String(res.value));
          });
        }).then(function () {
          var rs = new ReadableStream({
            start: function (c) { c.error(new Error("boom")); }
          });
          return rs.getReader().read().then(function () {
            out.push("errored:ok");
          }, function (e) {
            out.push("errored:reject:" + e.message);
          });
        });
        "##,
    ),
    (
        "streams-backpressure",
        r##"
        var pulls = 0;
        var rs = new ReadableStream({
          pull: function (c) {
            pulls++;
            c.enqueue("chunk" + pulls);
            if (pulls >= 3) c.close();
          }
        }, { highWaterMark: 1 });
        var reader = rs.getReader();
        reader.read().then(function (r1) {
          out.push("bp1:" + r1.value + "/pulls=" + pulls);
          return reader.read();
        }).then(function (r2) {
          out.push("bp2:" + r2.value + "/pulls=" + pulls);
          return reader.read();
        }).then(function (r3) {
          out.push("bp3:" + r3.value + "/pulls=" + pulls);
          return reader.read();
        }).then(function (r4) {
          out.push("bp4:done=" + r4.done + "/pulls=" + pulls);
        });
        var sizes = [];
        var ws = new WritableStream({
          write: function (chunk) { sizes.push(chunk); }
        }, { highWaterMark: 2 });
        var writer = ws.getWriter();
        out.push("desired0:" + writer.desiredSize);
        writer.write("a");
        out.push("desired1:" + writer.desiredSize);
        writer.write("b");
        out.push("desired2:" + writer.desiredSize);
        writer.ready.then(function () {
          out.push("writer-ready:" + sizes.join(""));
          return writer.close();
        }).then(function () {
          out.push("writer-closed:" + writer.desiredSize);
        });
        "##,
    ),
    (
        "websocket-echo-binary",
        r##"
        var ws = new WebSocket("wss://example.com/echo", ["chat"]);
        var events = [];
        ws.onopen = function (e) {
          events.push("open:" + ws.readyState + "/" + ws.protocol +
            "/" + e.type);
          ws.send("ping");
          ws.send(new Uint8Array([1, 2, 3]));
          out.push("buffered:" + ws.bufferedAmount);
        };
        ws.onmessage = function (e) {
          var desc = typeof e.data === "string" ? "str:" + e.data
            : e.data instanceof ArrayBuffer
              ? "ab:" + Array.from(new Uint8Array(e.data)).join(".")
            : e.data instanceof Blob ? "blob:" + e.data.size
            : typeof e.data;
          events.push("msg:" + desc + "/" + e.origin);
          if (events.length >= 4) {
            ws.binaryType = "blob";
            ws.send(new Uint8Array([9, 9]));
          }
          if (events.length >= 5) {
            ws.close(1000, "done");
          }
        };
        ws.onclose = function (e) {
          events.push("close:" + e.code + "/" + e.reason + "/" +
            e.wasClean + "/" + ws.readyState);
          out.push("ws:" + events.join(","));
        };
        ws.onerror = function () { events.push("error"); };
        "##,
    ),
    (
        "eventsource-utf8-split",
        r##"
        var es = new EventSource("/events-utf8");
        var events = [];
        es.onopen = function () {
          events.push("open:" + es.readyState);
        };
        es.onmessage = function (e) {
          events.push("msg:" + e.data + "/" + e.lastEventId + "/" +
            e.origin);
        };
        es.addEventListener("ping", function (e) {
          events.push("ping:" + JSON.stringify(e.data));
          es.close();
          events.push("closed:" + es.readyState);
          out.push("es:" + events.join(","));
        });
        es.onerror = function () { events.push("error"); };
        "##,
    ),
    (
        "abort-timeout-any-async",
        r##"
        var s = AbortSignal.timeout(5);
        s.addEventListener("abort", function () {
          out.push("timeout:" + s.aborted + "/" + s.reason.name);
        });
        var a = new AbortController();
        var any = AbortSignal.any([a.signal, AbortSignal.timeout(50)]);
        any.addEventListener("abort", function () {
          out.push("any:" + any.reason);
        });
        setTimeout(function () { a.abort("manual"); }, 0);
        "##,
    ),
    (
        "subtle-digest-vectors",
        r##"
        function hex(buf) {
          return Array.from(new Uint8Array(buf)).map(function (b) {
            return ("0" + b.toString(16)).slice(-2);
          }).join("");
        }
        var data = new TextEncoder().encode("abc");
        var chain = Promise.resolve();
        ["SHA-1", "SHA-256", "SHA-384", "SHA-512"].forEach(function (alg) {
          chain = chain.then(function () {
            return crypto.subtle.digest(alg, data).then(function (h) {
              out.push(alg + ":" + hex(h));
            }, function (e) {
              out.push(alg + ":reject:" + e.name);
            });
          });
        });
        chain.then(function () {
          return crypto.subtle.digest("MD5", data).then(function () {
            out.push("MD5:ok");
          }, function (e) {
            out.push("MD5:reject:" + e.name + ":" + e.message);
          });
        }).then(function () {
          return crypto.subtle.digest({ name: "sha-256" }, data)
            .then(function (h) {
              out.push("lower:" + hex(h).slice(0, 16));
            }, function (e) {
              out.push("lower:reject:" + e.name);
            });
        });
        "##,
    ),
    (
        "subtle-hmac-sign-verify",
        r##"
        function hex(buf) {
          return Array.from(new Uint8Array(buf)).map(function (b) {
            return ("0" + b.toString(16)).slice(-2);
          }).join("");
        }
        var keyBytes = new Uint8Array(20);
        for (var i = 0; i < 20; i++) keyBytes[i] = 0x0b;
        var data = new TextEncoder().encode("Hi There");
        crypto.subtle.importKey("raw", keyBytes,
          { name: "HMAC", hash: "SHA-256" }, false,
          ["sign", "verify"]).then(function (key) {
          out.push("key:" + (key instanceof CryptoKey) + "/" +
            key.type + "/" + key.extractable + "/" +
            key.algorithm.name + "/" + key.usages.join("."));
          return crypto.subtle.sign("HMAC", key, data).then(function (sig) {
            out.push("sig:" + hex(sig));
            return crypto.subtle.verify("HMAC", key, sig, data)
              .then(function (ok) {
                out.push("verify:" + ok);
                var bad = new Uint8Array(sig);
                bad[0] ^= 1;
                return crypto.subtle.verify("HMAC", key, bad, data);
              }).then(function (ok) {
                out.push("verify-bad:" + ok);
              });
          });
        }, function (e) {
          out.push("import:reject:" + e.name + ":" + e.message);
        });
        "##,
    ),
    (
        "subtle-generate-sign",
        r##"
        crypto.subtle.generateKey(
          { name: "ECDSA", namedCurve: "P-256" }, true,
          ["sign", "verify"]).then(function (pair) {
          out.push("pair:" + (pair.privateKey instanceof CryptoKey) +
            "/" + (pair.publicKey instanceof CryptoKey) + "/" +
            pair.privateKey.type + "/" + pair.publicKey.type);
          var data = new TextEncoder().encode("message");
          return crypto.subtle.sign(
            { name: "ECDSA", hash: "SHA-256" },
            pair.privateKey, data).then(function (sig) {
            out.push("ecdsa-sig:" + sig.byteLength);
            return crypto.subtle.verify(
              { name: "ECDSA", hash: "SHA-256" },
              pair.publicKey, sig, data);
          }).then(function (ok) {
            out.push("ecdsa-verify:" + ok);
          });
        }, function (e) {
          out.push("generate:reject:" + e.name + ":" + e.message);
        });
        crypto.subtle.generateKey(
          { name: "AES-GCM", length: 256 }, true,
          ["encrypt", "decrypt"]).then(function (key) {
          var iv = new Uint8Array(12);
          var data = new TextEncoder().encode("secret");
          return crypto.subtle.encrypt(
            { name: "AES-GCM", iv: iv }, key, data)
            .then(function (ct) {
              out.push("aes-ct:" + ct.byteLength);
              return crypto.subtle.decrypt(
                { name: "AES-GCM", iv: iv }, key, ct);
            }).then(function (pt) {
              out.push("aes-pt:" + new TextDecoder().decode(pt));
            });
        }, function (e) {
          out.push("aes:reject:" + e.name + ":" + e.message);
        });
        "##,
    ),
    (
        "xhr-upload-events",
        r##"
        var x = new XMLHttpRequest();
        var events = [];
        ["loadstart", "progress", "load", "loadend"].forEach(function (n) {
          x.upload.addEventListener(n, function (e) {
            events.push(n + "(" + e.loaded + "/" + e.total + "/" +
              e.lengthComputable + ")");
          });
        });
        out.push("upload:" + (x.upload instanceof XMLHttpRequestUpload) +
          "/" + (x.upload instanceof EventTarget) + "/" +
          Object.prototype.toString.call(x.upload));
        x.open("POST", "/echo");
        x.addEventListener("loadend", function () {
          out.push("upload-events:" + events.join(","));
          out.push("echo:" + x.responseText);
        });
        x.send("hello");
        "##,
    ),
    (
        "fetch-disturbed-clone",
        r##"
        var req = new Request("https://example.com/echo",
          { method: "POST", body: "data" });
        fetch(req).then(function (r) { return r.text(); })
          .then(function (t) {
            out.push("fetch-req:" + t + "/used=" + req.bodyUsed);
            try { req.clone(); out.push("clone-after:ok"); }
            catch (e) { out.push("clone-after:throw:" + e.name); }
            return fetch(req).then(function () {
              out.push("refetch:ok");
            }, function (e) {
              out.push("refetch:reject:" + e.name + ":" + e.message);
            });
          });
        var resp = new Response("body");
        var clone = resp.clone();
        resp.text().then(function (t) {
          out.push("resp:" + t + "/used=" + resp.bodyUsed +
            "/" + clone.bodyUsed);
          try { resp.clone(); out.push("resp-clone-after:ok"); }
          catch (e) { out.push("resp-clone-after:throw:" + e.name); }
          return clone.text();
        }).then(function (t) { out.push("resp-clone:" + t); });
        "##,
    ),
];

#[test]
fn rest_sync_differential() {
    let (_guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, REST_SYNC, false);
    assert!(
        mismatches.is_empty(),
        "REST sync mismatches ({} of {}):\n{}",
        mismatches.len(),
        REST_SYNC.len(),
        mismatches
            .iter()
            .map(|(name, quick, tok)| format!("{name}\n  quick: {quick}\n  tok:   {tok}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn rest_async_differential() {
    let (_guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, REST_ASYNC, true);
    assert!(
        mismatches.is_empty(),
        "REST async mismatches ({} of {}):\n{}",
        mismatches.len(),
        REST_ASYNC.len(),
        mismatches
            .iter()
            .map(|(name, quick, tok)| format!("{name}\n  quick: {quick}\n  tok:   {tok}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// Spec-better tok pins + honest partials that QuickJS does
/// not match yet (documented in WEB-API-TOP50.md R1 log):
/// clean own-key surface, BYOB rejection, blob: fetch gap.
#[test]
fn rest_tok_only() {
    let (_guard, mut realm) = realm();
    let out = diff_tok(
        &mut realm,
        r##"
        var out = [];
        out.push("own-headers:" + Object.keys(new Headers()).join("."));
        out.push("own-fd:" + Object.keys(new FormData()).join("."));
        out.push("own-resp:" +
          Object.keys(new Response("x")).sort().join("."));
        try {
          new ReadableStream().getReader({ mode: "byob" });
          out.push("byob:ok");
        } catch (e) { out.push("byob:throw:" + e.name); }
        var x = new XMLHttpRequest();
        out.push("responseXML:" + x.responseXML);
        return out.join(",");
        "##,
    );
    assert!(out.contains("own-headers:,"), "{out}");
    assert!(out.contains("byob:throw:TypeError"), "{out}");
    assert!(out.contains("responseXML:null"), "{out}");
}
