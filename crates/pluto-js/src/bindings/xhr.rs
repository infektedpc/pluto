//! `XMLHttpRequest` (Record 101).
//!
//! The most-called missing API in the real-script audit (14 uses
//! across jQuery 1.9.1 / Microsoft / Google bytes — jQuery's
//! `$.ajax` is XHR, not `fetch`). It rides the same
//! [`FetchBackend`] stream channel `fetch()` uses
//! (`start_stream_fetch` → `FetchStreamEvent`s drained by `TabJs`),
//! so no new network path exists: `open` / `send` issue a
//! [`FetchRequest`], and [`resolve_xhr_stream_event`] — called
//! from [`fetch::resolve_stream_event`] after the `EventSource`
//! check, like the SSE router — drives the readyState machine
//! (OPENED → HEADERS_RECEIVED → LOADING → DONE) and fires the
//! progress events.
//!
//! Honest limits, documented where they bite:
//! * Synchronous XHR (`open(..., false)`) throws
//!   `InvalidAccessError`: the loop cannot block on a network
//!   round-trip, and no page in the sampled bytes uses it.
//! * `responseType` accepts the full enum; `"document"` and
//!   `responseXML` parse through the shared xml_family.js
//!   hook (round R2) by final MIME type.
//! * `upload` is a real `XMLHttpRequestUpload` EventTarget;
//!   upload progress fires loadstart/progress/load/loadend at
//!   send time (the backend uploads in one write).
//! * `send()` bodies go through fetch's `extract_body`:
//!   strings, FormData (multipart), URLSearchParams, Blob/File,
//!   ArrayBuffer and views; GET/HEAD bodies are ignored.
//! * `timeout` rides the loop's timer wheel: a stale timer (a
//!   request that finished first) is cancelled on completion, so
//!   `run_until_idle` never sleeps on a dead timeout.
//! * There is no `ProgressEvent` class in Pluto yet: progress
//!   events are plain `Event`s with `loaded` / `total` props.
//! * `abort()` while loading resets readyState to UNSENT (0) and
//!   fires `readystatechange` + `abort` + `loadend` (Chrome
//!   behaviour); `abort()` when nothing is in flight is a no-op.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use base64::Engine as _;
use rquickjs::function::{Opt, This};
use rquickjs::object::Accessor;
use rquickjs::{Coerced, Ctx, Function, Object, Value};

use crate::bindings::dom::resolve_url;
use crate::bindings::events::{
    dispatch_to_target, install_event_handler_property, mint_standalone_target,
};
use crate::bindings::fetch::{
    BODY_BUFFER_CAP, FetchRequest, FetchStreamEvent, check_fetch_allowed, report_resource_entry,
};
use crate::bindings::{
    BindingState, js, js_null, map_delete, map_get, map_set, registry, registry_map, throw_dom,
    throw_type_error,
};
use crate::event_loop::LoopState;
use pluto_ipc::{CredentialsMode, RequestMode};

/// Ready-state values (WebIDL constants, also on the constructor).
pub const XHR_UNSENT: u8 = 0;
pub const XHR_OPENED: u8 = 1;
pub const XHR_HEADERS_RECEIVED: u8 = 2;
pub const XHR_LOADING: u8 = 3;
pub const XHR_DONE: u8 = 4;

/// `Symbol.for("pluto.xmlHttpRequest")` — the XHR id on an instance.
pub const XHR_SYMBOL: &str = "pluto.xmlHttpRequest";

/// One `XMLHttpRequest`'s Rust-side state. The JS object holds
/// only the id, like `Response` / `WebSocket`.
#[derive(Debug, Clone)]
pub struct XhrState {
    /// Ready state (0–4).
    pub ready_state: u8,
    /// Upper-cased method, set by `open()`.
    pub method: String,
    /// Resolved absolute URL, set by `open()`.
    pub url: String,
    /// Request headers, in set order (duplicates combined with
    /// `", "` at set time).
    pub request_headers: Vec<(String, String)>,
    /// Response status (0 before headers).
    pub status: u16,
    /// Response reason phrase ("" before headers).
    pub status_text: String,
    /// Response headers, in received order.
    pub response_headers: Vec<(String, String)>,
    /// Accumulated response body bytes.
    pub response_body: Vec<u8>,
    /// `""` / `"text"` / `"json"` (see the module docs).
    pub response_type: String,
    /// Timeout in ms (0 = none).
    pub timeout_ms: u32,
    /// `withCredentials` flag.
    pub with_credentials: bool,
    /// A `send()` is in flight (also the loop's pending-work
    /// signal — see `TabJs::has_pending_work`).
    pub send_flag: bool,
    /// Final response URL ("" until `send()`).
    pub response_url: String,
    /// Timer-wheel id for the timeout, if one is scheduled.
    pub timeout_timer_id: Option<u64>,
    /// Standalone `EventTarget` id (for dispatch).
    pub target_id: u64,
    /// In-flight stream-fetch id, if any.
    pub fetch_id: Option<u64>,
    /// `overrideMimeType` value, if set.
    pub mime_override: Option<String>,
    /// Standalone target id of the upload object.
    pub upload_target_id: u64,
    /// The document response has been parsed (cached in the
    /// `xhrXmlDocs` registry map; reset by `open()`).
    pub xml_doc_parsed: bool,
}

/// The XHR id on an instance object, if it is one.
fn xhr_id_of<'js>(ctx: &Ctx<'js>, obj: &Object<'js>) -> Option<u64> {
    let sym = rquickjs::Symbol::new_global(ctx.clone(), XHR_SYMBOL).ok()?;
    let value: Value = obj.get(sym.as_atom()).ok()?;
    value.as_number().map(|n| n as u64)
}

/// The parsed document response (round R2): final MIME
/// type decides — XML MIME parses as XML, text/html only
/// when responseType is "document", anything else null.
/// Parsed once via xml_family.js's `__plutoXmlParseForXhr`
/// hook and cached in the registry (identity stable).
fn xhr_xml_document<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    id: u64,
) -> rquickjs::Result<Value<'js>> {
    let docs = registry_map(ctx, "xhrXmlDocs")?;
    let (ready, response_type, body, mime, parsed) = match bindings.borrow().xhr_states.get(&id) {
        Some(st) => (
            st.ready_state,
            st.response_type.clone(),
            st.response_body.clone(),
            st.mime_override.clone().or_else(|| {
                st.response_headers
                    .iter()
                    .find(|(n, _)| n.eq_ignore_ascii_case("content-type"))
                    .map(|(_, v)| v.clone())
            }),
            st.xml_doc_parsed,
        ),
        None => return Ok(js_null(ctx)),
    };
    if ready != XHR_DONE || !(response_type.is_empty() || response_type == "document") {
        return Ok(js_null(ctx));
    }
    if parsed {
        let cached = map_get(ctx, &docs, id)?;
        return Ok(if cached.is_undefined() {
            js_null(ctx)
        } else {
            cached
        });
    }
    let mime = mime.unwrap_or_default();
    let essence = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let doc = if essence == "text/html" && response_type != "document" {
        js_null(ctx)
    } else {
        let parse: Value = ctx.globals().get("__plutoXmlParseForXhr")?;
        match parse.as_function() {
            Some(parse) => {
                parse.call::<_, Value>((String::from_utf8_lossy(&body).into_owned(), mime))?
            }
            None => js_null(ctx),
        }
    };
    if let Some(st) = bindings.borrow_mut().xhr_states.get_mut(&id) {
        st.xml_doc_parsed = true;
    }
    map_set(ctx, &docs, id, doc.clone())?;
    Ok(doc)
}

/// Fire one event on the XHR's standalone target. `loaded` /
/// `total` ride as plain props on the `Event` (no `ProgressEvent`
/// class in Pluto yet); `None` for non-progress events.
fn fire_event<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    target_id: u64,
    type_name: &str,
    loaded: Option<u64>,
    total: Option<u64>,
) -> rquickjs::Result<()> {
    let event_obj: Object = ctx.eval(format!("new Event('{type_name}', {{}})"))?;
    if let (Some(l), Some(t)) = (loaded, total) {
        event_obj.set("loaded", l as f64)?;
        event_obj.set("total", t as f64)?;
        event_obj.set("lengthComputable", t > 0)?;
    }
    dispatch_to_target(ctx, bindings, target_id, &event_obj, type_name)?;
    Ok(())
}

/// Cancel the timeout timer for `xhr_id`, if one is scheduled
/// (wheel entry + registry callback). Best effort: a fired timer
/// is already gone, and the timeout callback itself is a no-op
/// once `send_flag` is clear.
fn cancel_xhr_timer<'js>(ctx: &Ctx<'js>, bindings: &Rc<RefCell<BindingState>>, xhr_id: u64) {
    let timer_id = bindings
        .borrow_mut()
        .xhr_states
        .get_mut(&xhr_id)
        .and_then(|st| st.timeout_timer_id.take());
    if let Some(tid) = timer_id {
        if let Some(loop_state) = bindings.borrow().loop_state.clone() {
            loop_state.borrow_mut().cancel_timer(tid);
        }
        if let Ok(timers) = registry_map(ctx, "timers") {
            map_delete(ctx, &timers, tid);
        }
    }
}

/// Terminate an in-flight request WITHOUT firing progress events
/// (the `open()` path): cancel the backend fetch + the timeout
/// timer, clear the send flag and the fetch routing.
fn terminate_fetch<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    xhr_id: u64,
) -> rquickjs::Result<()> {
    let fetch_id = {
        let mut s = bindings.borrow_mut();
        let Some(st) = s.xhr_states.get_mut(&xhr_id) else {
            return Ok(());
        };
        st.send_flag = false;
        st.fetch_id.take()
    };
    if let Some(fid) = fetch_id {
        bindings.borrow_mut().xhr_fetches.remove(&fid);
        if let Some(backend) = bindings.borrow().fetch_backend.clone() {
            backend.cancel_fetch(fid);
        }
    }
    cancel_xhr_timer(ctx, bindings, xhr_id);
    Ok(())
}

/// Finish a request that failed before any network event (no
/// backend, or the realm-side gate refused it): readyState DONE +
/// `readystatechange` + `error` + `loadend`, status 0.
fn fail_xhr<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    xhr_id: u64,
) -> rquickjs::Result<()> {
    let Some(target_id) = bindings
        .borrow()
        .xhr_states
        .get(&xhr_id)
        .map(|st| st.target_id)
    else {
        return Ok(());
    };
    {
        let mut s = bindings.borrow_mut();
        if let Some(st) = s.xhr_states.get_mut(&xhr_id) {
            st.send_flag = false;
            st.ready_state = XHR_DONE;
        }
    }
    fire_event(ctx, bindings, target_id, "readystatechange", None, None)?;
    fire_event(ctx, bindings, target_id, "error", None, None)?;
    fire_event(ctx, bindings, target_id, "loadend", None, None)
}

/// The timeout callback (fired from the loop's timer wheel): if
/// the request is still in flight, terminate it and fire
/// `readystatechange` + `timeout` + `loadend` at DONE. A stale
/// firing (request already finished) is a no-op.
fn fire_xhr_timeout<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    xhr_id: u64,
) -> rquickjs::Result<()> {
    let Some((target_id, in_flight)) = bindings
        .borrow()
        .xhr_states
        .get(&xhr_id)
        .map(|st| (st.target_id, st.send_flag))
    else {
        return Ok(());
    };
    if !in_flight {
        return Ok(());
    }
    terminate_fetch(ctx, bindings, xhr_id)?;
    {
        let mut s = bindings.borrow_mut();
        if let Some(st) = s.xhr_states.get_mut(&xhr_id) {
            st.ready_state = XHR_DONE;
        }
    }
    fire_event(ctx, bindings, target_id, "readystatechange", None, None)?;
    fire_event(ctx, bindings, target_id, "timeout", None, None)?;
    fire_event(ctx, bindings, target_id, "loadend", None, None)
}

/// RFC 7230 token characters (method / header-name validation).
fn is_valid_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

/// A header value is visible ASCII / obs-text / HTAB (fetch §3.2).
fn is_valid_header_value(s: &str) -> bool {
    s.bytes()
        .all(|b| b == b'\t' || (0x20..=0x7e).contains(&b) || b >= 0x80)
}

/// Forbidden request-header names (fetch §3.1): silently ignored
/// at set time, never thrown — plus the `Proxy-*` / `Sec-*`
/// prefixes.
fn is_forbidden_header_name(name: &str) -> bool {
    const FORBIDDEN: &[&str] = &[
        "accept-charset",
        "accept-encoding",
        "access-control-request-headers",
        "access-control-request-method",
        "connection",
        "content-length",
        "cookie",
        "cookie2",
        "date",
        "dnt",
        "expect",
        "host",
        "keep-alive",
        "origin",
        "referer",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
        "via",
    ];
    let lower = name.to_ascii_lowercase();
    FORBIDDEN.contains(&lower.as_str()) || lower.starts_with("proxy-") || lower.starts_with("sec-")
}

/// Total response size for progress events: the `Content-Length`
/// header, or 0 when absent / unparseable.
fn content_length(headers: &[(String, String)]) -> u64 {
    headers
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.trim().parse::<u64>().ok())
        .unwrap_or(0)
}

/// Convert a `send()` body via fetch's shared extractor
/// (multipart FormData, Blob bytes, views, ...). `null` /
/// absent -> no body. A Document body is a TypeError until R2.
fn body_to_bytes<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    body: Option<Value<'js>>,
) -> rquickjs::Result<(Option<Vec<u8>>, Option<String>)> {
    let Some(value) = body else {
        return Ok((None, None));
    };
    if value.is_null() || value.is_undefined() {
        return Ok((None, None));
    }
    if value.is_object() {
        let ok: bool = ctx
            .eval(
                "(function (v) { return v instanceof FormData || \
                   v instanceof URLSearchParams || v instanceof Blob || \
                   v instanceof ArrayBuffer || ArrayBuffer.isView(v); })",
            )
            .and_then(|f: rquickjs::Function<'_>| f.call((value.clone(),)))
            .unwrap_or(false);
        if !ok {
            return Err(crate::bindings::throw_type_error(
                ctx,
                "send: body must be a string, FormData, URLSearchParams, Blob, or BufferSource",
            ));
        }
    }
    let (bytes, ct) = crate::bindings::fetch::extract_body(ctx, bindings, &value)?;
    Ok((Some(bytes), ct))
}

/// Install `XMLHttpRequest` on the global object: the prototype
/// (an `EventTarget` chain, like `WebSocket`) + the constructor
/// (a real JS function over a registry factory — a Rust
/// `Function::new` closure is not constructible with `new`).
pub fn install_xhr<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<LoopState>>,
    bindings: &Rc<RefCell<BindingState>>,
    stream_tx: mpsc::Sender<FetchStreamEvent>,
) -> Result<(), String> {
    bindings.borrow_mut().loop_state = Some(Rc::clone(state));
    install_xhr_prototype(ctx, bindings, stream_tx.clone(), Rc::clone(state))?;
    let globals = ctx.globals();
    let b = Rc::clone(bindings);
    let factory = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>| -> rquickjs::Result<Value<'js>> { xhr_new(&ctx, &b) },
    )
    .map_err(|e| format!("XMLHttpRequest factory: {e}"))?;
    let reg = registry(ctx).map_err(|e| format!("install XMLHttpRequest factory: {e}"))?;
    reg.set("xhrFactory", factory)
        .map_err(|e| format!("install XMLHttpRequest factory: {e}"))?;
    ctx.eval::<(), _>(
        "globalThis.XMLHttpRequest = function XMLHttpRequest() { \
           if (!(this instanceof XMLHttpRequest)) throw new TypeError('XMLHttpRequest constructor requires new'); \
           return globalThis[Symbol.for('pluto.registry')].xhrFactory(); \
         };",
    )
    .map_err(|e| format!("install XMLHttpRequest: {e}"))?;
    let ctor: Object = globals.get("XMLHttpRequest").map_err(|e| e.to_string())?;
    ctor.set(
        "prototype",
        registry_map(ctx, "prototypes")
            .map_err(|e| e.to_string())?
            .get::<_, Object>("xmlHttpRequest")
            .map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("XMLHttpRequest.prototype: {e}"))?;
    for (name, value) in [
        ("UNSENT", XHR_UNSENT),
        ("OPENED", XHR_OPENED),
        ("HEADERS_RECEIVED", XHR_HEADERS_RECEIVED),
        ("LOADING", XHR_LOADING),
        ("DONE", XHR_DONE),
    ] {
        ctor.set(name, value as f64)
            .map_err(|e| format!("XMLHttpRequest.{name}: {e}"))?;
    }
    Ok(())
}

/// Make one `XMLHttpRequest` object: prototype + id symbol +
/// standalone-target registration (so it is an `EventTarget`),
/// then the `on*` handler properties.
fn xhr_new<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
) -> rquickjs::Result<Value<'js>> {
    let id = {
        let mut s = bindings.borrow_mut();
        let id = s.next_xhr_id;
        s.next_xhr_id += 1;
        id
    };
    let protos = registry_map(ctx, "prototypes")?;
    let proto: Object = protos.get("xmlHttpRequest")?;
    let obj = Object::new_proto(ctx.clone(), Some(&proto))?;
    let sym = rquickjs::Symbol::new_global(ctx.clone(), XHR_SYMBOL)?;
    obj.set(sym.as_atom(), id as f64)?;
    let target_id = mint_standalone_target(ctx, bindings, &obj)?;
    let upload_proto: Object = protos.get("xmlHttpRequestUpload")?;
    let upload_obj = Object::new_proto(ctx.clone(), Some(&upload_proto))?;
    let upload_target_id = mint_standalone_target(ctx, bindings, &upload_obj)?;
    for name in [
        "loadstart",
        "progress",
        "abort",
        "error",
        "load",
        "loadend",
        "timeout",
    ] {
        install_event_handler_property(ctx, bindings, &upload_obj, upload_target_id, name)
            .map_err(|e| throw_type_error(ctx, &e))?;
    }
    let uploads = registry_map(ctx, "xhrUploads")?;
    map_set(ctx, &uploads, id, Value::from(upload_obj))?;
    bindings.borrow_mut().xhr_states.insert(
        id,
        XhrState {
            ready_state: XHR_UNSENT,
            method: String::new(),
            url: String::new(),
            request_headers: Vec::new(),
            status: 0,
            status_text: String::new(),
            response_headers: Vec::new(),
            response_body: Vec::new(),
            response_type: String::new(),
            timeout_ms: 0,
            with_credentials: false,
            send_flag: false,
            response_url: String::new(),
            timeout_timer_id: None,
            target_id,
            fetch_id: None,
            mime_override: None,
            upload_target_id,
            xml_doc_parsed: false,
        },
    );
    let xhrs = registry_map(ctx, "xmlHttpRequests")?;
    map_set(ctx, &xhrs, id, Value::from(obj.clone()))?;
    for name in [
        "readystatechange",
        "loadstart",
        "progress",
        "load",
        "loadend",
        "error",
        "abort",
        "timeout",
    ] {
        install_event_handler_property(ctx, bindings, &obj, target_id, name)
            .map_err(|e| throw_type_error(ctx, &e))?;
    }
    Ok(Value::from(obj))
}

/// The prototype: state accessors + `open` / `setRequestHeader` /
/// `send` / `abort` / `getResponseHeader` / `getAllResponseHeaders`.
fn install_xhr_prototype<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    stream_tx: mpsc::Sender<FetchStreamEvent>,
    loop_state: Rc<RefCell<LoopState>>,
) -> Result<(), String> {
    let event_target_proto: Object = registry_map(ctx, "prototypes")
        .map_err(|e| format!("EventTarget proto: {e}"))?
        .get("eventTarget")
        .map_err(|e| format!("EventTarget proto: {e}"))?;
    let proto = Object::new_proto(ctx.clone(), Some(&event_target_proto))
        .map_err(|e| format!("XMLHttpRequest proto: {e}"))?;

    // readyState.
    let b = Rc::clone(bindings);
    proto
        .prop(
            "readyState",
            Accessor::from(
                move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<f64> {
                    Ok(xhr_id_of(&ctx, &this)
                        .and_then(|id| {
                            b.borrow()
                                .xhr_states
                                .get(&id)
                                .map(|st| st.ready_state as f64)
                        })
                        .unwrap_or(XHR_UNSENT as f64))
                },
            )
            .enumerable()
            .configurable(),
        )
        .map_err(|e| format!("XMLHttpRequest.readyState: {e}"))?;

    // status (0 before headers).
    let b = Rc::clone(bindings);
    proto
        .prop(
            "status",
            Accessor::from(
                move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<f64> {
                    Ok(xhr_id_of(&ctx, &this)
                        .and_then(|id| b.borrow().xhr_states.get(&id).map(|st| st.status as f64))
                        .unwrap_or(0.0))
                },
            )
            .enumerable()
            .configurable(),
        )
        .map_err(|e| format!("XMLHttpRequest.status: {e}"))?;

    // statusText ("" before headers).
    let b = Rc::clone(bindings);
    proto
        .prop(
            "statusText",
            Accessor::from(
                move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<String> {
                    Ok(xhr_id_of(&ctx, &this)
                        .and_then(|id| {
                            b.borrow()
                                .xhr_states
                                .get(&id)
                                .map(|st| st.status_text.clone())
                        })
                        .unwrap_or_default())
                },
            )
            .enumerable()
            .configurable(),
        )
        .map_err(|e| format!("XMLHttpRequest.statusText: {e}"))?;

    // responseURL ("" until send()).
    let b = Rc::clone(bindings);
    proto
        .prop(
            "responseURL",
            Accessor::from(
                move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<String> {
                    Ok(xhr_id_of(&ctx, &this)
                        .and_then(|id| {
                            b.borrow()
                                .xhr_states
                                .get(&id)
                                .map(|st| st.response_url.clone())
                        })
                        .unwrap_or_default())
                },
            )
            .enumerable()
            .configurable(),
        )
        .map_err(|e| format!("XMLHttpRequest.responseURL: {e}"))?;

    // responseText: "" unless LOADING / DONE; the body decoded as
    // UTF-8 with replacement (spec: responseText is the body).
    let b = Rc::clone(bindings);
    proto
        .prop(
            "responseText",
            Accessor::from(
                move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<String> {
                    let Some(id) = xhr_id_of(&ctx, &this) else {
                        return Err(throw_type_error(
                            &ctx,
                            "called on a non-XMLHttpRequest object",
                        ));
                    };
                    let s = b.borrow();
                    let Some(st) = s.xhr_states.get(&id) else {
                        return Ok(String::new());
                    };
                    if !(st.response_type.is_empty() || st.response_type == "text") {
                        return Err(throw_dom(
                            &ctx,
                            "InvalidStateError",
                            "responseText is only available for text responses",
                        ));
                    }
                    Ok(
                        if st.ready_state == XHR_LOADING || st.ready_state == XHR_DONE {
                            String::from_utf8_lossy(&st.response_body).into_owned()
                        } else {
                            String::new()
                        },
                    )
                },
            )
            .enumerable()
            .configurable(),
        )
        .map_err(|e| format!("XMLHttpRequest.responseText: {e}"))?;

    // response: responseText for "" / "text"; parsed JSON for
    // "json" (null when empty or unparseable).
    let b = Rc::clone(bindings);
    proto
        .prop(
            "response",
            Accessor::from(
                move |ctx: Ctx<'js>,
                      This(this): This<Object<'js>>|
                      -> rquickjs::Result<Value<'js>> {
                    let Some(id) = xhr_id_of(&ctx, &this) else {
                        return Ok(js_null(&ctx));
                    };
                    let Some((response_type, body, mime, ready)) =
                        b.borrow().xhr_states.get(&id).map(|st| {
                            (
                                st.response_type.clone(),
                                st.response_body.clone(),
                                st.mime_override.clone().or_else(|| {
                                    st.response_headers
                                        .iter()
                                        .find(|(n, _)| n.eq_ignore_ascii_case("content-type"))
                                        .map(|(_, v)| v.clone())
                                }),
                                st.ready_state,
                            )
                        })
                    else {
                        return Ok(js_null(&ctx));
                    };
                    match response_type.as_str() {
                        "" | "text" => Ok(js(&ctx, String::from_utf8_lossy(&body).into_owned())),
                        "json" => {
                            if body.is_empty() {
                                return Ok(js_null(&ctx));
                            }
                            let text = String::from_utf8_lossy(&body).into_owned();
                            let json: Object = ctx.globals().get("JSON")?;
                            let parse: Function = json.get("parse")?;
                            match parse.call::<_, Value>((text,)) {
                                Ok(v) => Ok(v),
                                Err(_) => Ok(js_null(&ctx)),
                            }
                        }
                        "arraybuffer" => {
                            if ready != XHR_DONE {
                                return Ok(js_null(&ctx));
                            }
                            let buffer =
                                rquickjs::ArrayBuffer::new_copy(ctx.clone(), body.as_slice())?;
                            Ok(rquickjs::IntoJs::into_js(buffer, &ctx)?)
                        }
                        "blob" => {
                            if ready != XHR_DONE {
                                return Ok(js_null(&ctx));
                            }
                            crate::bindings::fetch::make_blob_value(
                                &ctx,
                                &body,
                                mime.as_deref().unwrap_or(""),
                            )
                        }
                        "document" => {
                            if ready != XHR_DONE {
                                return Ok(js_null(&ctx));
                            }
                            let id = xhr_id_of(&ctx, &this).unwrap_or(0);
                            xhr_xml_document(&ctx, &b, id)
                        }
                        _ => Ok(js_null(&ctx)),
                    }
                },
            )
            .enumerable()
            .configurable(),
        )
        .map_err(|e| format!("XMLHttpRequest.response: {e}"))?;

    // responseType (get / set). Set throws InvalidStateError while
    // a send is in flight, and TypeError for an enum value Pluto
    // does not implement yet (see the module docs).
    let b = Rc::clone(bindings);
    let b_get = Rc::clone(&b);
    proto
        .prop(
            "responseType",
            Accessor::new(
                move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<String> {
                    Ok(xhr_id_of(&ctx, &this)
                        .and_then(|id| {
                            b_get
                                .borrow()
                                .xhr_states
                                .get(&id)
                                .map(|st| st.response_type.clone())
                        })
                        .unwrap_or_default())
                },
                move |ctx: Ctx<'js>,
                      This(this): This<Object<'js>>,
                      value: Coerced<String>|
                      -> rquickjs::Result<()> {
                    let id = xhr_id_of(&ctx, &this).ok_or_else(|| {
                        throw_type_error(&ctx, "called on a non-XMLHttpRequest object")
                    })?;
                    match value.0.as_str() {
                        "" | "text" | "json" | "arraybuffer" | "blob" | "document" => {}
                        other => {
                            return Err(throw_type_error(
                                &ctx,
                                &format!("responseType: invalid value {other:?}"),
                            ));
                        }
                    }
                    let mut s = b.borrow_mut();
                    let Some(st) = s.xhr_states.get_mut(&id) else {
                        return Err(throw_type_error(&ctx, "XMLHttpRequest object is gone"));
                    };
                    if st.send_flag {
                        return Err(throw_dom(
                            &ctx,
                            "InvalidStateError",
                            "responseType cannot be set while a request is in flight",
                        ));
                    }
                    st.response_type = value.0;
                    Ok(())
                },
            )
            .enumerable()
            .configurable(),
        )
        .map_err(|e| format!("XMLHttpRequest.responseType: {e}"))?;

    // timeout (get / set). Set throws InvalidStateError while a
    // send is in flight; the value clamps to a u32 (WebIDL
    // unsigned long conversion saturates, like Rust's `as`).
    let b = Rc::clone(bindings);
    let b_get = Rc::clone(&b);
    proto
        .prop(
            "timeout",
            Accessor::new(
                move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<f64> {
                    Ok(xhr_id_of(&ctx, &this)
                        .and_then(|id| {
                            b_get
                                .borrow()
                                .xhr_states
                                .get(&id)
                                .map(|st| st.timeout_ms as f64)
                        })
                        .unwrap_or(0.0))
                },
                move |ctx: Ctx<'js>,
                      This(this): This<Object<'js>>,
                      value: f64|
                      -> rquickjs::Result<()> {
                    let id = xhr_id_of(&ctx, &this).ok_or_else(|| {
                        throw_type_error(&ctx, "called on a non-XMLHttpRequest object")
                    })?;
                    let mut s = b.borrow_mut();
                    let Some(st) = s.xhr_states.get_mut(&id) else {
                        return Err(throw_type_error(&ctx, "XMLHttpRequest object is gone"));
                    };
                    if st.send_flag {
                        return Err(throw_dom(
                            &ctx,
                            "InvalidStateError",
                            "timeout cannot be set while a request is in flight",
                        ));
                    }
                    st.timeout_ms = value as u32;
                    Ok(())
                },
            )
            .enumerable()
            .configurable(),
        )
        .map_err(|e| format!("XMLHttpRequest.timeout: {e}"))?;

    // withCredentials (get / set). Set throws InvalidStateError
    // while a send is in flight.
    let b = Rc::clone(bindings);
    let b_get = Rc::clone(&b);
    proto
        .prop(
            "withCredentials",
            Accessor::new(
                move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<bool> {
                    Ok(xhr_id_of(&ctx, &this)
                        .and_then(|id| {
                            b_get
                                .borrow()
                                .xhr_states
                                .get(&id)
                                .map(|st| st.with_credentials)
                        })
                        .unwrap_or(false))
                },
                move |ctx: Ctx<'js>,
                      This(this): This<Object<'js>>,
                      value: bool|
                      -> rquickjs::Result<()> {
                    let id = xhr_id_of(&ctx, &this).ok_or_else(|| {
                        throw_type_error(&ctx, "called on a non-XMLHttpRequest object")
                    })?;
                    let mut s = b.borrow_mut();
                    let Some(st) = s.xhr_states.get_mut(&id) else {
                        return Err(throw_type_error(&ctx, "XMLHttpRequest object is gone"));
                    };
                    if st.send_flag {
                        return Err(throw_dom(
                            &ctx,
                            "InvalidStateError",
                            "withCredentials cannot be set while a request is in flight",
                        ));
                    }
                    st.with_credentials = value;
                    Ok(())
                },
            )
            .enumerable()
            .configurable(),
        )
        .map_err(|e| format!("XMLHttpRequest.withCredentials: {e}"))?;

    // open(method, url, async = true, user, password).
    let b = Rc::clone(bindings);
    let open = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              method: Coerced<String>,
              url: Coerced<String>,
              async_flag: Opt<bool>,
              user: Opt<Coerced<String>>,
              password: Opt<Coerced<String>>|
              -> rquickjs::Result<()> {
            let id = xhr_id_of(&ctx, &this)
                .ok_or_else(|| throw_type_error(&ctx, "called on a non-XMLHttpRequest object"))?;
            if !async_flag.0.unwrap_or(true) {
                return Err(throw_dom(
                    &ctx,
                    "InvalidAccessError",
                    "synchronous XMLHttpRequest is not supported",
                ));
            }
            let method = method.0.to_ascii_uppercase();
            if !is_valid_token(&method) {
                return Err(throw_dom(
                    &ctx,
                    "SyntaxError",
                    &format!("XMLHttpRequest.open: invalid method {method:?}"),
                ));
            }
            if matches!(method.as_str(), "CONNECT" | "TRACE" | "TRACK") {
                return Err(throw_dom(
                    &ctx,
                    "SecurityError",
                    &format!("XMLHttpRequest.open: forbidden method {method:?}"),
                ));
            }
            let resolved = resolve_url(&b, &url.0);
            if !(resolved.starts_with("http://") || resolved.starts_with("https://")) {
                return Err(throw_dom(
                    &ctx,
                    "SyntaxError",
                    &format!("XMLHttpRequest.open: invalid URL {:?}", url.0),
                ));
            }
            // An in-flight request is terminated silently (spec
            // open() steps): no progress events for the old one.
            terminate_fetch(&ctx, &b, id)?;
            let target_id = {
                let mut s = b.borrow_mut();
                let Some(st) = s.xhr_states.get_mut(&id) else {
                    return Err(throw_type_error(&ctx, "XMLHttpRequest object is gone"));
                };
                st.method = method;
                st.url = resolved.clone();
                st.request_headers.clear();
                st.status = 0;
                st.status_text.clear();
                st.response_headers.clear();
                st.response_body.clear();
                st.mime_override = None;
                st.xml_doc_parsed = false;
                st.send_flag = false;
                if let Some(user) = user.0 {
                    let pass = password.0.map(|p| p.0).unwrap_or_default();
                    let creds = base64::engine::general_purpose::STANDARD
                        .encode(format!("{}:{pass}", user.0));
                    st.request_headers
                        .push(("Authorization".to_string(), format!("Basic {creds}")));
                }
                st.ready_state = XHR_OPENED;
                st.target_id
            };
            fire_event(&ctx, &b, target_id, "readystatechange", None, None)
        },
    )
    .map_err(|e| format!("XMLHttpRequest.open: {e}"))?;
    proto
        .set("open", open)
        .map_err(|e| format!("XMLHttpRequest.open: {e}"))?;

    // setRequestHeader(name, value): OPENED only; forbidden names
    // are silently ignored (spec); duplicates combine with ", ".
    let b = Rc::clone(bindings);
    let set_header = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              name: Coerced<String>,
              value: Coerced<String>|
              -> rquickjs::Result<()> {
            let id = xhr_id_of(&ctx, &this)
                .ok_or_else(|| throw_type_error(&ctx, "called on a non-XMLHttpRequest object"))?;
            if !is_valid_token(&name.0) || !is_valid_header_value(&value.0) {
                return Err(throw_dom(
                    &ctx,
                    "SyntaxError",
                    "setRequestHeader: invalid header name or value",
                ));
            }
            if is_forbidden_header_name(&name.0) {
                return Ok(());
            }
            let mut s = b.borrow_mut();
            let Some(st) = s.xhr_states.get_mut(&id) else {
                return Err(throw_type_error(&ctx, "XMLHttpRequest object is gone"));
            };
            if st.ready_state != XHR_OPENED {
                return Err(throw_dom(
                    &ctx,
                    "InvalidStateError",
                    "setRequestHeader: request is not open",
                ));
            }
            if let Some((_, v)) = st
                .request_headers
                .iter_mut()
                .find(|(n, _)| n.eq_ignore_ascii_case(&name.0))
            {
                v.push_str(", ");
                v.push_str(&value.0);
            } else {
                st.request_headers.push((name.0, value.0));
            }
            Ok(())
        },
    )
    .map_err(|e| format!("XMLHttpRequest.setRequestHeader: {e}"))?;
    proto
        .set("setRequestHeader", set_header)
        .map_err(|e| format!("XMLHttpRequest.setRequestHeader: {e}"))?;

    // send(body).
    let b = Rc::clone(bindings);
    let stream_tx_send = stream_tx.clone();
    let loop_state_send = Rc::clone(&loop_state);
    let send = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              body: Opt<Value<'js>>|
              -> rquickjs::Result<()> {
            let id = xhr_id_of(&ctx, &this)
                .ok_or_else(|| throw_type_error(&ctx, "called on a non-XMLHttpRequest object"))?;
            let (url, method, with_credentials) = {
                let s = b.borrow();
                let Some(st) = s.xhr_states.get(&id) else {
                    return Err(throw_type_error(&ctx, "XMLHttpRequest object is gone"));
                };
                if st.ready_state != XHR_OPENED {
                    return Err(throw_dom(
                        &ctx,
                        "InvalidStateError",
                        "send: request is not open",
                    ));
                }
                if st.send_flag {
                    return Err(throw_dom(
                        &ctx,
                        "InvalidStateError",
                        "send: request already sent",
                    ));
                }
                (st.url.clone(), st.method.clone(), st.with_credentials)
            };
            let (body_bytes, content_type) = if method == "GET" || method == "HEAD" {
                (None, None)
            } else {
                body_to_bytes(&ctx, &b, body.0)?
            };
            let upload_len = body_bytes.as_ref().map(|v| v.len() as u64).unwrap_or(0);
            let mut headers = b
                .borrow()
                .xhr_states
                .get(&id)
                .map(|st| st.request_headers.clone())
                .unwrap_or_default();
            if body_bytes.is_some()
                && let Some(ct) = content_type
                && !headers
                    .iter()
                    .any(|(n, _)| n.eq_ignore_ascii_case("Content-Type"))
            {
                headers.push(("Content-Type".to_string(), ct));
            }
            // The realm-side gate (pass-through; the browser
            // backend enforces CORS — the same call fetch() makes).
            let document_origin = b
                .borrow()
                .fetch_backend
                .clone()
                .and_then(|backend| backend.document_origin());
            if let Err(e) = check_fetch_allowed(&url, document_origin.as_ref()) {
                fail_xhr(&ctx, &b, id)?;
                return Err(throw_type_error(&ctx, &e));
            }
            let backend = match b.borrow().fetch_backend.clone() {
                Some(backend) => backend,
                None => {
                    fail_xhr(&ctx, &b, id)?;
                    return Ok(());
                }
            };
            let fetch_id = {
                let mut s = b.borrow_mut();
                let fid = s.next_fetch_id;
                s.next_fetch_id += 1;
                s.xhr_fetches.insert(fid, id);
                s.fetch_started.insert(fid, std::time::Instant::now());
                if let Some(st) = s.xhr_states.get_mut(&id) {
                    st.send_flag = true;
                    st.fetch_id = Some(fid);
                    st.response_url = url.clone();
                }
                fid
            };
            let request = FetchRequest {
                id: fetch_id,
                url,
                method,
                headers,
                body: body_bytes,
                mode: RequestMode::Cors,
                credentials: if with_credentials {
                    CredentialsMode::Include
                } else {
                    CredentialsMode::SameOrigin
                },
            };
            backend.start_stream_fetch(request, stream_tx_send.clone());
            // Timeout on the loop's timer wheel (cancelled on
            // completion / abort — see cancel_xhr_timer).
            let timeout_ms = b
                .borrow()
                .xhr_states
                .get(&id)
                .map(|st| st.timeout_ms)
                .unwrap_or(0);
            if timeout_ms > 0 {
                let timer_id = loop_state_send.borrow_mut().schedule_timer(
                    Duration::from_millis(timeout_ms as u64),
                    None,
                    0,
                );
                let bb = Rc::clone(&b);
                let cb = Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> rquickjs::Result<()> {
                    fire_xhr_timeout(&ctx, &bb, id)
                })
                .map_err(|e| throw_type_error(&ctx, &e.to_string()))?;
                let timers = registry_map(&ctx, "timers")
                    .map_err(|e| throw_type_error(&ctx, &e.to_string()))?;
                map_set(&ctx, &timers, timer_id, Value::from(cb))
                    .map_err(|e| throw_type_error(&ctx, &e.to_string()))?;
                if let Some(st) = b.borrow_mut().xhr_states.get_mut(&id) {
                    st.timeout_timer_id = Some(timer_id);
                }
            }
            let target_id = b
                .borrow()
                .xhr_states
                .get(&id)
                .map(|st| st.target_id)
                .unwrap_or(0);
            fire_event(&ctx, &b, target_id, "loadstart", Some(0), Some(0))?;
            let upload_target = b
                .borrow()
                .xhr_states
                .get(&id)
                .map(|st| st.upload_target_id)
                .unwrap_or(0);
            if upload_len > 0 {
                fire_event(
                    &ctx,
                    &b,
                    upload_target,
                    "loadstart",
                    Some(0),
                    Some(upload_len),
                )?;
                fire_event(
                    &ctx,
                    &b,
                    upload_target,
                    "progress",
                    Some(upload_len),
                    Some(upload_len),
                )?;
                fire_event(
                    &ctx,
                    &b,
                    upload_target,
                    "load",
                    Some(upload_len),
                    Some(upload_len),
                )?;
                fire_event(
                    &ctx,
                    &b,
                    upload_target,
                    "loadend",
                    Some(upload_len),
                    Some(upload_len),
                )?;
            }
            Ok(())
        },
    )
    .map_err(|e| format!("XMLHttpRequest.send: {e}"))?;
    proto
        .set("send", send)
        .map_err(|e| format!("XMLHttpRequest.send: {e}"))?;

    // abort(): terminate the in-flight request, readyState back to
    // UNSENT, then readystatechange + abort + loadend. No-op when
    // nothing is in flight.
    let b = Rc::clone(bindings);
    let abort = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<()> {
            let id = xhr_id_of(&ctx, &this)
                .ok_or_else(|| throw_type_error(&ctx, "called on a non-XMLHttpRequest object"))?;
            let Some((in_flight, target_id)) = b
                .borrow()
                .xhr_states
                .get(&id)
                .map(|st| (st.send_flag, st.target_id))
            else {
                return Err(throw_type_error(&ctx, "XMLHttpRequest object is gone"));
            };
            if !in_flight {
                return Ok(());
            }
            terminate_fetch(&ctx, &b, id)?;
            {
                let mut s = b.borrow_mut();
                if let Some(st) = s.xhr_states.get_mut(&id) {
                    st.ready_state = XHR_UNSENT;
                }
            }
            fire_event(&ctx, &b, target_id, "readystatechange", None, None)?;
            fire_event(&ctx, &b, target_id, "abort", None, None)?;
            fire_event(&ctx, &b, target_id, "loadend", None, None)
        },
    )
    .map_err(|e| format!("XMLHttpRequest.abort: {e}"))?;
    proto
        .set("abort", abort)
        .map_err(|e| format!("XMLHttpRequest.abort: {e}"))?;

    // getResponseHeader(name): null before HEADERS_RECEIVED, and
    // for Set-Cookie / Set-Cookie2 (spec filters them).
    let b = Rc::clone(bindings);
    let get_header = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              name: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let id = xhr_id_of(&ctx, &this)
                .ok_or_else(|| throw_type_error(&ctx, "called on a non-XMLHttpRequest object"))?;
            let s = b.borrow();
            let Some(st) = s.xhr_states.get(&id) else {
                return Ok(js_null(&ctx));
            };
            if st.ready_state < XHR_HEADERS_RECEIVED {
                return Ok(js_null(&ctx));
            }
            if name.0.eq_ignore_ascii_case("Set-Cookie")
                || name.0.eq_ignore_ascii_case("Set-Cookie2")
            {
                return Ok(js_null(&ctx));
            }
            let found = st
                .response_headers
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(&name.0))
                .map(|(_, v)| v.clone());
            Ok(match found {
                Some(v) => js(&ctx, v),
                None => js_null(&ctx),
            })
        },
    )
    .map_err(|e| format!("XMLHttpRequest.getResponseHeader: {e}"))?;
    proto
        .set("getResponseHeader", get_header)
        .map_err(|e| format!("XMLHttpRequest.getResponseHeader: {e}"))?;

    // getAllResponseHeaders(): "" before HEADERS_RECEIVED, else
    // "name: value\r\n" per header, names lowercased, in received
    // order (duplicates combined with ", ").
    let b = Rc::clone(bindings);
    let get_all_headers = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<String> {
            let id = xhr_id_of(&ctx, &this)
                .ok_or_else(|| throw_type_error(&ctx, "called on a non-XMLHttpRequest object"))?;
            let s = b.borrow();
            let Some(st) = s.xhr_states.get(&id) else {
                return Ok(String::new());
            };
            if st.ready_state < XHR_HEADERS_RECEIVED {
                return Ok(String::new());
            }
            let mut out = String::new();
            let mut seen: Vec<String> = Vec::new();
            for (n, _) in &st.response_headers {
                let lower = n.to_ascii_lowercase();
                if lower == "set-cookie" || lower == "set-cookie2" {
                    continue;
                }
                if seen.contains(&lower) {
                    continue;
                }
                seen.push(lower.clone());
                let combined: Vec<&str> = st
                    .response_headers
                    .iter()
                    .filter(|(n2, _)| n2.eq_ignore_ascii_case(&lower))
                    .map(|(_, v2)| v2.as_str())
                    .collect();
                out.push_str(&format!("{lower}: {}\r\n", combined.join(", ")));
            }
            Ok(out)
        },
    )
    .map_err(|e| format!("XMLHttpRequest.getAllResponseHeaders: {e}"))?;
    proto
        .set("getAllResponseHeaders", get_all_headers)
        .map_err(|e| format!("XMLHttpRequest.getAllResponseHeaders: {e}"))?;

    for (name, value) in [
        ("UNSENT", XHR_UNSENT),
        ("OPENED", XHR_OPENED),
        ("HEADERS_RECEIVED", XHR_HEADERS_RECEIVED),
        ("LOADING", XHR_LOADING),
        ("DONE", XHR_DONE),
    ] {
        proto
            .set(name, value as f64)
            .map_err(|e| format!("XMLHttpRequest.prototype.{name}: {e}"))?;
    }
    let b = Rc::clone(bindings);
    proto
        .prop(
            "upload",
            Accessor::from(
                move |ctx: Ctx<'js>,
                      This(this): This<Object<'js>>|
                      -> rquickjs::Result<Value<'js>> {
                    let _ = &b;
                    let id = xhr_id_of(&ctx, &this).ok_or_else(|| {
                        throw_type_error(&ctx, "called on a non-XMLHttpRequest object")
                    })?;
                    let uploads = registry_map(&ctx, "xhrUploads")?;
                    crate::bindings::map_get(&ctx, &uploads, id)
                },
            )
            .enumerable()
            .configurable(),
        )
        .map_err(|e| format!("XMLHttpRequest.upload: {e}"))?;
    let b = Rc::clone(bindings);
    proto
        .prop(
            "responseXML",
            Accessor::from(
                move |ctx: Ctx<'js>,
                      This(this): This<Object<'js>>|
                      -> rquickjs::Result<Value<'js>> {
                    let Some(id) = xhr_id_of(&ctx, &this) else {
                        return Err(throw_type_error(
                            &ctx,
                            "called on a non-XMLHttpRequest object",
                        ));
                    };
                    xhr_xml_document(&ctx, &b, id)
                },
            )
            .enumerable()
            .configurable(),
        )
        .map_err(|e| format!("XMLHttpRequest.responseXML: {e}"))?;
    let b = Rc::clone(bindings);
    let override_mime = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              mime: Coerced<String>|
              -> rquickjs::Result<()> {
            let id = xhr_id_of(&ctx, &this)
                .ok_or_else(|| throw_type_error(&ctx, "called on a non-XMLHttpRequest object"))?;
            let mut s = b.borrow_mut();
            let Some(st) = s.xhr_states.get_mut(&id) else {
                return Err(throw_type_error(&ctx, "XMLHttpRequest object is gone"));
            };
            if st.ready_state == XHR_LOADING || st.ready_state == XHR_DONE {
                return Err(throw_dom(
                    &ctx,
                    "InvalidStateError",
                    "overrideMimeType: response already loading",
                ));
            }
            st.mime_override = Some(mime.0);
            Ok(())
        },
    )
    .map_err(|e| format!("XMLHttpRequest.overrideMimeType: {e}"))?;
    proto
        .set("overrideMimeType", override_mime)
        .map_err(|e| format!("XMLHttpRequest.overrideMimeType: {e}"))?;
    let upload_proto = Object::new_proto(ctx.clone(), Some(&event_target_proto))
        .map_err(|e| format!("XMLHttpRequestUpload proto: {e}"))?;
    let protos =
        registry_map(ctx, "prototypes").map_err(|e| format!("prototypes xmlHttpRequest: {e}"))?;
    protos
        .set("xmlHttpRequestUpload", upload_proto)
        .map_err(|e| format!("prototypes xmlHttpRequestUpload: {e}"))?;
    protos
        .set("xmlHttpRequest", proto)
        .map_err(|e| format!("prototypes xmlHttpRequest: {e}"))?;
    Ok(())
}

/// Route one stream event to the XHR it belongs to. Returns `true`
/// when the event was consumed (the fetch fall-through in
/// [`fetch::resolve_stream_event`] must skip it). An event for an
/// XHR that was aborted meanwhile is consumed and ignored.
pub fn resolve_xhr_stream_event<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    event: &FetchStreamEvent,
) -> rquickjs::Result<bool> {
    let fetch_id = event.fetch_id();
    let Some(xhr_id) = bindings.borrow().xhr_fetches.get(&fetch_id).copied() else {
        return Ok(false);
    };
    match event {
        FetchStreamEvent::Headers {
            status,
            status_text,
            headers,
            ..
        } => {
            let Some((target_id, in_flight)) = bindings
                .borrow()
                .xhr_states
                .get(&xhr_id)
                .map(|st| (st.target_id, st.send_flag))
            else {
                return Ok(true);
            };
            if !in_flight {
                return Ok(true);
            }
            {
                let mut s = bindings.borrow_mut();
                if let Some(st) = s.xhr_states.get_mut(&xhr_id) {
                    st.status = *status;
                    st.status_text = status_text.clone();
                    st.response_headers = headers.clone();
                    st.ready_state = XHR_HEADERS_RECEIVED;
                }
            }
            fire_event(ctx, bindings, target_id, "readystatechange", None, None)?;
        }
        FetchStreamEvent::Chunk { bytes, .. } => {
            let Some((target_id, in_flight)) = bindings
                .borrow()
                .xhr_states
                .get(&xhr_id)
                .map(|st| (st.target_id, st.send_flag))
            else {
                return Ok(true);
            };
            if !in_flight {
                return Ok(true);
            }
            // The 10 MiB body cap is the same one fetch uses: an
            // over-cap body aborts the request with an error, never
            // a silent truncation.
            let over_cap = {
                let mut s = bindings.borrow_mut();
                let Some(st) = s.xhr_states.get_mut(&xhr_id) else {
                    return Ok(true);
                };
                st.response_body.extend_from_slice(bytes);
                st.response_body.len() > BODY_BUFFER_CAP
            };
            if over_cap {
                terminate_fetch(ctx, bindings, xhr_id)?;
                {
                    let mut s = bindings.borrow_mut();
                    if let Some(st) = s.xhr_states.get_mut(&xhr_id) {
                        st.ready_state = XHR_DONE;
                    }
                }
                fire_event(ctx, bindings, target_id, "readystatechange", None, None)?;
                fire_event(ctx, bindings, target_id, "error", None, None)?;
                fire_event(ctx, bindings, target_id, "loadend", None, None)?;
                return Ok(true);
            }
            let (loaded, total) = {
                let s = bindings.borrow();
                let st = s.xhr_states.get(&xhr_id);
                (
                    st.map(|st| st.response_body.len() as u64).unwrap_or(0),
                    st.map(|st| content_length(&st.response_headers))
                        .unwrap_or(0),
                )
            };
            {
                let mut s = bindings.borrow_mut();
                if let Some(st) = s.xhr_states.get_mut(&xhr_id) {
                    st.ready_state = XHR_LOADING;
                }
            }
            fire_event(ctx, bindings, target_id, "readystatechange", None, None)?;
            fire_event(
                ctx,
                bindings,
                target_id,
                "progress",
                Some(loaded),
                Some(total),
            )?;
        }
        FetchStreamEvent::Done { .. } => {
            let Some((target_id, in_flight)) = bindings
                .borrow()
                .xhr_states
                .get(&xhr_id)
                .map(|st| (st.target_id, st.send_flag))
            else {
                bindings.borrow_mut().xhr_fetches.remove(&fetch_id);
                return Ok(true);
            };
            if !in_flight {
                bindings.borrow_mut().xhr_fetches.remove(&fetch_id);
                return Ok(true);
            }
            cancel_xhr_timer(ctx, bindings, xhr_id);
            bindings.borrow_mut().xhr_fetches.remove(&fetch_id);
            {
                let mut s = bindings.borrow_mut();
                if let Some(st) = s.xhr_states.get_mut(&xhr_id) {
                    st.send_flag = false;
                    st.fetch_id = None;
                    st.ready_state = XHR_DONE;
                }
            }
            let (loaded, total) = {
                let s = bindings.borrow();
                let st = s.xhr_states.get(&xhr_id);
                (
                    st.map(|st| st.response_body.len() as u64).unwrap_or(0),
                    st.map(|st| content_length(&st.response_headers))
                        .unwrap_or(0),
                )
            };
            // Performance resource entry (round R4), the
            // fetch() report shape with the XHR initiator.
            let (url, status) = {
                let s = bindings.borrow();
                let st = s.xhr_states.get(&xhr_id);
                (
                    st.map(|st| st.response_url.clone()).unwrap_or_default(),
                    st.map(|st| st.status).unwrap_or(0),
                )
            };
            report_resource_entry(
                ctx,
                bindings,
                fetch_id,
                &url,
                "xmlhttprequest",
                status,
                loaded as usize,
            );
            fire_event(ctx, bindings, target_id, "readystatechange", None, None)?;
            fire_event(ctx, bindings, target_id, "load", Some(loaded), Some(total))?;
            fire_event(
                ctx,
                bindings,
                target_id,
                "loadend",
                Some(loaded),
                Some(total),
            )?;
        }
        FetchStreamEvent::Error { .. } => {
            let Some((target_id, in_flight)) = bindings
                .borrow()
                .xhr_states
                .get(&xhr_id)
                .map(|st| (st.target_id, st.send_flag))
            else {
                bindings.borrow_mut().xhr_fetches.remove(&fetch_id);
                return Ok(true);
            };
            if !in_flight {
                bindings.borrow_mut().xhr_fetches.remove(&fetch_id);
                return Ok(true);
            }
            cancel_xhr_timer(ctx, bindings, xhr_id);
            bindings.borrow_mut().xhr_fetches.remove(&fetch_id);
            {
                let mut s = bindings.borrow_mut();
                if let Some(st) = s.xhr_states.get_mut(&xhr_id) {
                    st.send_flag = false;
                    st.fetch_id = None;
                    st.ready_state = XHR_DONE;
                }
            }
            fire_event(ctx, bindings, target_id, "readystatechange", None, None)?;
            fire_event(ctx, bindings, target_id, "error", None, None)?;
            fire_event(ctx, bindings, target_id, "loadend", None, None)?;
        }
    }
    Ok(true)
}
