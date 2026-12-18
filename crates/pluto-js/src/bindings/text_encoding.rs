//! `TextEncoder` / `TextDecoder` (record 173).
//!
//! The Encoding Standard surface, installed in the page,
//! dedicated-worker, and service-worker realms. Encoding is
//! always UTF-8 (the standard's only encoder) and runs in
//! the JS shim, where lone surrogates are visible exactly
//! as the spec sees them (they encode as U+FFFD). Decoding
//! runs in Rust over `encoding_rs` — the WHATWG encoding
//! table, so every label the standard names resolves
//! (`utf-8`, `utf-16le`/`be`, `windows-1252`, the legacy
//! CJK encodings, `x-user-defined`, …), BOM sniffing /
//! removal follows `ignoreBOM`, `fatal` throws on invalid
//! input, and `{stream: true}` keeps decoder state across
//! calls. The replacement encoding's labels throw
//! `RangeError`, per spec.
//!
//! Shape follows `subtle`: a native registry function plus
//! a JS shim owning the classes. Decoder state lives in
//! Rust keyed by integer id; the JS object holds only the
//! id (WeakMap), never the other way round.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use encoding_rs::{CoderResult, Decoder, Encoding, REPLACEMENT};
use rquickjs::function::Opt;
use rquickjs::{Ctx, Function, Object, TypedArray};

use super::registry;

/// One live decoder: its encoding + options, and the
/// streaming state (`None` between non-streaming calls —
/// a fresh decoder per `decode()` without `{stream}`).
struct DecoderState {
    encoding: &'static Encoding,
    fatal: bool,
    ignore_bom: bool,
    decoder: Option<Decoder>,
}

type DecoderStore = Rc<RefCell<HashMap<u64, DecoderState>>>;

/// Create a decoder for `label`. Returns `(id, canonical
/// lowercase encoding name)`, or the spec error name +
/// message (`RangeError` for unknown / replacement labels).
fn op_new_decoder(
    store: &DecoderStore,
    next_id: &Cell<u64>,
    label: &str,
    fatal: bool,
    ignore_bom: bool,
) -> Result<(u64, String), (&'static str, String)> {
    let Some(encoding) = Encoding::for_label(label.as_bytes()) else {
        return Err((
            "RangeError",
            format!("The encoding label provided ('{label}') is invalid."),
        ));
    };
    if encoding == REPLACEMENT {
        return Err((
            "RangeError",
            format!("The encoding label provided ('{label}') is invalid."),
        ));
    }
    let id = next_id.get();
    next_id.set(id + 1);
    store.borrow_mut().insert(
        id,
        DecoderState {
            encoding,
            fatal,
            ignore_bom,
            decoder: None,
        },
    );
    Ok((id, encoding.name().to_ascii_lowercase()))
}

/// Decode `bytes` on decoder `id`. `stream` keeps the
/// decoder state for the next call; without it the state
/// resets after this call (and on a fatal error).
fn op_decode(
    store: &DecoderStore,
    id: u64,
    bytes: &[u8],
    stream: bool,
) -> Result<String, (&'static str, String)> {
    let mut store = store.borrow_mut();
    let Some(state) = store.get_mut(&id) else {
        return Err(("TypeError", "argument is not a TextDecoder".to_string()));
    };
    let mut decoder = state.decoder.take().unwrap_or_else(|| {
        if state.ignore_bom {
            state.encoding.new_decoder_without_bom_handling()
        } else {
            state.encoding.new_decoder_with_bom_removal()
        }
    });
    let mut out = String::new();
    if let Some(capacity) = decoder.max_utf8_buffer_length(bytes.len()) {
        out.reserve(capacity);
    }
    let mut rest = bytes;
    let mut had_errors = false;
    loop {
        let (result, read, errors) = decoder.decode_to_string(rest, &mut out, !stream);
        had_errors |= errors;
        rest = &rest[read..];
        match result {
            CoderResult::InputEmpty => break,
            CoderResult::OutputFull => {
                // Grow and continue; the reserve above makes
                // this rare (only when the length estimate
                // was unavailable).
                out.reserve(rest.len().max(64));
            }
        }
    }
    if state.fatal && had_errors {
        // State resets on a fatal error; the next decode
        // starts fresh.
        return Err((
            "TypeError",
            "The encoded data was not valid for the encoding.".to_string(),
        ));
    }
    if stream {
        state.decoder = Some(decoder);
    }
    Ok(out)
}

/// Install `TextEncoder` / `TextDecoder`. Called from the
/// page, worker, and service-worker global installs.
pub fn install_text_encoding<'js>(ctx: &Ctx<'js>) -> Result<(), String> {
    let store: DecoderStore = Rc::new(RefCell::new(HashMap::new()));
    let next_id = Rc::new(Cell::new(1u64));
    let call = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              op: String,
              id: f64,
              label: String,
              // Bit flags (rquickjs closures cap at 8
              // params): 1 = fatal, 2 = ignoreBOM,
              // 4 = stream.
              flags: f64,
              data: Opt<TypedArray<'js, u8>>|
              -> rquickjs::Result<Object<'js>> {
            // SAFETY: as in `subtle` — the shim passes a
            // fresh copy it created in this call, and we
            // copy out before any JS runs again.
            let bytes: Vec<u8> = data
                .0
                .as_ref()
                .and_then(|a| unsafe { a.as_bytes() })
                .map(<[u8]>::to_vec)
                .unwrap_or_default();
            let out = Object::new(ctx.clone())?;
            let flags = flags as u32;
            let (fatal, ignore_bom, stream) =
                (flags & 1 != 0, flags & 2 != 0, flags & 4 != 0);
            let result = match op.as_str() {
                "new" => op_new_decoder(&store, &next_id, &label, fatal, ignore_bom)
                    .map(|(id, name)| (Some(id), Some(name), None)),
                "decode" => op_decode(&store, id as u64, &bytes, stream)
                    .map(|text| (None, None, Some(text))),
                other => Err((
                    "TypeError",
                    format!("unsupported text-encoding operation: {other}"),
                )),
            };
            match result {
                Ok((id, name, text)) => {
                    out.set("ok", true)?;
                    if let Some(id) = id {
                        out.set("id", id as f64)?;
                    }
                    if let Some(name) = name {
                        out.set("name", name)?;
                    }
                    if let Some(text) = text {
                        out.set("text", text)?;
                    }
                }
                Err((name, message)) => {
                    out.set("ok", false)?;
                    out.set("name", name)?;
                    out.set("message", message)?;
                }
            }
            Ok(out)
        },
    )
    .map_err(|e| format!("install text-encoding factory: {e}"))?;
    let reg = registry(ctx).map_err(|e| format!("registry: {e}"))?;
    reg.set("textEncodingCall", call)
        .map_err(|e| format!("install text-encoding factory: {e}"))?;
    ctx.eval::<(), _>(TEXT_ENCODING_SHIM)
        .map_err(|e| format!("install TextEncoder/TextDecoder: {e}"))?;
    Ok(())
}

/// The JS half: the two classes. Encoding is pure JS
/// (UTF-8 by code point, lone surrogates → U+FFFD);
/// decoding delegates to Rust.
const TEXT_ENCODING_SHIM: &str = r##"
(() => {
  const reg = globalThis[Symbol.for('pluto.registry')];
  const decoderIds = new WeakMap();
  const decoderMeta = new WeakMap();

  function call(op, id, label, fatal, ignoreBOM, stream, data) {
    const out = reg.textEncodingCall(
      op, id || 0, label || '',
      (fatal ? 1 : 0) | (ignoreBOM ? 2 : 0) | (stream ? 4 : 0),
      data || new Uint8Array(0));
    if (!out.ok) {
      if (out.name === 'RangeError') throw new RangeError(out.message);
      throw new TypeError(out.message);
    }
    return out;
  }

  // UTF-8 bytes for one code point (already surrogate-safe:
  // lone surrogates arrive here as 0xFFFD).
  function utf8Bytes(cp, out) {
    if (cp < 0x80) out.push(cp);
    else if (cp < 0x800) out.push(0xC0 | (cp >> 6), 0x80 | (cp & 0x3F));
    else if (cp < 0x10000)
      out.push(0xE0 | (cp >> 12), 0x80 | ((cp >> 6) & 0x3F), 0x80 | (cp & 0x3F));
    else
      out.push(0xF0 | (cp >> 18), 0x80 | ((cp >> 12) & 0x3F),
        0x80 | ((cp >> 6) & 0x3F), 0x80 | (cp & 0x3F));
  }

  const encoderBrand = new WeakSet();
  class TextEncoder {
    constructor() { encoderBrand.add(this); }
    get encoding() {
      if (!encoderBrand.has(this)) throw new TypeError('called on a non-TextEncoder object');
      return 'utf-8';
    }
    encode(input) {
      if (!encoderBrand.has(this)) throw new TypeError('called on a non-TextEncoder object');
      const str = input === undefined ? '' : String(input);
      const bytes = [];
      for (let i = 0; i < str.length; i++) {
        let cp = str.codePointAt(i);
        if (cp > 0xFFFF) i++;
        else if (cp >= 0xD800 && cp <= 0xDFFF) cp = 0xFFFD;
        utf8Bytes(cp, bytes);
      }
      return new Uint8Array(bytes);
    }
    encodeInto(source, destination) {
      if (!encoderBrand.has(this)) throw new TypeError('called on a non-TextEncoder object');
      if (!(destination instanceof Uint8Array))
        throw new TypeError('encodeInto: destination must be a Uint8Array');
      const str = String(source);
      let read = 0;
      let written = 0;
      while (read < str.length) {
        let cp = str.codePointAt(read);
        let units = 1;
        if (cp > 0xFFFF) units = 2;
        else if (cp >= 0xD800 && cp <= 0xDFFF) cp = 0xFFFD;
        const bytes = [];
        utf8Bytes(cp, bytes);
        if (written + bytes.length > destination.length) break;
        destination.set(bytes, written);
        written += bytes.length;
        read += units;
      }
      return { read, written };
    }
  }
  Object.defineProperty(TextEncoder.prototype, Symbol.toStringTag, { value: 'TextEncoder' });

  class TextDecoder {
    constructor(label, options) {
      const name = label === undefined ? 'utf-8' : String(label);
      const fatal = !!(options && options.fatal);
      const ignoreBOM = !!(options && options.ignoreBOM);
      const out = call('new', 0, name, fatal, ignoreBOM, false, null);
      decoderIds.set(this, out.id);
      decoderMeta.set(this, { encoding: out.name, fatal, ignoreBOM });
    }
    get encoding() { const m = decoderMeta.get(this); if (!m) throw new TypeError('called on a non-TextDecoder object'); return m.encoding; }
    get fatal() { const m = decoderMeta.get(this); if (!m) throw new TypeError('called on a non-TextDecoder object'); return m.fatal; }
    get ignoreBOM() { const m = decoderMeta.get(this); if (!m) throw new TypeError('called on a non-TextDecoder object'); return m.ignoreBOM; }
    decode(input, options) {
      const id = decoderIds.get(this);
      if (id === undefined) throw new TypeError('argument is not a TextDecoder');
      let bytes;
      if (input === undefined) bytes = new Uint8Array(0);
      else if (input instanceof ArrayBuffer) bytes = new Uint8Array(input.slice(0));
      else if (ArrayBuffer.isView(input))
        bytes = new Uint8Array(
          input.buffer.slice(input.byteOffset, input.byteOffset + input.byteLength));
      else throw new TypeError('decode: input must be a BufferSource');
      const stream = !!(options && options.stream);
      return call('decode', id, '', false, false, stream, bytes).text;
    }
  }
  Object.defineProperty(TextDecoder.prototype, Symbol.toStringTag, { value: 'TextDecoder' });

  globalThis.TextEncoder = TextEncoder;
  globalThis.TextDecoder = TextDecoder;
})();
"##;
