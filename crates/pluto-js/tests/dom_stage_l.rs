//! DOM stage L differential tests (blob/text-encoding/
//! streams/websocket/eventsource + URL/misc globals), in
//! their own test process for the same tok-js pool-cap
//! reason as tests/dom_stage_ijk.rs. One deterministic mock
//! FetchBackend (text + SSE routes) and one deterministic
//! mock WebSocketBackend serve BOTH engines -- the same
//! trait object shapes TabJs and TokJsRealm take -- so the
//! ordering log + console + error count compare directly.
//! See TOK-JS-EMBEDDING.md stage L.

use std::sync::Mutex;

use pluto_js::{EvalKind, JsEngine, JsValue, RealmConfig, TabJs, TokJsRealm};

static LOCK: Mutex<()> = Mutex::new(());

fn realm() -> (std::sync::MutexGuard<'static, ()>, TokJsRealm) {
    let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    (guard, TokJsRealm::new().expect("claim tok-js realm"))
}

const DIFF_DOC: &str = "<!doctype html><html><head><title>Test Page</title></head><body><div id=\"app\"><p id=\"para\">Hello</p><canvas id=\"cv\" width=\"4\" height=\"3\"></canvas></div></body></html>";
const DIFF_ORIGIN: &str = "https://example.com/";

fn diff_host() -> pluto_js::bindings::test_host::TestHost {
    pluto_js::bindings::test_host::TestHost::from_html(DIFF_DOC)
}

/// Deterministic fetch mock: /text (two chunks) and the SSE
/// routes EventSource drives. /events answers the first
/// request with messages + `retry: 10` and closes; the
/// reconnect (carrying Last-Event-ID) answers one more
/// message and stays open until the script closes it (the
/// channel sender is dropped, so no Done ever arrives --
/// close() cancels host-side).
struct MockFetchBackend {
    origin: Option<pluto_ipc::Origin>,
    event_requests: std::sync::atomic::AtomicUsize,
    log: std::sync::Arc<Mutex<Vec<String>>>,
}

impl MockFetchBackend {
    fn new() -> Self {
        Self {
            origin: Some(pluto_ipc::Origin::from_url(DIFF_ORIGIN)),
            event_requests: std::sync::atomic::AtomicUsize::new(0),
            log: std::sync::Arc::new(Mutex::new(Vec::new())),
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
        let last_event_id = request
            .headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case("last-event-id"))
            .map(|(_, v)| v.clone())
            .unwrap_or_default();
        self.log.lock().unwrap().push(format!(
            "{} {} cred={:?} body={} lastEventId={}",
            request.method,
            path,
            request.credentials,
            request
                .body
                .as_deref()
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .unwrap_or_else(|| "-".to_string()),
            last_event_id,
        ));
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
            "/text" => {
                send(FetchStreamEvent::Headers {
                    id,
                    status: 200,
                    status_text: "OK".into(),
                    headers: headers(&[("Content-Type", "text/plain")]),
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
            "/events" => {
                let nth = self
                    .event_requests
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                send(FetchStreamEvent::Headers {
                    id,
                    status: 200,
                    status_text: "OK".into(),
                    headers: headers(&[("Content-Type", "text/event-stream")]),
                    response_type: ResponseType::Basic,
                });
                if nth == 0 {
                    send(FetchStreamEvent::Chunk {
                        id,
                        bytes: b"retry: 10\n\ndata: first\nid: 7\n\nevent: ping\ndata: second\n\n: comment\ndata: third\n\n"
                            .to_vec(),
                    });
                    send(FetchStreamEvent::Done { id });
                } else {
                    send(FetchStreamEvent::Chunk {
                        id,
                        bytes: b"data: reconnected\n\n".to_vec(),
                    });
                    // Stay open: drop the sender clone without
                    // Done. The script closes the source.
                }
            }
            "/events-bad" => {
                send(FetchStreamEvent::Headers {
                    id,
                    status: 404,
                    status_text: "Not Found".into(),
                    headers: headers(&[("Content-Type", "text/plain")]),
                    response_type: ResponseType::Basic,
                });
                send(FetchStreamEvent::Done { id });
            }
            _ => {
                send(FetchStreamEvent::Headers {
                    id,
                    status: 404,
                    status_text: "Not Found".into(),
                    headers: Vec::new(),
                    response_type: ResponseType::Basic,
                });
                send(FetchStreamEvent::Done { id });
            }
        }
    }
}

/// Deterministic WebSocket mock: /echo opens (selecting the
/// first requested subprotocol), greets, and echoes sends;
/// /fail errors before open; /server-close opens, messages,
/// then closes clean. close() answers Closed echoing the
/// code/reason. All events send synchronously into the
/// channel; each engine's loop drains them as tasks.
struct MockWsBackend {
    log: std::sync::Arc<Mutex<Vec<String>>>,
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
            log: std::sync::Arc::new(Mutex::new(Vec::new())),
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
        self.log.lock().unwrap().push(format!(
            "connect {} protocols={:?} origin={}",
            request.url, request.protocols, request.origin
        ));
        let id = request.id;
        if request.url.ends_with("/fail") {
            let _ = events.send(WsEvent::Error {
                id,
                message: "connection refused".to_string(),
            });
            return;
        }
        self.senders.lock().unwrap().insert(id, events.clone());
        let _ = events.send(WsEvent::Opened {
            id,
            protocol: request.protocols.first().cloned().unwrap_or_default(),
        });
        if request.url.ends_with("/server-close") {
            let _ = events.send(WsEvent::Message {
                id,
                data: b"from server".to_vec(),
                is_binary: false,
            });
            let _ = events.send(WsEvent::Closed {
                id,
                code: Some(1000),
                reason: "bye".to_string(),
                clean: true,
            });
        } else {
            let _ = events.send(WsEvent::Message {
                id,
                data: b"welcome".to_vec(),
                is_binary: false,
            });
        }
    }

    fn send(&self, id: u64, data: Vec<u8>, is_binary: bool) {
        use pluto_js::bindings::websocket::WsEvent;
        self.log.lock().unwrap().push(format!(
            "send {id} binary={is_binary} {}",
            String::from_utf8_lossy(&data)
        ));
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
        self.log
            .lock()
            .unwrap()
            .push(format!("close {id} code={code:?} reason={reason}"));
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
         try {{ {script} }} catch (e) {{ \
         out.push('throw:' + (e && e.name) + ':' + \
         (e && e.message)); }} }})();"
    )
}

fn normalize_console(console: Vec<(String, String)>) -> Vec<(String, String)> {
    // QuickJS logs handled promise rejections (clipboard /
    // share / stream errors) to the console error channel;
    // tok-js does not. The observable script output already
    // pins the rejection shapes, so error lines drop out.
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

const DOM_STAGE_L_SYNC: &[(&str, &str)] = &[
    (
        "blob-basic",
        r##"
        var b = new Blob(["hello", " ", "world"], { type: "Text/Plain; charset=utf-8" });
        var empty = new Blob();
        var bad = new Blob(["x"], { type: "not a mime" });
        var native = new Blob(["a\nb\r\nc"], { endings: "native" });
        var transparent = new Blob(["a\nb"], { endings: "transparent" });
        return [b.size, b.type, empty.size, JSON.stringify(empty.type),
          bad.type, native.size, transparent.size,
          b instanceof Blob, typeof Blob].join(",");
        "##,
    ),
    (
        "blob-parts",
        r##"
        var buf = new ArrayBuffer(3);
        new Uint8Array(buf).set([65, 66, 67]);
        var view = new Uint8Array([68, 69]).subarray(1);
        var inner = new Blob(["F"]);
        var b = new Blob([buf, view, inner]);
        var fromString = new Blob("ab");
        var fromSet = new Blob(new Set(["x", "y"]));
        return [b.size, fromString.size, fromSet.size].join(",");
        "##,
    ),
    (
        "blob-slice",
        r##"
        var b = new Blob(["hello world"], { type: "text/plain" });
        var s1 = b.slice(6);
        var s2 = b.slice(-5, -1, "application/json");
        var s3 = b.slice(50, 10);
        var s4 = b.slice(0, 5, "bogus type");
        return [s1.size, s1.type, s2.size, s2.type, s3.size,
          JSON.stringify(s4.type), s1 instanceof Blob].join(",");
        "##,
    ),
    (
        "file-basic",
        r##"
        var f = new File(["data"], "notes.txt",
          { type: "text/plain", lastModified: 1234567 });
        var g = new File([], 42);
        return [f.name, f.size, f.type, f.lastModified,
          JSON.stringify(f.webkitRelativePath),
          f instanceof Blob,
          g.name, typeof g.lastModified].join(",");
        "##,
    ),
    (
        "arraybuffer-typedarray",
        r##"
        var buf = new ArrayBuffer(8);
        var u8 = new Uint8Array(buf);
        u8[0] = 255; u8[1] = 300; u8[2] = -1;
        var u16 = new Uint16Array(buf, 2, 2);
        u16[0] = 0x1234;
        var f64 = new Float64Array([1.5, -0.25]);
        var clamped = new Uint8ClampedArray([300, -5, 12.6]);
        var dv = new DataView(buf);
        var sliced = buf.slice(2, 4);
        return [buf.byteLength, u8[0], u8[1], u8[2], u8[2 + 0],
          u8[3], Array.from(u16).join("-"),
          f64[0], f64[1], Array.from(clamped).join("-"),
          dv.getUint8(0), dv.getUint16(2), dv.getUint16(2, true),
          sliced.byteLength, ArrayBuffer.isView(u8),
          ArrayBuffer.isView(buf), ArrayBuffer.isView(dv),
          u8 instanceof Uint8Array, u8.length, u8.byteOffset,
          u8.buffer === buf, Uint8Array.BYTES_PER_ELEMENT].join(",");
        "##,
    ),
    (
        "url-parse-fields",
        r##"
        var u = new URL("https://user:pass@Example.COM:8443/a/b?x=1&y=2#frag");
        var rel = new URL("../c?d=e", "https://example.com/a/b/");
        var opaque = new URL("mailto:someone@example.com");
        return [u.href, u.protocol, u.host, u.hostname, u.port,
          u.pathname, u.search, u.hash, u.origin,
          u.username, u.password, rel.href, opaque.protocol,
          opaque.pathname, opaque.origin, String(u)].join("|");
        "##,
    ),
    (
        "url-setters",
        r##"
        var u = new URL("https://example.com:443/a?x=1#h");
        var out = [u.href, u.port === ""];
        u.protocol = "http:";
        u.hostname = "other.example";
        u.port = "8080";
        u.pathname = "/new path";
        u.search = "?y=2";
        u.hash = "section";
        out.push(u.href);
        u.search = "";
        u.hash = "";
        u.port = "";
        out.push(u.href);
        u.href = "not a url";
        out.push(u.href);
        u.href = "https://final.example/";
        out.push(u.href);
        return out.join("|");
        "##,
    ),
    (
        "url-searchparams-live",
        r##"
        var u = new URL("https://example.com/p?a=1&b=2&a=3");
        var params = u.searchParams;
        var out = [params === u.searchParams, params.get("a"),
          params.getAll("a").join("-"), params.toString()];
        params.set("b", "9");
        out.push(u.href);
        params.append("c", "x y");
        out.push(u.search);
        u.search = "?z=1";
        out.push(params.toString(), params.get("a"));
        params.delete("z");
        out.push(u.href, JSON.stringify(u.search));
        return out.join("|");
        "##,
    ),
    (
        "url-username-password",
        r##"
        var u = new URL("https://example.com/");
        var out = [JSON.stringify(u.username),
          JSON.stringify(u.password)];
        u.username = "alice";
        out.push(u.href, u.username);
        u.password = "s3cret";
        out.push(u.href, u.password);
        u.username = "";
        out.push(u.href);
        return out.join("|");
        "##,
    ),
    (
        "url-canparse-parse",
        r##"
        var out = [URL.canParse("https://example.com/"),
          URL.canParse("not a url"),
          URL.canParse("/rel", "https://example.com/"),
          URL.parse("not a url"),
          URL.parse("https://example.com/x").pathname];
        try { new URL("::bad"); out.push("no-throw"); }
        catch (e) { out.push(e.name + ":" + e.message); }
        try { URL("https://example.com/"); out.push("no-throw"); }
        catch (e) { out.push(e.name + ":" + e.message); }
        return out.join("|");
        "##,
    ),
    (
        "url-create-object-url",
        r##"
        var b = new Blob(["x"], { type: "text/plain" });
        var url = URL.createObjectURL(b);
        var shape = url.replace(/\/[0-9]+$/, "/N");
        URL.revokeObjectURL(url);
        URL.revokeObjectURL("blob:nope/1");
        var out = [shape];
        try { URL.createObjectURL({}); out.push("no-throw"); }
        catch (e) { out.push(e.name + ":" + e.message); }
        try { URL.createObjectURL("x"); out.push("no-throw"); }
        catch (e) { out.push(e.name + ":" + e.message); }
        return out.join("|");
        "##,
    ),
    (
        "text-encoder",
        r##"
        var enc = new TextEncoder();
        var bytes = enc.encode("héllo→");
        var dest = new Uint8Array(4);
        var r1 = enc.encodeInto("héllo", dest);
        var dest2 = new Uint8Array(10);
        var r2 = enc.encodeInto("ab", dest2);
        var lone = enc.encode("\ud800x");
        return [enc.encoding, Array.from(bytes).join("-"),
          bytes instanceof Uint8Array, r1.read, r1.written,
          Array.from(dest).join("-"), r2.read, r2.written,
          Array.from(lone).join("-"),
          Array.from(enc.encode()).length].join("|");
        "##,
    ),
    (
        "text-decoder-labels",
        r##"
        var utf16 = new TextDecoder("utf-16le");
        var win = new TextDecoder("windows-1252");
        var bom = new TextDecoder("utf-8");
        var bomKeep = new TextDecoder("utf-8", { ignoreBOM: true });
        var out = [utf16.encoding, win.encoding,
          utf16.decode(new Uint8Array([104, 0, 105, 0])),
          win.decode(new Uint8Array([0x93, 0x94, 0xe9])),
          bom.decode(new Uint8Array([0xef, 0xbb, 0xbf, 104, 105])),
          bomKeep.decode(new Uint8Array([0xef, 0xbb, 0xbf, 104])).length,
          bom.fatal, bom.ignoreBOM, bomKeep.ignoreBOM];
        try { new TextDecoder("bogus-label"); out.push("no-throw"); }
        catch (e) { out.push(e.name + ":" + e.message); }
        try { new TextDecoder("replacement"); out.push("no-throw"); }
        catch (e) { out.push(e.name); }
        return out.join("|");
        "##,
    ),
    (
        "text-decoder-fatal",
        r##"
        var fatal = new TextDecoder("utf-8", { fatal: true });
        var loose = new TextDecoder();
        var out = [loose.decode(new Uint8Array([104, 0xff, 105]))];
        try {
          fatal.decode(new Uint8Array([0xff]));
          out.push("no-throw");
        } catch (e) { out.push(e.name + ":" + e.message); }
        out.push(fatal.decode(new Uint8Array([111, 107])));
        try { loose.decode("nope"); out.push("no-throw"); }
        catch (e) { out.push(e.name + ":" + e.message); }
        out.push(JSON.stringify(loose.decode()));
        out.push(loose.decode(new Uint8Array([65]).buffer));
        return out.join("|");
        "##,
    ),
    (
        "atob-btoa",
        r##"
        var out = [btoa("Hello, World!"), atob("SGVsbG8sIFdvcmxkIQ=="),
          btoa(""), atob(""), atob("SGVsbG8="), atob("SGVsbG8"),
          atob(" SGVs\nbG8= "), btoa("\xff\xfe")];
        try { atob("!!!"); out.push("no-throw"); }
        catch (e) { out.push(e.name + ":" + e.message); }
        try { atob("a"); out.push("no-throw"); }
        catch (e) { out.push(e.name); }
        try { btoa("\u0100"); out.push("no-throw"); }
        catch (e) { out.push(e.name + ":" + e.message); }
        return out.join("|");
        "##,
    ),
    (
        "structured-clone",
        r##"
        var original = { a: [1, { b: 2 }], when: new Date(1000),
          re: /ab+c/gi, map: new Map([["k", 3]]),
          set: new Set([4]), bytes: new Uint8Array([5, 6]) };
        original.self = original;
        var copy = structuredClone(original);
        var out = [copy.a[1].b, copy.when.getTime(),
          copy.re.source, copy.re.flags, copy.map.get("k"),
          copy.set.has(4), Array.from(copy.bytes).join("-"),
          original.bytes.length, copy.bytes.length,
          copy.bytes[0], Array.from(original.bytes).join("-"),
          Object.keys(original.bytes).join("-"),
          copy.self === copy, copy !== original,
          structuredClone(undefined),
          structuredClone(null)];
        try { structuredClone(function () {}); out.push("no-throw"); }
        catch (e) { out.push(e.name + ":" + e.message); }
        try { structuredClone({ x: 1 }, { transfer: [new ArrayBuffer(1)] }); out.push("no-throw"); }
        catch (e) { out.push(e.name + ":" + e.message); }
        try { structuredClone(new Blob(["x"])); out.push("no-throw"); }
        catch (e) { out.push(e.name + ":" + e.message); }
        try { structuredClone(document.body); out.push("no-throw"); }
        catch (e) { out.push(e.name + ":" + e.message); }
        return out.join("|");
        "##,
    ),
    (
        "crypto-basic",
        r##"
        var arr = new Uint8Array(16);
        var returned = crypto.getRandomValues(arr);
        var uuid = crypto.randomUUID();
        var out = [returned === arr, arr.length,
          /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(uuid),
          typeof crypto.getRandomValues];
        var u32 = new Uint32Array(2);
        out.push(crypto.getRandomValues(u32) === u32);
        try { crypto.getRandomValues(new Float64Array(1)); out.push("no-throw"); }
        catch (e) { out.push(e.name + ":" + e.message); }
        try { crypto.getRandomValues(new Uint8Array(65537)); out.push("no-throw"); }
        catch (e) { out.push(e.name + ":" + e.message); }
        try { crypto.getRandomValues([1, 2]); out.push("no-throw"); }
        catch (e) { out.push(e.name); }
        return out.join("|");
        "##,
    ),
    (
        "navigator-extras",
        r##"
        return [navigator.hardwareConcurrency > 0,
          navigator.maxTouchPoints, navigator.cookieEnabled,
          navigator.doNotTrack, navigator.appName,
          navigator.appCodeName, navigator.product,
          navigator.productSub, JSON.stringify(navigator.vendorSub),
          navigator.pdfViewerEnabled, navigator.webdriver,
          navigator.vibrate(), navigator.canShare(),
          navigator.userActivation.isActive,
          navigator.userActivation.hasBeenActive,
          typeof navigator.permissions.query,
          typeof navigator.storage.persist,
          typeof navigator.clipboard.readText,
          typeof navigator.mediaDevices.getUserMedia,
          typeof navigator.geolocation.getCurrentPosition,
          navigator.appVersion === navigator.userAgent.replace(/^Mozilla\//, "")
        ].join("|");
        "##,
    ),
    (
        "document-window-extras",
        r##"
        var out = [document.hidden, document.visibilityState,
          document.fullscreenElement, document.fullscreenEnabled,
          document.pictureInPictureElement,
          document.pictureInPictureEnabled, document.hasFocus(),
          document.characterSet, document.compatMode,
          document.domain, document.designMode,
          document.scrollingElement === document.documentElement,
          document.referrer === "",
          window.closed, window.opener, window.frames === window,
          window.parent === window, window.top === window,
          window.length, typeof window.postMessage,
          typeof window.print, window.outerWidth === window.innerWidth,
          window.screenX, window.scrollX, window.pageXOffset,
          window.locationbar.visible, window.isSecureContext,
          window.crossOriginIsolated, window.origin];
        window.status = "hi";
        out.push(window.status, window.defaultStatus);
        window.status = "";
        return out.join("|");
        "##,
    ),
    (
        "streams-sync-shape",
        r##"
        var rs = new ReadableStream();
        var out = [rs instanceof ReadableStream, rs.locked];
        var reader = rs.getReader();
        out.push(rs.locked, typeof reader.read,
          typeof reader.releaseLock, typeof reader.cancel,
          typeof reader.closed.then);
        try { rs.getReader(); out.push("no-throw"); }
        catch (e) { out.push(e.name + ":" + e.message); }
        reader.releaseLock();
        out.push(rs.locked);
        try { rs.getReader({ mode: "byob" }); out.push("no-throw"); }
        catch (e) { out.push(e.name + ":" + e.message); }
        var ws = new WritableStream();
        var writer = ws.getWriter();
        out.push(ws instanceof WritableStream, ws.locked,
          writer.desiredSize, typeof writer.write);
        try { ws.getWriter(); out.push("no-throw"); }
        catch (e) { out.push(e.name + ":" + e.message); }
        writer.releaseLock();
        out.push(ws.locked);
        var ts = new TransformStream();
        out.push(ts.readable instanceof ReadableStream,
          ts.writable instanceof WritableStream);
        var count = new CountQueuingStrategy({ highWaterMark: 3 });
        var byteLen = new ByteLengthQueuingStrategy({ highWaterMark: 10 });
        out.push(count.highWaterMark, count.size("x"),
          byteLen.highWaterMark,
          byteLen.size(new Uint8Array(4)));
        try { new WritableStreamDefaultController(); out.push("no-throw"); }
        catch (e) { out.push(e.name + ":" + e.message); }
        return out.join("|");
        "##,
    ),
    (
        "websocket-ctor-validation",
        r##"
        var out = [WebSocket.CONNECTING, WebSocket.OPEN,
          WebSocket.CLOSING, WebSocket.CLOSED];
        var ws = new WebSocket("wss://example.com/echo", ["chat", "super"]);
        out.push(ws.readyState, ws.url, ws.binaryType,
          ws.bufferedAmount, JSON.stringify(ws.protocol),
          JSON.stringify(ws.extensions),
          ws instanceof WebSocket, ws instanceof EventTarget,
          typeof ws.onopen, ws.onopen);
        try { ws.send("early"); out.push("no-throw"); }
        catch (e) { out.push(e.name + ":" + e.message); }
        ws.binaryType = "blob";
        out.push(ws.binaryType);
        ws.binaryType = "bogus";
        out.push(ws.binaryType);
        ws.close();
        out.push(ws.readyState);
        try { new WebSocket("https://example.com/"); out.push("no-throw"); }
        catch (e) { out.push(e.name + ":" + e.message); }
        try { new WebSocket("ws://example.com/", ["a", "a"]); out.push("no-throw"); }
        catch (e) { out.push(e.name + ":" + e.message); }
        try { new WebSocket("::bad"); out.push("no-throw"); }
        catch (e) { out.push(e.name + ":" + e.message); }
        return out.join("|");
        "##,
    ),
    (
        "eventsource-ctor-validation",
        r##"
        var out = [EventSource.CONNECTING, EventSource.OPEN,
          EventSource.CLOSED];
        var es = new EventSource("/events", { withCredentials: true });
        out.push(es.readyState, es.url, es.withCredentials,
          es instanceof EventSource, es instanceof EventTarget,
          es.onmessage);
        es.close();
        out.push(es.readyState);
        es.close();
        out.push(es.readyState);
        try { new EventSource("ws://example.com/"); out.push("no-throw"); }
        catch (e) { out.push(e.name + ":" + e.message); }
        try { new EventSource("/events", 42); out.push("no-throw"); }
        catch (e) { out.push(e.name + ":" + e.message); }
        return out.join("|");
        "##,
    ),
    (
        "permissions-query-throws",
        r##"
        var out = [];
        try { navigator.permissions.query(42); out.push("no-throw"); }
        catch (e) { out.push(e.name + ":" + e.message); }
        try { navigator.permissions.query({}); out.push("no-throw"); }
        catch (e) { out.push(e.name + ":" + e.message); }
        try { navigator.permissions.query({ name: "bogus" }); out.push("no-throw"); }
        catch (e) { out.push(e.name + ":" + e.message); }
        return out.join("|");
        "##,
    ),
];

const DOM_STAGE_L_ASYNC: &[(&str, &str)] = &[
    (
        "blob-async-reads",
        r##"
        var b = new Blob(["hello"], { type: "text/plain" });
        b.text().then(function (t) { out.push("text:" + t); });
        b.arrayBuffer().then(function (buf) {
          out.push("buffer:" + buf.byteLength + ":" +
            (buf instanceof ArrayBuffer) + ":" +
            Array.from(new Uint8Array(buf)).join("-"));
        });
        b.bytes().then(function (bytes) {
          out.push("bytes:" + Array.from(bytes).join("-") +
            ":" + (bytes instanceof Uint8Array));
        });
        var reader = b.stream().getReader();
        reader.read().then(function (r) {
          out.push("stream:" + r.done + ":" +
            Array.from(r.value).join("-"));
          return reader.read();
        }).then(function (r) {
          out.push("stream-end:" + r.done);
        });
        "##,
    ),
    (
        "filereader-reads",
        r##"
        var f = new File(["hello"], "h.txt", { type: "text/plain" });
        var r1 = new FileReader();
        out.push("state:" + r1.readyState + ":" + r1.result);
        r1.onloadstart = function () { out.push("loadstart:" + r1.readyState); };
        r1.onload = function () { out.push("load:" + r1.result + ":" + r1.readyState); };
        r1.onloadend = function () { out.push("loadend"); };
        r1.readAsText(f);
        var r2 = new FileReader();
        r2.addEventListener("load", function () {
          out.push("dataurl:" + r2.result);
        });
        r2.readAsDataURL(f);
        var r3 = new FileReader();
        r3.onload = function () {
          out.push("buffer:" + r3.result.byteLength);
        };
        r3.readAsArrayBuffer(f);
        var r4 = new FileReader();
        r4.onload = function () { out.push("binary:" + r4.result); };
        r4.readAsBinaryString(new Blob(["\x00\xff"]));
        out.push("constants:" + FileReader.EMPTY + FileReader.LOADING + FileReader.DONE);
        "##,
    ),
    (
        "filereader-abort-busy",
        r##"
        var r = new FileReader();
        r.onabort = function () { out.push("abort:" + r.readyState + ":" + r.result); };
        r.onload = function () { out.push("load"); };
        r.onloadend = function () { out.push("loadend"); };
        r.readAsText(new Blob(["x"]));
        try { r.readAsText(new Blob(["y"])); out.push("no-throw"); }
        catch (e) { out.push("busy:" + e.name + ":" + e.message); }
        r.abort();
        var idle = new FileReader();
        idle.abort();
        out.push("idle:" + idle.readyState);
        "##,
    ),
    (
        "streams-readable-source",
        r##"
        var pulls = 0;
        var rs = new ReadableStream({
          start: function (c) { out.push("start:" + c.desiredSize); },
          pull: function (c) {
            pulls++;
            if (pulls <= 2) c.enqueue("chunk" + pulls);
            else c.close();
          },
          cancel: function (reason) { out.push("cancel:" + reason); }
        });
        var reader = rs.getReader();
        reader.read().then(function (r) {
          out.push("read1:" + r.value + ":" + r.done);
          return reader.read();
        }).then(function (r) {
          out.push("read2:" + r.value);
          return reader.read();
        }).then(function (r) {
          out.push("read3:" + r.done + ":" + r.value);
          return reader.closed;
        }).then(function () { out.push("closed"); });
        var rs2 = new ReadableStream({
          pull: function () {},
          cancel: function (reason) { out.push("cancel2:" + reason); }
        });
        rs2.cancel("bye").then(function () { out.push("cancelled"); });
        "##,
    ),
    (
        "streams-tee",
        r##"
        var rs = ReadableStream.from(["a", "b", "c"]);
        var branches = rs.tee();
        function drain(stream, label) {
          var reader = stream.getReader();
          function step() {
            return reader.read().then(function (r) {
              if (r.done) { out.push(label + ":done"); return; }
              out.push(label + ":" + r.value);
              return step();
            });
          }
          return step();
        }
        drain(branches[0], "left").then(function () {
          return drain(branches[1], "right");
        }).then(function () { out.push("tee-done"); });
        "##,
    ),
    (
        "streams-pipe-transform",
        r##"
        var seen = [];
        var upper = new TransformStream({
          transform: function (chunk, c) {
            c.enqueue(chunk.toUpperCase());
          },
          flush: function (c) { c.enqueue("!"); }
        });
        var source = ReadableStream.from(["a", "b"]);
        var piped = source.pipeThrough(upper);
        function pipeStep(reader) {
          return reader.read().then(function (r) {
            if (r.done) { out.push("pipe-done"); return; }
            out.push("pipe:" + r.value);
            return pipeStep(reader);
          });
        }
        pipeStep(piped.getReader());
        "##,
    ),
    (
        "streams-writable",
        r##"
        var written = [];
        var ws = new WritableStream({
          start: function () { out.push("sink-start"); },
          write: function (chunk) { written.push(chunk); },
          close: function () { out.push("sink-close"); }
        });
        var writer = ws.getWriter();
        writer.ready.then(function () { out.push("ready"); });
        writer.write("one").then(function () {
          out.push("wrote1:" + writer.desiredSize);
          return writer.write("two");
        }).then(function () {
          return writer.close();
        }).then(function () {
          out.push("closed:" + written.join("-"));
          return writer.closed;
        }).then(function () { out.push("writer-closed"); });
        var ws2 = new WritableStream({
          abort: function (reason) { out.push("sink-abort:" + reason); }
        });
        var writer2 = ws2.getWriter();
        writer2.abort("nope").then(function () {
          out.push("aborted");
        });
        writer2.closed.then(function () {
          out.push("closed-ok");
        }, function (e) {
          out.push("closed-rejected:" + e);
        });
        "##,
    ),
    (
        "streams-errors",
        r##"
        var rs = new ReadableStream({
          start: function (c) { c.error(new Error("boom")); }
        });
        var reader = rs.getReader();
        reader.read().then(function () {
          out.push("read-ok");
        }, function (e) {
          out.push("read-error:" + e.message);
        });
        reader.closed.then(function () {
          out.push("closed-ok");
        }, function (e) {
          out.push("closed-error:" + e.message);
        });
        var rs2 = new ReadableStream({
          pull: function () { throw new Error("pullfail"); }
        });
        rs2.getReader().read().then(function () {
          out.push("pull-ok");
        }, function (e) {
          out.push("pull-error:" + e.message);
        });
        var ws = new WritableStream({
          write: function () { throw new Error("sinkfail"); }
        });
        ws.getWriter().write("x").then(function () {
          out.push("write-ok");
        }, function (e) {
          out.push("write-error:" + e.message);
        });
        "##,
    ),
    (
        "fetch-body-stream",
        r##"
        fetch("https://example.com/text").then(function (res) {
          out.push("status:" + res.status);
          out.push("is-stream:" + (res.body instanceof ReadableStream));
          out.push("locked-before:" + res.body.locked);
          var reader = res.body.getReader();
          out.push("locked-after:" + res.body.locked);
          function step() {
            return reader.read().then(function (r) {
              if (r.done) { out.push("body-done"); return; }
              out.push("chunk:" + r.value.byteLength + ":" +
                (r.value instanceof Uint8Array) + ":" +
                new TextDecoder().decode(r.value));
              return step();
            });
          }
          return step();
        }).then(function () {
          return fetch("https://example.com/text");
        }).then(function (res) {
          return res.arrayBuffer();
        }).then(function (buf) {
          out.push("arrayBuffer:" + buf.byteLength + ":" +
            (buf instanceof ArrayBuffer));
          return fetch("https://example.com/text");
        }).then(function (res) {
          return res.blob();
        }).then(function (blob) {
          out.push("blob:" + blob.size + ":" + blob.type + ":" +
            (blob instanceof Blob));
        });
        "##,
    ),
    (
        "websocket-echo",
        r##"
        var ws = new WebSocket("wss://example.com/echo", "chat");
        ws.onopen = function (e) {
          out.push("open:" + ws.readyState + ":" + ws.protocol +
            ":" + e.type + ":" + (e.target === ws));
          ws.send("ping");
          ws.send(new Uint8Array([1, 2, 3]));
        };
        ws.addEventListener("message", function (e) {
          if (typeof e.data === "string") {
            out.push("msg:" + e.data);
            if (e.data === "ping") return;
          } else {
            out.push("binary:" + Array.from(e.data).join("-") +
              ":" + (e.data instanceof Uint8Array));
            ws.close(1000, "done");
          }
        });
        ws.onclose = function (e) {
          out.push("close:" + e.code + ":" + e.reason + ":" +
            e.wasClean + ":" + ws.readyState);
          ws.send("late");
          out.push("after-close-send-ok");
        };
        ws.onerror = function () { out.push("error"); };
        "##,
    ),
    (
        "websocket-fail-and-server-close",
        r##"
        var bad = new WebSocket("wss://example.com/fail");
        bad.onerror = function (e) {
          out.push("error:" + e.message + ":" + bad.readyState);
        };
        bad.onclose = function (e) {
          out.push("close:" + e.code + ":" +
            JSON.stringify(e.reason) + ":" + e.wasClean);
        };
        var srv = new WebSocket("wss://example.com/server-close");
        srv.onopen = function () { out.push("srv-open"); };
        srv.onmessage = function (e) { out.push("srv-msg:" + e.data); };
        srv.onclose = function (e) {
          out.push("srv-close:" + e.code + ":" + e.reason +
            ":" + e.wasClean + ":" + srv.readyState);
        };
        "##,
    ),
    (
        "websocket-binary-blob-type",
        r##"
        var ws = new WebSocket("wss://example.com/echo");
        ws.binaryType = "blob";
        ws.onopen = function () {
          ws.send(new ArrayBuffer(2));
        };
        ws.onmessage = function (e) {
          if (e.data === "welcome") { out.push("welcome"); return; }
          out.push("blob-data:" + e.data.size + ":" +
            JSON.stringify(e.data.type) + ":" +
            (e.data instanceof Blob));
          ws.close();
        };
        ws.onclose = function (e) {
          out.push("close:" + e.code + ":" + e.wasClean);
        };
        "##,
    ),
    (
        "eventsource-messages-reconnect",
        r##"
        var es = new EventSource("/events");
        es.onopen = function () {
          out.push("open:" + es.readyState);
        };
        es.onmessage = function (e) {
          out.push("msg:" + e.data + ":id=" +
            JSON.stringify(e.lastEventId) + ":origin=" + e.origin);
          if (e.data === "reconnected") {
            es.close();
            out.push("closed:" + es.readyState);
          }
        };
        es.addEventListener("ping", function (e) {
          out.push("ping:" + e.data + ":" + e.type);
        });
        es.onerror = function (e) {
          out.push("error:" + e.message + ":" + es.readyState);
        };
        "##,
    ),
    (
        "eventsource-bad-status",
        r##"
        var es = new EventSource("/events-bad",
          { withCredentials: true });
        out.push("creds:" + es.withCredentials + ":" + es.url);
        es.onopen = function () { out.push("open"); };
        es.onmessage = function (e) { out.push("msg:" + e.data); };
        es.onerror = function (e) {
          out.push("error:" + e.message + ":" + es.readyState);
          es.close();
          out.push("closed:" + es.readyState);
        };
        "##,
    ),
    (
        "postmessage-self",
        r##"
        window.addEventListener("message", function (e) {
          out.push("msg:" + JSON.stringify(e.data) + ":" +
            e.origin + ":" + (e.source === window));
        });
        window.onmessage = function (e) {
          out.push("onmessage:" + e.data.n);
        };
        window.postMessage({ n: 1 }, "*");
        window.postMessage({ n: 2 }, "https://wrong.example");
        window.postMessage({ n: 3 }, "https://example.com");
        out.push("sync");
        "##,
    ),
    (
        "text-streams",
        r##"
        var enc = new TextEncoderStream();
        out.push("enc-encoding:" + enc.encoding);
        var dec = new TextDecoderStream("utf-8");
        out.push("dec:" + dec.encoding + ":" + dec.fatal +
          ":" + dec.ignoreBOM);
        ReadableStream.from(["hé", "llo"])
          .pipeThrough(enc)
          .pipeThrough(dec)
          .pipeTo(new WritableStream({
            write: function (chunk) { out.push("text:" + chunk); },
            close: function () { out.push("text-done"); }
          }));
        var split = new TextDecoder("utf-8");
        var bytes = new TextEncoder().encode("héllo");
        out.push("split1:" + JSON.stringify(
          split.decode(bytes.subarray(0, 2), { stream: true })));
        out.push("split2:" + split.decode(bytes.subarray(2)));
        "##,
    ),
    (
        "canvas-toblob",
        r##"
        var canvas = document.getElementById("cv");
        var ctx = canvas.getContext("2d");
        ctx.fillStyle = "#ff0000";
        ctx.fillRect(0, 0, 4, 3);
        canvas.toBlob(function (blob) {
          out.push("blob:" + (blob instanceof Blob) + ":" +
            blob.type + ":" + (blob.size > 0));
          blob.arrayBuffer().then(function (buf) {
            var head = Array.from(new Uint8Array(buf).subarray(0, 4));
            out.push("png-head:" + head.join("-"));
          });
        });
        out.push("sync");
        "##,
    ),
    (
        "permissions-storage-clipboard",
        r##"
        navigator.permissions.query({ name: "geolocation" })
          .then(function (status) {
            out.push("perm:" + status.state + ":" + status.onchange);
          });
        navigator.storage.persisted().then(function (v) {
          out.push("persisted-before:" + v);
          return navigator.storage.persist();
        }).then(function (v) {
          out.push("persist:" + v);
          return navigator.storage.persisted();
        }).then(function (v) {
          out.push("persisted-after:" + v);
          return navigator.permissions.query(
            { name: "persistent-storage" });
        }).then(function (status) {
          out.push("perm-storage:" + status.state);
          return navigator.storage.estimate();
        }).then(function (est) {
          out.push("estimate:" + est.usage + ":" + est.quota);
        });
        navigator.clipboard.readText().then(function () {
          out.push("clip-ok");
        }, function (e) {
          out.push("clip:" + e.name + ":" + e.message);
        });
        navigator.mediaDevices.getUserMedia({ video: true })
          .then(function () {
            out.push("gum-ok");
          }, function (e) {
            out.push("gum:" + e.name + ":" + e.message);
          });
        navigator.geolocation.getCurrentPosition(
          function () { out.push("geo-ok"); },
          function (e) {
            out.push("geo:" + e.code + ":" + e.name + ":" +
              e.message);
          });
        navigator.share({ title: "x" }).then(function () {
          out.push("share-ok");
        }, function (e) {
          out.push("share:" + e.name + ":" + e.message);
        });
        "##,
    ),
    (
        "print-events",
        r##"
        window.addEventListener("beforeprint", function () {
          out.push("beforeprint");
        });
        window.addEventListener("afterprint", function () {
          out.push("afterprint");
        });
        window.print();
        out.push("after-print-call");
        document.exitFullscreen().then(function () {
          out.push("exit-fullscreen");
        });
        document.exitPictureInPicture().then(function () {
          out.push("exit-pip");
        });
        "##,
    ),
];

#[test]
fn dom_stage_l_sync_differential() {
    let (_guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, DOM_STAGE_L_SYNC, false);
    assert!(
        mismatches.is_empty(),
        "stage L sync differential: {}/{} matched; mismatches: {mismatches:#?}",
        DOM_STAGE_L_SYNC.len() - mismatches.len(),
        DOM_STAGE_L_SYNC.len()
    );
}

#[test]
fn dom_stage_l_async_differential() {
    let (_guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, DOM_STAGE_L_ASYNC, true);
    assert!(
        mismatches.is_empty(),
        "stage L async differential: {}/{} matched; mismatches: {mismatches:#?}",
        DOM_STAGE_L_ASYNC.len() - mismatches.len(),
        DOM_STAGE_L_ASYNC.len()
    );
}

/// Tok-only spec surface QuickJS lacks (pinned, not
/// differential): alert/confirm/prompt stubs, WebSocket
/// send(Blob), fetch/Response Blob bodies, queuing-strategy
/// desiredSize/ready backpressure, URL.toJSON.
#[test]
fn dom_stage_l_tok_only() {
    let (_guard, mut realm) = realm();
    realm.set_dom_host(Box::new(diff_host()));
    let fetch_log = std::sync::Arc::new(Mutex::new(Vec::new()));
    let mut fetch = MockFetchBackend::new();
    fetch.log = std::sync::Arc::clone(&fetch_log);
    realm.set_fetch_backend(std::sync::Arc::new(fetch));
    let ws_log = std::sync::Arc::new(Mutex::new(Vec::new()));
    let mut ws = MockWsBackend::new();
    ws.log = std::sync::Arc::clone(&ws_log);
    realm.set_websocket_backend(std::sync::Arc::new(ws));
    realm.set_virtual_clock(true);
    let _ = realm.eval(
        EvalKind::Classic,
        &diff_async_wrap(
            r##"
            out.push("alert:" + alert("hi") + ":" + confirm("?") +
              ":" + prompt("?"));
            out.push("blob-parts:" +
              new Blob([71, null]).size + ":" +
              (new File(["x"], "x.txt") instanceof File));
            var u = new URL("https://example.com/x?y=1");
            out.push("toJSON:" + u.toJSON() + ":" +
              JSON.stringify(u));
            var socket = new WebSocket("wss://example.com/echo");
            socket.onopen = function () {
              socket.send(new Blob(["blobby"]));
            };
            socket.onmessage = function (e) {
              var text = typeof e.data === "string" ? e.data
                : new TextDecoder().decode(e.data);
              out.push("ws-msg:" + text);
              if (text === "blobby") socket.close();
            };
            socket.onclose = function () { out.push("ws-closed"); };
            fetch("https://example.com/text", {
              method: "POST",
              body: new Blob(["posted"], { type: "text/plain" })
            }).then(function (res) { return res.text(); })
              .then(function (t) { out.push("fetch:" + t); });
            var res = new Response(new Blob(["resp"]));
            res.text().then(function (t) {
              out.push("response-blob:" + t);
            });
            var collected = [];
            ReadableStream.from([1, 2]).pipeTo(new WritableStream({
              write: function (chunk) { collected.push(chunk); },
              close: function () {
                out.push("sink-close:" + collected.join("-"));
              }
            })).then(function () { out.push("pipeTo-done"); });
            var release;
            var gate = new Promise(function (res2) {
              release = res2;
            });
            var stream = new WritableStream({
              write: function () { return gate; }
            }, new CountQueuingStrategy({ highWaterMark: 1 }));
            var writer = stream.getWriter();
            writer.write("a");
            out.push("desired-full:" + writer.desiredSize);
            var readyFired = false;
            writer.ready.then(function () {
              readyFired = true;
              out.push("ready-after-release");
            });
            release();
            setTimeout(function () {
              out.push("ready-fired:" + readyFired + ":" +
                writer.desiredSize);
            }, 0);
            "##,
        ),
        "tok-only.js",
    );
    let _ = realm.script_task_checkpoint();
    realm.run_until_idle().expect("idle");
    let value = realm
        .eval_expr("__diffOut.join('|')")
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    assert_eq!(
        value,
        JsValue::String(
            "alert:undefined:false:null|blob-parts:6:true|\
             toJSON:https://example.com/x?y=1:\"https://example.com/x?y=1\"|\
             desired-full:0|response-blob:resp|\
             ready-after-release|sink-close:1-2|pipeTo-done|\
             fetch:hello world|ws-msg:welcome|ws-msg:blobby|\
             ws-closed|ready-fired:true:1"
                .to_string()
        )
    );
    let fetch_log = fetch_log.lock().unwrap().clone();
    assert!(
        fetch_log.iter().any(|line| line.contains("body=posted")),
        "fetch Blob body reached backend: {fetch_log:?}"
    );
    let ws_log = ws_log.lock().unwrap().clone();
    assert!(
        ws_log
            .iter()
            .any(|line| line.contains("binary=true blobby")),
        "ws Blob send reached backend: {ws_log:?}"
    );
    realm.set_virtual_clock(false);
    realm.reset_timers();
    let _ = realm.eval_expr("__plutoResetStageL()");
    realm.clear_fetch_backend();
    realm.clear_websocket_backend();
    realm.clear_dom_host();
}
