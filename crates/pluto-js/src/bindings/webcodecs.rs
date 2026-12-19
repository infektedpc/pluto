//! WebCodecs host (round R19).
//!
//! The JS surface lives in `webcodecs_family.js` (one
//! implementation verbatim in both engines). This module
//! owns the real codec state behind it, exactly like
//! OPFS (`opfs.rs`): the family talks to a host object
//! (`registry.webCodecsHost`) with one `call(kind, json)`
//! method; tok-js seeds the same shape over host op 1105
//! in `tok/dom_prelude.js`, dispatching into the same
//! [`dispatch`] here.
//!
//! What the host actually has (probed 2026-12-18):
//! pluto-media carries openh264 — H.264 decode for the
//! media element/MSE, and (R19) its encoder too. So
//! `avc1.*` VideoEncoder/VideoDecoder configs are real:
//! I420 frames encode to Annex B access units and Annex
//! B chunks decode back to I420 planes. The family does
//! the avcC / length-prefixed conversion in JS when the
//! config asks for `avc` format. No other video codec
//! exists in the tree (no VP8/VP9/AV1/HEVC encoder or
//! chunk decoder) and no raw-audio chunk codec either
//! (symphonia decodes containers for the media element,
//! which is not an AudioDecoder chunk host; PCM audio
//! codecs are pure-JS in the family). Those configs
//! answer `supported: false` in the family and never
//! reach this host — no fake frames, ever.
//!
//! Bytes cross as base64 inside the JSON (the subtle/OPFS
//! discipline: the ABI is UTF-8 strings). Codec instances
//! are keyed by a JS-minted id string; state is per realm
//! (QuickJS: one `Rc<RefCell<..>>` per install; tok-js:
//! thread-local, one realm per process, worker children
//! get their own).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use base64::Engine as _;
use rquickjs::{Ctx, Function, Object};

use crate::bindings::registry;

/// Live codec instances for one realm.
#[derive(Default)]
pub struct CodecState {
    encoders: HashMap<String, pluto_media::H264Encoder>,
    decoders: HashMap<String, pluto_media::H264Decoder>,
}

fn b64_encode(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn b64_decode(text: &str) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD
        .decode(text)
        .unwrap_or_default()
}

fn frame_json(frame: &pluto_ipc::VideoFrame) -> serde_json::Value {
    // Tight-packed I420 (plane strides trimmed): the
    // family constructs the VideoFrame directly from
    // these bytes, and the answer stays as small as
    // the frame allows (tok host copy-out retries
    // answers over 8192 bytes; see tok_host op 1105
    // answer cache).
    let (w, h) = (frame.width as usize, frame.height as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let mut i420 = Vec::with_capacity(w * h + 2 * cw * ch);
    for row in 0..h {
        let at = row * frame.y_stride as usize;
        i420.extend_from_slice(&frame.y[at..at + w]);
    }
    for plane in [&frame.u, &frame.v] {
        for row in 0..ch {
            let at = row * frame.uv_stride as usize;
            i420.extend_from_slice(&plane[at..at + cw]);
        }
    }
    serde_json::json!({
        "width": frame.width,
        "height": frame.height,
        "i420B64": b64_encode(&i420),
    })
}

fn err_json(message: String) -> String {
    serde_json::json!({ "ok": false, "error": message }).to_string()
}

/// One host call. `kind` selects the operation, the
/// request and answer are JSON strings (see module docs).
pub fn dispatch(state: &mut CodecState, kind: &str, request_json: &str) -> String {
    let value: serde_json::Value =
        serde_json::from_str(request_json).unwrap_or(serde_json::Value::Null);
    let id = value
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    match kind {
        "encConfigure" => {
            let width = value.get("width").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            let height = value.get("height").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            let bitrate = value.get("bitrate").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            let framerate = value
                .get("framerate")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0) as f32;
            match pluto_media::H264Encoder::new(width, height, bitrate, framerate) {
                Ok(encoder) => {
                    state.encoders.insert(id, encoder);
                    serde_json::json!({ "ok": true }).to_string()
                }
                Err(e) => err_json(e.to_string()),
            }
        }
        "encEncode" => {
            let Some(encoder) = state.encoders.get_mut(&id) else {
                return err_json("encoder is not configured".into());
            };
            let i420 = b64_decode(
                value
                    .get("i420B64")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default(),
            );
            let keyframe = value
                .get("keyFrame")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            match encoder.encode_i420(&i420, keyframe) {
                Ok(unit) => serde_json::json!({
                    "ok": true,
                    "dataB64": b64_encode(&unit.annexb),
                    "keyframe": unit.keyframe,
                })
                .to_string(),
                Err(e) => err_json(e.to_string()),
            }
        }
        "decConfigure" => match pluto_media::H264Decoder::new() {
            Ok(decoder) => {
                state.decoders.insert(id, decoder);
                serde_json::json!({ "ok": true }).to_string()
            }
            Err(e) => err_json(e.to_string()),
        },
        "decDecode" => {
            let Some(decoder) = state.decoders.get_mut(&id) else {
                return err_json("decoder is not configured".into());
            };
            let data = b64_decode(
                value
                    .get("dataB64")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default(),
            );
            match decoder.decode(&data, 0, 0.0, 0.0, true) {
                Ok(Some(frame)) => serde_json::json!({
                    "ok": true,
                    "frames": [frame_json(&frame)],
                })
                .to_string(),
                Ok(None) => serde_json::json!({ "ok": true, "frames": [] }).to_string(),
                Err(e) => err_json(e.to_string()),
            }
        }
        "decFlush" => {
            let Some(decoder) = state.decoders.get_mut(&id) else {
                return err_json("decoder is not configured".into());
            };
            let flushed = decoder.flush(0, 0.0, 0.0, true);
            // A flushed decoder restarts clean: the next
            // chunk must be a keyframe (the family
            // enforces that), matching a fresh decoder.
            if let Ok(fresh) = pluto_media::H264Decoder::new() {
                state.decoders.insert(id, fresh);
            }
            match flushed {
                Ok(frames) => serde_json::json!({
                    "ok": true,
                    "frames": frames.iter().map(frame_json).collect::<Vec<_>>(),
                })
                .to_string(),
                Err(e) => err_json(e.to_string()),
            }
        }
        "close" => {
            state.encoders.remove(&id);
            state.decoders.remove(&id);
            serde_json::json!({ "ok": true }).to_string()
        }
        _ => err_json(format!("unknown webcodecs host kind {kind}")),
    }
}

/// Install the `registry.webCodecsHost` object into a
/// realm (page, dedicated worker and service worker —
/// WebCodecs is exposed in all three). The family file
/// (api178 / tok prelude parts 35+) reads it from the
/// registry; tok-js seeds the same shape over host op
/// 1105 in `tok/dom_prelude.js`.
pub fn install_webcodecs_host(ctx: &Ctx<'_>) -> Result<(), String> {
    let reg = registry(ctx).map_err(|e| format!("registry: {e}"))?;
    let host = Object::new(ctx.clone()).map_err(|e| e.to_string())?;
    let state = Rc::new(RefCell::new(CodecState::default()));
    let call = Function::new(
        ctx.clone(),
        move |kind: String, request: String| -> String {
            dispatch(&mut state.borrow_mut(), &kind, &request)
        },
    )
    .map_err(|e| format!("webCodecsHost.call: {e}"))?;
    host.set("call", call)
        .map_err(|e| format!("webCodecsHost.call: {e}"))?;
    reg.set("webCodecsHost", host)
        .map_err(|e| format!("registry.webCodecsHost: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatch_round_trips_a_frame() {
        let mut state = CodecState::default();
        let answer = dispatch(
            &mut state,
            "encConfigure",
            r#"{"id":"e1","width":64,"height":48,"bitrate":500000,"framerate":30}"#,
        );
        assert!(answer.contains("\"ok\":true"), "{answer}");
        let mut i420 = vec![128u8; 64 * 48 + 2 * 32 * 24];
        i420[..64 * 48].fill(180);
        let request = serde_json::json!({
            "id": "e1",
            "i420B64": b64_encode(&i420),
            "keyFrame": true,
        });
        let answer = dispatch(&mut state, "encEncode", &request.to_string());
        let parsed: serde_json::Value = serde_json::from_str(&answer).unwrap();
        assert_eq!(parsed["ok"], true, "{answer}");
        assert_eq!(parsed["keyframe"], true);
        let annexb = parsed["dataB64"].as_str().unwrap().to_string();
        assert!(!b64_decode(&annexb).is_empty());

        let answer = dispatch(&mut state, "decConfigure", r#"{"id":"d1"}"#);
        assert!(answer.contains("\"ok\":true"), "{answer}");
        let request = serde_json::json!({ "id": "d1", "dataB64": annexb });
        let answer = dispatch(&mut state, "decDecode", &request.to_string());
        let parsed: serde_json::Value = serde_json::from_str(&answer).unwrap();
        assert_eq!(parsed["ok"], true, "{answer}");
        let frames = parsed["frames"].as_array().unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0]["width"], 64);
        assert_eq!(frames[0]["height"], 48);
        // Second (delta) frame decodes too.
        let request = serde_json::json!({
            "id": "e1",
            "i420B64": b64_encode(&i420),
            "keyFrame": false,
        });
        let answer = dispatch(&mut state, "encEncode", &request.to_string());
        let parsed: serde_json::Value = serde_json::from_str(&answer).unwrap();
        assert_eq!(parsed["ok"], true, "{answer}");
        let annexb2 = parsed["dataB64"].as_str().unwrap().to_string();
        let request = serde_json::json!({ "id": "d1", "dataB64": annexb2 });
        let answer = dispatch(&mut state, "decDecode", &request.to_string());
        let parsed: serde_json::Value = serde_json::from_str(&answer).unwrap();
        assert_eq!(parsed["ok"], true, "{answer}");
        // Exact captured roundtrip chunks (R19
        // differential fixture) decode in sequence.
        let mut state2 = CodecState::default();
        dispatch(&mut state2, "decConfigure", r#"{"id":"dx"}"#);
        for data in [
            "AAAAAWdCwA2MaEcgHhEI1AAAAAFozjyAAAAAAWW4AAQJ///4IooAAgE+OAAICMcAAQdJMVk5OsVrrrrrrrw=",
            "AAAAAWHgAH5An+FIoABuKAAbigAG4oABuKAAbigAG4oABuKAAbigAG4oABuKAAbigAG4oABuKAAbigAG4oABuOAAIU0cAAQjcT4nxPnvP5/P55M/n8/g",
        ] {
            let request = serde_json::json!({ "id": "dx", "dataB64": data });
            let answer = dispatch(&mut state2, "decDecode", &request.to_string());
            let parsed: serde_json::Value = serde_json::from_str(&answer).unwrap();
            assert_eq!(parsed["ok"], true, "{answer}");
        }
        // Full JS roundtrip sequence in one state:
        // encode red then blue, decode both.
        let mut state3 = CodecState::default();
        dispatch(
            &mut state3,
            "encConfigure",
            r#"{"id":"e9","width":64,"height":48,"bitrate":500000,"framerate":30}"#,
        );
        let mut chunks = Vec::new();
        for (y, u, v) in [(76u8, 85u8, 255u8), (29, 255, 107)] {
            let mut frame = vec![u; 64 * 48 + 2 * 32 * 24];
            frame[..64 * 48].fill(y);
            frame[64 * 48 + 32 * 24..].fill(v);
            let request = serde_json::json!({
                "id": "e9", "i420B64": b64_encode(&frame),
                "keyFrame": chunks.is_empty(),
            });
            let answer = dispatch(&mut state3, "encEncode", &request.to_string());
            let parsed: serde_json::Value = serde_json::from_str(&answer).unwrap();
            assert_eq!(parsed["ok"], true, "{answer}");
            chunks.push(parsed["dataB64"].as_str().unwrap().to_string());
        }
        dispatch(&mut state3, "decConfigure", r#"{"id":"d9"}"#);
        for data in &chunks {
            let request = serde_json::json!({ "id": "d9", "dataB64": data });
            let answer = dispatch(&mut state3, "decDecode", &request.to_string());
            let parsed: serde_json::Value = serde_json::from_str(&answer).unwrap();
            assert_eq!(parsed["ok"], true, "{answer}");
            assert_eq!(parsed["frames"].as_array().unwrap().len(), 1);
        }
        // Repeat in a second fresh state (the
        // differential runs QuickJS then tok-js in one
        // process).
        let mut state4 = CodecState::default();
        dispatch(&mut state4, "decConfigure", r#"{"id":"d10"}"#);
        for data in &chunks {
            let request = serde_json::json!({ "id": "d10", "dataB64": data });
            let answer = dispatch(&mut state4, "decDecode", &request.to_string());
            let parsed: serde_json::Value = serde_json::from_str(&answer).unwrap();
            assert_eq!(parsed["ok"], true, "{answer}");
        }
        // Unconfigured ids error honestly.
        let answer = dispatch(&mut state, "encEncode", r#"{"id":"nope"}"#);
        assert!(answer.contains("\"ok\":false"), "{answer}");
    }
}
