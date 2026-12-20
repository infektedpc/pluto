//! Stage 5b host completion: the Rust host behind
//! `registry.hostCompletion` — clipboard, realtime
//! WebAudio sink, and `createImageBitmap` image decode.
//!
//! One `call(kind, requestJson) -> answerJson` object, the
//! webcodecs/opfs discipline: QuickJS installs it here,
//! tok-js seeds the same shape over host op 1111 in
//! `tok/dom_prelude.js`, both dispatching into [`dispatch`].
//! The JS surfaces live in the family files
//! (selection_family.js clipboard/execCommand,
//! webaudio_family.js realtime pump,
//! file_payment_family.js createImageBitmap).
//!
//! # Clipboard
//!
//! No `arboard` (or any clipboard crate) is in the lockfile
//! or the offline registry cache, so the backend is the
//! platform command every Linux desktop already ships —
//! `wl-copy`/`wl-paste` on Wayland, `xclip`/`xsel` on X11,
//! `pbcopy`/`pbpaste` on macOS — spawned directly (no
//! shell, fixed argv, text on stdin/stdout). When no
//! command exists or it fails (headless sandbox, no
//! display), an in-process memory clipboard is the honest
//! fallback: copy/paste then work inside Pluto, the
//! backend name in the answer says `memory`, and the first
//! fallback is logged to stderr once. `PLUTO_CLIPBOARD=
//! memory` forces the fallback (tests, kiosk builds).
//!
//! # Realtime audio
//!
//! Each AudioContext id owns a `pluto_media` sink:
//! `CpalSink` when a device opens, `NullSink` otherwise
//! (counting written frames, `available: false` in the
//! answer so the family can report `interrupted` honestly
//! instead of faking a device). The family renders the
//! graph in JS quanta (the offline renderer) and pushes
//! interleaved f32 samples here; they are converted to
//! i16 PCM for the sink.
//!
//! # Image decode
//!
//! JPEG/GIF/WebP/PNG/BMP/ICO decode through the workspace
//! `image` crate (already in the lock via pluto-paint /
//! pluto-engine, features png/jpeg/gif/webp/ico/bmp).
//! SVG has no `image`-crate decoder: it routes through
//! the caller's decoder seam (`DomHost::decode_image_rgba`,
//! implemented by the engine over `pluto_paint::
//! decode_image`, which rasterises SVG with Pluto's own
//! SVG stack — resvg/usvg are deliberately not deps).
//! The seam is tried first for every format so EXIF
//! orientation handling matches the `<img>` pipeline;
//! the `image` crate is the no-host fallback.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Write as _;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use base64::Engine as _;
use pluto_media::{AudioSink, CpalSink, NullSink};
use rquickjs::{Ctx, Function, Object};

use crate::bindings::{BindingState, registry};

/// Per-realm host state: live realtime-audio sinks by
/// AudioContext id.
#[derive(Default)]
pub struct HostCompletionState {
    audio: HashMap<String, AudioEntry>,
}

struct AudioEntry {
    sink: Box<dyn AudioSink>,
    /// Interleaved frames accepted (the null-sink count
    /// tests assert on; also reported for real devices).
    frames_written: u64,
    channels: u16,
}

fn b64_encode(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn b64_decode(text: &str) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD
        .decode(text)
        .unwrap_or_default()
}

fn err_json(message: impl Into<String>) -> String {
    serde_json::json!({ "ok": false, "error": message.into() }).to_string()
}

// --- clipboard -------------------------------------------------

static MEMORY_CLIPBOARD: Mutex<Option<String>> = Mutex::new(None);
static FALLBACK_LOGGED: AtomicBool = AtomicBool::new(false);

fn memory_clipboard() -> std::sync::MutexGuard<'static, Option<String>> {
    MEMORY_CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner())
}

fn log_fallback_once(reason: &str) {
    if !FALLBACK_LOGGED.swap(true, Ordering::Relaxed) {
        eprintln!(
            "[pluto] clipboard: {reason}; using in-process memory clipboard \
             (copy/paste work inside Pluto only)"
        );
    }
}

/// Candidate (write argv, read argv) pairs for this
/// platform/session, best first.
fn clipboard_commands() -> Vec<(&'static str, Vec<&'static str>, Vec<&'static str>)> {
    if std::env::var_os("PLUTO_CLIPBOARD").is_some_and(|v| v == "memory") {
        return Vec::new();
    }
    let mut out = Vec::new();
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        out.push((
            "wl-copy",
            vec!["wl-copy", "--type", "text/plain;charset=utf-8"],
            vec![
                "wl-paste",
                "--no-newline",
                "--type",
                "text/plain;charset=utf-8",
            ],
        ));
    }
    if std::env::var_os("DISPLAY").is_some() {
        out.push((
            "xclip",
            vec!["xclip", "-selection", "clipboard", "-i"],
            vec!["xclip", "-selection", "clipboard", "-o"],
        ));
        out.push((
            "xsel",
            vec!["xsel", "--clipboard", "--input"],
            vec!["xsel", "--clipboard", "--output"],
        ));
    }
    if cfg!(target_os = "macos") {
        out.push(("pbcopy", vec!["pbcopy"], vec!["pbpaste"]));
    }
    out
}

fn run_clipboard_write(argv: &[&str], text: &str) -> bool {
    let Ok(mut child) = Command::new(argv[0])
        .args(&argv[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes());
        // Close stdin: wl-copy/xclip read to EOF before
        // forking their holder process.
        drop(stdin);
    }
    // wl-copy/xclip fork a holder process and the parent
    // exits promptly; a command that does not exit quickly
    // is treated as failed rather than hanging the tab.
    for _ in 0..100 {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(10)),
            Err(_) => return false,
        }
    }
    let _ = child.kill();
    false
}

fn run_clipboard_read(argv: &[&str]) -> Option<String> {
    let output = Command::new(argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Write text; returns the backend that took it.
fn clipboard_write(text: &str) -> &'static str {
    for (name, write_argv, _) in clipboard_commands() {
        if run_clipboard_write(&write_argv, text) {
            // Mirror into memory so a later read in a
            // session whose command vanished still answers.
            *memory_clipboard() = Some(text.to_string());
            return name;
        }
    }
    log_fallback_once("no wl-copy/xclip/xsel/pbcopy backend answered");
    *memory_clipboard() = Some(text.to_string());
    "memory"
}

/// Read text; returns (text, backend).
fn clipboard_read() -> (String, &'static str) {
    for (name, _, read_argv) in clipboard_commands() {
        if let Some(text) = run_clipboard_read(&read_argv) {
            return (text, name);
        }
    }
    log_fallback_once("no wl-paste/xclip/xsel/pbpaste backend answered");
    (memory_clipboard().clone().unwrap_or_default(), "memory")
}

// --- image decode ----------------------------------------------

/// Decode via the workspace `image` crate (no SVG).
fn decode_image_crate(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let rgba = reader.decode().ok()?.to_rgba8();
    let (width, height) = rgba.dimensions();
    if width == 0 || height == 0 {
        return None;
    }
    Some((width, height, rgba.into_raw()))
}

fn looks_like_svg(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(1024)];
    let text = String::from_utf8_lossy(head);
    let trimmed = text.trim_start_matches('\u{feff}').trim_start();
    trimmed.starts_with("<svg") || (trimmed.starts_with("<?xml") && trimmed.contains("<svg"))
}

// --- dispatch ----------------------------------------------------

/// One host call. `image_decoder` is the engine seam
/// (`DomHost::decode_image_rgba`); pass `&|_| None` when
/// no host is attached.
pub fn dispatch(
    state: &mut HostCompletionState,
    kind: &str,
    request_json: &str,
    image_decoder: &dyn Fn(&[u8]) -> Option<(u32, u32, Vec<u8>)>,
) -> String {
    let value: serde_json::Value =
        serde_json::from_str(request_json).unwrap_or(serde_json::Value::Null);
    let id = value
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    match kind {
        "clipboardWrite" => {
            let text = value.get("text").and_then(|v| v.as_str()).unwrap_or("");
            let backend = clipboard_write(text);
            serde_json::json!({ "ok": true, "backend": backend }).to_string()
        }
        "clipboardRead" => {
            let (text, backend) = clipboard_read();
            serde_json::json!({ "ok": true, "text": text, "backend": backend }).to_string()
        }
        "audioOpen" => {
            let sample_rate = value
                .get("sampleRate")
                .and_then(|v| v.as_u64())
                .unwrap_or(44_100) as u32;
            let channels = value
                .get("channels")
                .and_then(|v| v.as_u64())
                .unwrap_or(2)
                .clamp(1, 2) as u16;
            let sink: Box<dyn AudioSink> = match CpalSink::try_new(sample_rate, channels) {
                Some(sink) => Box::new(sink),
                None => Box::new(NullSink::new(sample_rate, channels)),
            };
            let available = sink.available();
            let device_rate = sink.sample_rate();
            state.audio.insert(
                id,
                AudioEntry {
                    sink,
                    frames_written: 0,
                    channels,
                },
            );
            serde_json::json!({
                "ok": true,
                "available": available,
                "backend": if available { "cpal" } else { "null" },
                "sampleRate": device_rate,
            })
            .to_string()
        }
        "audioWrite" => {
            let Some(entry) = state.audio.get_mut(&id) else {
                return err_json("audioWrite: unknown AudioContext id");
            };
            let samples: Vec<i16> = value
                .get("samples")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .map(|v| {
                            let f = v.as_f64().unwrap_or(0.0).clamp(-1.0, 1.0);
                            (f * i16::MAX as f64) as i16
                        })
                        .collect()
                })
                .unwrap_or_default();
            entry.frames_written += (samples.len() / entry.channels.max(1) as usize) as u64;
            entry.sink.write_pcm(&samples);
            serde_json::json!({
                "ok": true,
                "available": entry.sink.available(),
                "framesWritten": entry.frames_written,
            })
            .to_string()
        }
        "audioState" => {
            let action = value.get("action").and_then(|v| v.as_str()).unwrap_or("");
            if action == "close" {
                let removed = state.audio.remove(&id);
                return serde_json::json!({
                    "ok": true,
                    "framesWritten": removed.map(|e| e.frames_written).unwrap_or(0),
                })
                .to_string();
            }
            let Some(entry) = state.audio.get_mut(&id) else {
                return err_json("audioState: unknown AudioContext id");
            };
            match action {
                "play" => entry.sink.play(),
                "pause" => entry.sink.pause(),
                _ => return err_json(format!("audioState: unknown action {action}")),
            }
            serde_json::json!({
                "ok": true,
                "available": entry.sink.available(),
                "framesWritten": entry.frames_written,
            })
            .to_string()
        }
        "imageDecode" => {
            let bytes = b64_decode(value.get("dataB64").and_then(|v| v.as_str()).unwrap_or(""));
            if bytes.is_empty() {
                return err_json("createImageBitmap: empty image data");
            }
            let decoded = image_decoder(&bytes).or_else(|| decode_image_crate(&bytes));
            match decoded {
                Some((width, height, rgba)) => serde_json::json!({
                    "ok": true,
                    "width": width,
                    "height": height,
                    "dataB64": b64_encode(&rgba),
                })
                .to_string(),
                None if looks_like_svg(&bytes) => err_json(
                    "createImageBitmap: SVG decode needs the engine image host, \
                     which is not attached in this realm",
                ),
                None => err_json("createImageBitmap: the source image could not be decoded"),
            }
        }
        _ => err_json(format!("hostCompletion: unknown kind {kind}")),
    }
}

/// Install `registry.hostCompletion` into a QuickJS realm.
/// The image seam resolves the attached `DomHost` at call
/// time (the opfs discipline: the host may attach after
/// realm creation).
pub fn install_host_completion<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
) -> Result<(), String> {
    let reg = registry(ctx).map_err(|e| format!("registry: {e}"))?;
    let host = Object::new(ctx.clone()).map_err(|e| e.to_string())?;
    let state = Rc::new(RefCell::new(HostCompletionState::default()));
    let bindings = Rc::clone(bindings);
    let call = Function::new(
        ctx.clone(),
        move |kind: String, request_json: String| -> String {
            let bindings = Rc::clone(&bindings);
            let decoder = move |bytes: &[u8]| {
                let host = bindings.borrow().host.clone()?;
                let decoded = host.borrow_mut().decode_image_rgba(bytes);
                decoded
            };
            dispatch(&mut state.borrow_mut(), &kind, &request_json, &decoder)
        },
    )
    .map_err(|e| format!("hostCompletion.call: {e}"))?;
    host.set("call", call)
        .map_err(|e| format!("hostCompletion.call: {e}"))?;
    reg.set("hostCompletion", host)
        .map_err(|e| format!("registry.hostCompletion: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // The memory clipboard is process-global; serialize the
    // clipboard tests and force the memory backend so a
    // developer machine's real clipboard is never touched.
    static CLIP_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn clipboard_memory_fallback_round_trips() {
        let _guard = CLIP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: test-only env set; other tests in this
        // module do not read PLUTO_CLIPBOARD concurrently
        // (CLIP_LOCK) and no other module reads it.
        unsafe { std::env::set_var("PLUTO_CLIPBOARD", "memory") };
        let mut state = HostCompletionState::default();
        let answer = dispatch(
            &mut state,
            "clipboardWrite",
            r#"{"text":"stage 5b clipboard"}"#,
            &|_| None,
        );
        assert!(answer.contains("\"backend\":\"memory\""), "{answer}");
        let answer = dispatch(&mut state, "clipboardRead", "{}", &|_| None);
        assert!(answer.contains("stage 5b clipboard"), "{answer}");
        unsafe { std::env::remove_var("PLUTO_CLIPBOARD") };
    }

    #[test]
    fn audio_null_sink_counts_written_frames() {
        let mut state = HostCompletionState::default();
        let answer = dispatch(
            &mut state,
            "audioOpen",
            r#"{"id":"ctx1","sampleRate":44100,"channels":2}"#,
            &|_| None,
        );
        // Sandbox: no device => null backend, available
        // false. On a machine with a device: cpal/true.
        // Either way the write path must count frames.
        assert!(answer.contains("\"ok\":true"), "{answer}");
        let samples: Vec<f64> = (0..256).map(|i| (i as f64 / 256.0) - 0.5).collect();
        let request = serde_json::json!({ "id": "ctx1", "samples": samples }).to_string();
        let answer = dispatch(&mut state, "audioWrite", &request, &|_| None);
        assert!(answer.contains("\"framesWritten\":128"), "{answer}");
        let answer = dispatch(
            &mut state,
            "audioState",
            r#"{"id":"ctx1","action":"close"}"#,
            &|_| None,
        );
        assert!(answer.contains("\"framesWritten\":128"), "{answer}");
    }

    #[test]
    fn image_decode_jpeg_gif_webp_via_image_crate() {
        // 2x2 RGBA encoded to each format with the same
        // crate the decoder uses; the point is the dispatch
        // + format coverage, not codec correctness (the
        // crate's own tests own that).
        let img = image::RgbaImage::from_fn(2, 2, |x, y| {
            image::Rgba([(x * 120) as u8, (y * 120) as u8, 200, 255])
        });
        for format in [
            image::ImageFormat::Jpeg,
            image::ImageFormat::Gif,
            image::ImageFormat::WebP,
            image::ImageFormat::Png,
            image::ImageFormat::Bmp,
        ] {
            let mut bytes = std::io::Cursor::new(Vec::new());
            image::DynamicImage::ImageRgba8(img.clone())
                .write_to(&mut bytes, format)
                .unwrap_or_else(|e| panic!("encode {format:?}: {e}"));
            let request = serde_json::json!({
                "dataB64": b64_encode(bytes.get_ref()),
            })
            .to_string();
            let mut state = HostCompletionState::default();
            let answer = dispatch(&mut state, "imageDecode", &request, &|_| None);
            let parsed: serde_json::Value = serde_json::from_str(&answer).unwrap();
            assert_eq!(parsed["ok"], true, "{format:?}: {answer}");
            assert_eq!(parsed["width"], 2, "{format:?}");
            assert_eq!(parsed["height"], 2, "{format:?}");
            assert_eq!(b64_decode(parsed["dataB64"].as_str().unwrap()).len(), 16);
        }
        // SVG without the engine seam: honest error, and
        // with a seam the seam's pixels come back.
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4"><rect width="4" height="4" fill="red"/></svg>"#;
        let request = serde_json::json!({ "dataB64": b64_encode(svg) }).to_string();
        let mut state = HostCompletionState::default();
        let answer = dispatch(&mut state, "imageDecode", &request, &|_| None);
        assert!(answer.contains("SVG decode needs"), "{answer}");
        let answer = dispatch(&mut state, "imageDecode", &request, &|_| {
            Some((4, 4, vec![255, 0, 0, 255].repeat(16)))
        });
        assert!(answer.contains("\"width\":4"), "{answer}");
    }
}
