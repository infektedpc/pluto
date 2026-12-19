//! `Blob` + `URL.createObjectURL` / `revokeObjectURL` (record 102).
//!
//! A `Blob` is immutable bytes + a MIME type. The JS object holds
//! only a registry id (see [`BLOB_SYMBOL`]); the bytes live in
//! [`BindingState::blobs`], following the `URL` / `Request`
//! pattern — never a JS value held in Rust.
//!
//! Parts coerce per spec: strings are UTF-8, `Blob`s
//! concatenate, `ArrayBuffer` / typed arrays / `DataView` copy
//! their bytes, everything else stringifies. `endings:
//! "native"` converts lone `\n` to `\r\n`.
//!
//! `text()` / `arrayBuffer()` / `bytes()` return real Promises,
//! resolved immediately (the data is in memory); `slice()`
//! returns a new `Blob` sharing a copy of the range.
//!
//! Known gaps (record 102 scope): `fetch(blob:…)` does not read
//! the mapping yet (`URL.createObjectURL` is the bookkeeping;
//! the fetch side is a follow-up), and `Blob.stream()` is one chunk.

use std::cell::RefCell;
use std::rc::Rc;

use rquickjs::function::{Opt, This};
use rquickjs::{ArrayBuffer, Coerced, Ctx, FromJs, Function, Object, Promise, Symbol, Value};

use super::dom::{def_getter, def_method};
use super::{BindingState, js, registry, registry_map, throw_type_error};

/// Symbol key for the registry id on a `Blob` JS object.
pub const BLOB_SYMBOL: &str = "pluto.blob";

/// One stored blob: immutable bytes + MIME type.
#[derive(Clone, Debug)]
pub struct BlobData {
    pub bytes: Vec<u8>,
    pub mime: String,
}

/// Read the registry id off a `Blob` JS object, or `None` when
/// the value is not one of our blobs.
pub fn blob_id_of<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> Option<u64> {
    let obj = value.as_object()?;
    let sym = Symbol::new_global(ctx.clone(), BLOB_SYMBOL).ok()?;
    let value: Value = obj.get(sym.as_atom()).ok()?;
    value.as_number().map(|n| n as u64)
}

/// The origin part of `url` for `blob:` URLs
/// (`scheme://host[:port]`), or `"null"` for opaque origins
/// (`about:blank`, `file:`, …).
pub fn origin_of(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    match parsed.scheme() {
        "http" | "https" => Some(parsed.origin().ascii_serialization()),
        _ => Some("null".to_string()),
    }
}

/// Make a `Blob` wrapper object for `id`, on the `blob`
/// prototype.
fn make_blob_object<'js>(ctx: &Ctx<'js>, id: u64) -> rquickjs::Result<Object<'js>> {
    let protos = registry_map(ctx, "prototypes")?;
    let proto: Object = protos.get("blob")?;
    let obj = Object::new_proto(ctx.clone(), Some(&proto))?;
    let sym = Symbol::new_global(ctx.clone(), BLOB_SYMBOL)?;
    obj.set(sym.as_atom(), id as f64)?;
    Ok(obj)
}

/// Normalise a Blob `type` option per spec: lowercased ASCII
/// token chars around one `/`, parameters kept when the media
/// type itself is valid — anything else is the empty string.
fn normalize_mime(raw: &str) -> String {
    let full = raw.trim().to_ascii_lowercase();
    let base = full.split(';').next().unwrap_or("").trim();
    let mut slash = false;
    let valid = !base.is_empty()
        && base.chars().all(|c| {
            if c == '/' {
                if slash {
                    return false;
                }
                slash = true;
                true
            } else {
                c.is_ascii_alphanumeric()
                    || matches!(c, '!' | '#' | '$' | '&' | '^' | '_' | '.' | '+' | '-')
            }
        })
        && slash;
    if valid { full } else { String::new() }
}

/// Bytes for one `BlobPart`: a `Blob` contributes its bytes, an
/// `ArrayBuffer` / typed array / `DataView` its viewed bytes,
/// everything else its string form.
fn part_bytes<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    part: &Value<'js>,
) -> rquickjs::Result<Vec<u8>> {
    if let Some(obj) = part.as_object() {
        if let Some(id) = blob_id_of(ctx, part)
            && let Some(data) = bindings.borrow().blobs.get(&id)
        {
            return Ok(data.bytes.clone());
        }
        if let Ok(buf) = ArrayBuffer::from_js(ctx, part.clone()) {
            // `as_bytes` is unsafe only against a detached buffer
            // racing us; the copy is synchronous, so the slice
            // cannot be invalidated mid-copy.
            let bytes = unsafe { buf.as_bytes() }.unwrap_or(&[]);
            return Ok(bytes.to_vec());
        }
        // Typed arrays / DataView: copy via `.buffer` +
        // `byteOffset` + `byteLength` (covers every view kind
        // uniformly).
        if let Ok(buffer) = obj
            .get::<_, Value<'js>>("buffer")
            .and_then(|b| ArrayBuffer::from_js(ctx, b))
        {
            let offset = obj
                .get::<_, Value<'js>>("byteOffset")
                .ok()
                .and_then(|v| f64::from_js(ctx, v).ok())
                .unwrap_or(0.0) as usize;
            let len = obj
                .get::<_, Value<'js>>("byteLength")
                .ok()
                .and_then(|v| f64::from_js(ctx, v).ok())
                .unwrap_or(0.0) as usize;
            let bytes = unsafe { buffer.as_bytes() }.unwrap_or(&[]);
            let start = offset.min(bytes.len());
            let end = offset.saturating_add(len).min(bytes.len());
            return Ok(bytes[start..end].to_vec());
        }
    }
    // Everything else stringifies per WebIDL (numbers, null,
    // undefined, plain objects via toString).
    if part.is_null() {
        return Ok(b"null".to_vec());
    }
    if part.is_undefined() {
        return Ok(b"undefined".to_vec());
    }
    if let Some(b) = part.as_bool() {
        return Ok(if b {
            b"true".to_vec()
        } else {
            b"false".to_vec()
        });
    }
    if let Some(n) = part.as_number() {
        let text = if n == n.trunc() && n.abs() < 1e21 {
            format!("{}", n as i64)
        } else {
            format!("{n}")
        };
        return Ok(text.into_bytes());
    }
    let s = String::from_js(ctx, part.clone()).map_err(|e| {
        rquickjs::Error::new_from_js_message("TypeError", "BlobPart", &e.to_string())
    })?;
    Ok(s.into_bytes())
}

/// A promise already resolved with `value` (the data is in
/// memory, so there is nothing to wait for; `await` still runs
/// the continuation on the next microtask checkpoint).
fn resolved_promise<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> rquickjs::Result<Value<'js>> {
    let (promise, resolve, _reject) = Promise::new(ctx)?;
    resolve.call::<_, ()>((value,))?;
    Ok(promise.into_value())
}

/// `new Blob(parts?, options?)`: concatenate the parts, apply
/// `endings`, normalise `type`, register the bytes.
fn blob_factory<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    parts: Opt<Value<'js>>,
    options: Opt<Value<'js>>,
) -> rquickjs::Result<Value<'js>> {
    // The parts sequence: `Array.from` accepts any iterable
    // (and a string, per WebIDL's sequence-from-iterable rule).
    let mut bytes: Vec<u8> = Vec::new();
    if let Some(parts) = parts.0
        && !parts.is_null()
        && !parts.is_undefined()
    {
        let globals = ctx.globals();
        let array_ctor: Object = globals.get("Array")?;
        let from: Function = array_ctor.get("from")?;
        let arr: rquickjs::Array = from.call((parts,))?;
        for i in 0..arr.len() {
            let part: Value = arr.get(i)?;
            bytes.extend(part_bytes(ctx, bindings, &part)?);
        }
    }
    // Options: `{ type, endings }`.
    let mut mime = String::new();
    let mut native_endings = false;
    if let Some(options) = options.0
        && let Some(obj) = options.as_object()
    {
        if let Ok(v) = obj.get::<_, Value<'js>>("type")
            && let Ok(s) = String::from_js(ctx, v)
        {
            mime = normalize_mime(&s);
        }
        if let Ok(v) = obj.get::<_, Value<'js>>("endings")
            && let Ok(s) = String::from_js(ctx, v)
        {
            native_endings = s == "native";
        }
    }
    if native_endings {
        let mut converted = Vec::with_capacity(bytes.len());
        let mut prev_cr = false;
        for b in bytes {
            if b == b'\n' && !prev_cr {
                converted.push(b'\r');
            }
            converted.push(b);
            prev_cr = b == b'\r';
        }
        bytes = converted;
    }
    let id = {
        let mut s = bindings.borrow_mut();
        let id = s.next_blob_id;
        s.next_blob_id += 1;
        s.blobs.insert(id, BlobData { bytes, mime });
        id
    };
    make_blob_object(ctx, id).map(Value::from)
}

/// Clamp one `slice()` endpoint to `[0, size]` (negative counts
/// back from the end), per spec.
fn slice_endpoint(value: Option<f64>, size: i64, default: i64) -> i64 {
    let Some(v) = value else {
        return default;
    };
    let v = v as i64;
    if v < 0 {
        (size + v).max(0)
    } else {
        v.min(size)
    }
}

pub fn install_blob<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
) -> Result<(), String> {
    let protos = registry_map(ctx, "prototypes").map_err(|e| format!("prototypes map: {e}"))?;

    // --- Blob.prototype ---
    let blob_proto = Object::new(ctx.clone()).map_err(|e| format!("Blob prototype: {e}"))?;

    // size: byte length.
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        &blob_proto,
        "size",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<f64> {
            let Some(id) = blob_id_of(&ctx, &Value::from(this)) else {
                return Err(throw_type_error(&ctx, "called on a non-Blob object"));
            };
            Ok(b.borrow()
                .blobs
                .get(&id)
                .map(|d| d.bytes.len() as f64)
                .unwrap_or(0.0))
        },
    )?;

    // type: the normalised MIME type.
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        &blob_proto,
        "type",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(id) = blob_id_of(&ctx, &Value::from(this)) else {
                return Err(throw_type_error(&ctx, "called on a non-Blob object"));
            };
            Ok(js(
                &ctx,
                b.borrow()
                    .blobs
                    .get(&id)
                    .map(|d| d.mime.clone())
                    .unwrap_or_default(),
            ))
        },
    )?;

    // slice(start?, end?, contentType?): a new Blob over a copy
    // of the range.
    let b = Rc::clone(bindings);
    let slice = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              start: Opt<Coerced<f64>>,
              end: Opt<Coerced<f64>>,
              content_type: Opt<Coerced<String>>|
              -> rquickjs::Result<Value<'js>> {
            let Some(id) = blob_id_of(&ctx, &Value::from(this)) else {
                return Err(throw_type_error(&ctx, "slice called on a non-Blob object"));
            };
            let (bytes, mime) = {
                let Some(data) = b.borrow().blobs.get(&id).cloned() else {
                    return Err(throw_type_error(&ctx, "slice called on a non-Blob object"));
                };
                (data.bytes, data.mime)
            };
            let size = bytes.len() as i64;
            let from = slice_endpoint(start.0.map(|c| c.0), size, 0);
            let to = slice_endpoint(end.0.map(|c| c.0), size, size);
            let range = if to > from {
                bytes[from as usize..to as usize].to_vec()
            } else {
                Vec::new()
            };
            let _ = mime;
            let new_mime = content_type
                .0
                .map(|c| normalize_mime(&c.0))
                .unwrap_or_default();
            let new_id = {
                let mut s = b.borrow_mut();
                let new_id = s.next_blob_id;
                s.next_blob_id += 1;
                s.blobs.insert(
                    new_id,
                    BlobData {
                        bytes: range,
                        mime: new_mime,
                    },
                );
                new_id
            };
            make_blob_object(&ctx, new_id).map(Value::from)
        },
    )
    .map_err(|e| format!("Blob.slice: {e}"))?;
    def_method(ctx, &blob_proto, "slice", slice)?;

    // text() / arrayBuffer() / bytes(): resolved promises over a
    // copy of the bytes.
    for (name, kind) in [("text", 0u8), ("arrayBuffer", 1u8), ("bytes", 2u8)] {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
                let Some(id) = blob_id_of(&ctx, &Value::from(this)) else {
                    return Err(throw_type_error(&ctx, "called on a non-Blob object"));
                };
                let Some(data) = b.borrow().blobs.get(&id).cloned() else {
                    return Err(throw_type_error(&ctx, "called on a non-Blob object"));
                };
                let value = match kind {
                    0 => js(&ctx, String::from_utf8_lossy(&data.bytes).into_owned()),
                    1 => {
                        let buf = ArrayBuffer::new(ctx.clone(), data.bytes)?;
                        buf.into_value()
                    }
                    _ => {
                        let arr = rquickjs::TypedArray::<u8>::new_copy(
                            ctx.clone(),
                            data.bytes.as_slice(),
                        )?;
                        arr.into_value()
                    }
                };
                resolved_promise(&ctx, value)
            },
        )
        .map_err(|e| format!("Blob.{name}: {e}"))?;
        def_method(ctx, &blob_proto, name, f)?;
    }
    // stream(): a ReadableStream over the bytes (one chunk).
    let b = Rc::clone(bindings);
    let stream_fn = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(id) = blob_id_of(&ctx, &Value::from(this)) else {
                return Err(throw_type_error(&ctx, "called on a non-Blob object"));
            };
            let bytes = b
                .borrow()
                .blobs
                .get(&id)
                .map(|d| d.bytes.clone())
                .unwrap_or_default();
            let (obj, stream_id) = super::streams::new_stream(&ctx, &b, None)?;
            if !bytes.is_empty() {
                super::streams::stream_push_chunk(&ctx, &b, stream_id, bytes)?;
            }
            super::streams::stream_close(&ctx, &b, stream_id)?;
            Ok(Value::from(obj))
        },
    )
    .map_err(|e| format!("Blob.stream: {e}"))?;
    def_method(ctx, &blob_proto, "stream", stream_fn)?;
    protos
        .set("blob", blob_proto)
        .map_err(|e| format!("prototypes blob: {e}"))?;

    // --- Blob constructor ---
    let b = Rc::clone(bindings);
    let factory = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              parts: Opt<Value<'js>>,
              options: Opt<Value<'js>>|
              -> rquickjs::Result<Value<'js>> { blob_factory(&ctx, &b, parts, options) },
    )
    .map_err(|e| format!("Blob factory: {e}"))?;
    let reg = registry(ctx).map_err(|e| format!("registry: {e}"))?;
    reg.set("blobFactory", factory)
        .map_err(|e| format!("install Blob factory: {e}"))?;
    ctx.eval::<(), _>(
        "globalThis.Blob = function Blob(parts, options) { \
           if (!(this instanceof Blob)) throw new TypeError('Blob constructor requires new'); \
           return globalThis[Symbol.for('pluto.registry')].blobFactory(parts, options); \
         };",
    )
    .map_err(|e| format!("install Blob: {e}"))?;
    // __plutoBodyBytes: synchronous bytes for structured
    // clone into IndexedDB (round R9), mirroring the tok
    // prelude hook of the same name. Returns
    // { bytes: number[], type } for a Blob, else null.
    // Non-enumerable host hook, not page API.
    {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, value: Value<'js>| -> rquickjs::Result<Value<'js>> {
                let Some(id) = blob_id_of(&ctx, &value) else {
                    return Ok(Value::new_null(ctx.clone()));
                };
                let Some(data) = b.borrow().blobs.get(&id).cloned() else {
                    return Ok(Value::new_null(ctx.clone()));
                };
                let obj = Object::new(ctx.clone())?;
                let bytes = rquickjs::Array::new(ctx.clone())?;
                for (i, byte) in data.bytes.iter().enumerate() {
                    bytes.set(i, *byte)?;
                }
                obj.set("bytes", bytes)?;
                obj.set("type", data.mime)?;
                Ok(obj.into_value())
            },
        )
        .map_err(|e| format!("__plutoBodyBytes: {e}"))?;
        let globals = ctx.globals();
        globals
            .set("__plutoBodyBytes", f)
            .map_err(|e| format!("__plutoBodyBytes: {e}"))?;
        ctx.eval::<(), _>(
            "Object.defineProperty(globalThis, '__plutoBodyBytes', \
             { writable: true, configurable: true, enumerable: false });",
        )
        .map_err(|e| format!("__plutoBodyBytes descriptor: {e}"))?;
    }
    let globals = ctx.globals();
    let blob_ctor: Object = globals.get("Blob").map_err(|e| e.to_string())?;
    blob_ctor
        .set(
            "prototype",
            protos.get::<_, Object>("blob").map_err(|e| e.to_string())?,
        )
        .map_err(|e| format!("Blob.prototype: {e}"))?;
    Ok(())
}
