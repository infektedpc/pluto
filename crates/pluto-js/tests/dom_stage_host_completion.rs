//! Stage 5b host-completion differential tests:
//! clipboard backend + execCommand, realtime AudioContext
//! sink/analyser, media playbackRate + MediaSession
//! dispatch, createImageBitmap JPEG/GIF/WebP/SVG. Same
//! scripts in QuickJS and tok-js, identical output, and
//! the output must contain the working-feature markers
//! (identical-but-broken does not pass).

use std::sync::Mutex;

use pluto_js::{EvalKind, JsEngine, JsValue, RealmConfig, TabJs, TokJsRealm};

static LOCK: Mutex<()> = Mutex::new(());

fn realm() -> (std::sync::MutexGuard<'static, ()>, TokJsRealm) {
    let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    (guard, TokJsRealm::new().expect("claim tok-js realm"))
}

const DIFF_DOC: &str = "<!doctype html><html><head><title>Test Page</title></head><body><div id=a>hello <b id=b>bold</b> world</div><input id=i value='hello world'><textarea id=t></textarea><video id=v><track kind=captions label=English srclang=en default src='data:text/vtt,WEBVTT%0A%0A00:00.000%20--%3E%2000:05.000%0AHello%20captions'></video></body></html>";

fn diff_host() -> pluto_js::bindings::test_host::TestHost {
    pluto_js::bindings::test_host::TestHost::from_html(DIFF_DOC)
}

/// Origin so URLPattern/URL base resolution matches; fetch
/// always fails (no network in these scripts).
struct OriginBackend;
impl pluto_js::bindings::fetch::FetchBackend for OriginBackend {
    fn document_origin(&self) -> Option<pluto_ipc::Origin> {
        Some(pluto_ipc::Origin::from_url("https://example.com/"))
    }
    fn start_fetch(
        &self,
        request: pluto_js::bindings::fetch::FetchRequest,
        done: std::sync::mpsc::Sender<pluto_js::bindings::fetch::FetchCompletion>,
    ) {
        let _ = done.send(pluto_js::bindings::fetch::FetchCompletion {
            id: request.id,
            result: Err(pluto_js::bindings::fetch::FetchError::Network(
                "no network".into(),
            )),
        });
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
    tab.set_fetch_backend(std::sync::Arc::new(OriginBackend));
    let value = tab
        .eval_value(&diff_wrap(script))
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    let console = tab.take_console_lines();
    format!("{value:?}|{console:?}")
}

fn tok_setup(realm: &mut TokJsRealm) {
    realm.set_dom_host(Box::new(diff_host()));
    realm.set_fetch_backend(std::sync::Arc::new(OriginBackend));
    realm.set_visible(true);
    realm.take_script_errors();
    realm.take_console_lines();
    realm.reset_observers_custom_elements_selection();
    let _ = realm.eval_expr("__plutoResetStageL()");
}

fn tok_teardown(realm: &mut TokJsRealm) {
    realm.set_virtual_clock(false);
    realm.reset_timers();
    realm.reset_observers_custom_elements_selection();
    let _ = realm.eval_expr("__plutoResetStageL()");
    realm.clear_fetch_backend();
    realm.clear_dom_host();
}

fn diff_tok(realm: &mut TokJsRealm, script: &str) -> String {
    tok_setup(realm);
    realm.set_virtual_clock(false);
    let value = realm
        .eval_expr(&diff_wrap(script))
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    let console = realm.take_console_lines();
    tok_teardown(realm);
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
    tab.set_fetch_backend(std::sync::Arc::new(OriginBackend));
    let _ = tab.eval_script(&diff_async_wrap(script), "diff.js");
    let idle = tab.run_until_idle();
    let value = tab
        .eval_value("__diffOut.join('|')")
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    // script_errors first: take_console_lines drains them
    // into ("error", ...) console lines.
    let errors = tab.script_errors().len();
    let console = tab.take_console_lines();
    format!(
        "{value:?}|{:?}|errors={errors}|idle_ok={}",
        normalize_console(console),
        idle.is_ok()
    )
}

fn diff_async_tok(realm: &mut TokJsRealm, script: &str) -> String {
    tok_setup(realm);
    realm.set_virtual_clock(true);
    let _ = realm.eval(EvalKind::Classic, &diff_async_wrap(script), "diff.js");
    let _ = realm.script_task_checkpoint();
    let idle = realm.run_until_idle();
    let value = realm
        .eval_expr("__diffOut.join('|')")
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    let errors = realm.take_script_errors().len();
    let console = realm.take_console_lines();
    tok_teardown(realm);
    format!(
        "{value:?}|{:?}|errors={errors}|idle_ok={}",
        normalize_console(console),
        idle.is_ok()
    )
}

fn run_differential(
    realm: &mut TokJsRealm,
    scripts: &[(&str, &str)],
    mode: u8, // 0 sync, 1 async
) -> Vec<(String, String, String)> {
    let mut mismatches = Vec::new();
    for (name, script) in scripts {
        let (quick, tok) = match mode {
            1 => (diff_async_quick(script), diff_async_tok(realm, script)),
            _ => (diff_quick(script), diff_tok(realm, script)),
        };
        if quick != tok {
            mismatches.push((name.to_string(), quick, tok));
        }
    }
    mismatches
}

fn report(label: &str, total: usize, mismatches: &[(String, String, String)]) {
    if mismatches.is_empty() {
        eprintln!("host-completion {label}: {total}/{total} identical");
        return;
    }
    let mut msg = format!("{} {label} mismatches of {total}:", mismatches.len());
    for (name, quick, tok) in mismatches {
        msg.push_str(&format!("\n--- {name}\nquick: {quick}\ntok:   {tok}"));
    }
    panic!("{msg}");
}

const ASYNC: &[(&str, &str, &str)] = &[
    (
        "clipboard-host",
        r##"
      (async function () {
        await navigator.clipboard.writeText("stage5b");
        var text = await navigator.clipboard.readText();
        T("roundtrip", function () { return text; });
        var items = await navigator.clipboard.read();
        T("read-items", function () {
          return items.length + ":" + items[0].types.join(",");
        });
        var blob = await items[0].getType("text/plain");
        var blobText = await blob.text();
        T("read-blob", function () { return blobText; });
        await navigator.clipboard.write([
          new ClipboardItem({ "text/plain": "written-item" })
        ]);
        var written = await navigator.clipboard.readText();
        T("write-item", function () { return written; });
        var status = await navigator.permissions.query({
          name: "clipboard-write"
        });
        T("permission", function () { return status.state; });
        var input = document.getElementById("i");
        input.focus();
        input.selectionStart = 0;
        input.selectionEnd = 5;
        T("supported", function () {
          return ["copy", "cut", "paste", "selectAll",
            "bogus"].map(function (c) {
              return document.queryCommandSupported(c);
            }).join(",");
        });
        T("enabled-copy", function () {
          return document.queryCommandEnabled("copy");
        });
        T("exec-copy", function () {
          return document.execCommand("copy");
        });
        var copied = await navigator.clipboard.readText();
        T("copied", function () { return copied; });
        var area = document.getElementById("t");
        area.focus();
        area.selectionStart = 0;
        area.selectionEnd = 0;
        T("exec-paste", function () {
          return document.execCommand("paste") + ":" +
            area.value;
        });
        input.focus();
        input.selectionStart = 0;
        input.selectionEnd = 5;
        T("exec-cut", function () {
          return document.execCommand("cut") + ":" +
            input.value;
        });
        var cut = await navigator.clipboard.readText();
        T("cut-clipboard", function () { return cut; });
      })().catch(function (e) {
        T("clipboard-error", function () {
          return e.name + ":" + e.message;
        });
      });
    "##,
        "roundtrip:stage5b",
    ),
    (
        "webaudio-realtime",
        r##"
      var ctx = new AudioContext({ sampleRate: 44100 });
      var osc = ctx.createOscillator();
      osc.frequency.value = 440;
      var analyser = ctx.createAnalyser();
      osc.connect(analyser);
      analyser.connect(ctx.destination);
      osc.start();
      ctx.resume().then(function () {
        T("state", function () {
          return ctx.state === "running" ||
            ctx.state === "interrupted"
            ? "live" : ctx.state;
        });
        return new Promise(function (resolve) {
          setTimeout(resolve, 90);
        });
      }).then(function () {
        var data = new Float32Array(analyser.fftSize);
        analyser.getFloatTimeDomainData(data);
        var peak = 0;
        for (var i = 0; i < data.length; i++) {
          peak = Math.max(peak, Math.abs(data[i]));
        }
        T("analyser-peak", function () {
          return peak > 0.1 ? "signal" : "silent:" + peak;
        });
        T("clock", function () {
          return ctx.currentTime > 0 ? "advancing" : "frozen";
        });
        return ctx.suspend();
      }).then(function () {
        T("suspended", function () { return ctx.state; });
        return ctx.close();
      }).then(function () {
        T("closed", function () { return ctx.state; });
      }).catch(function (e) {
        T("audio-error", function () {
          return e.name + ":" + e.message;
        });
      });
    "##,
        "analyser-peak:signal",
    ),
    (
        "media-rate-session",
        r##"
      var v = document.getElementById("v");
      var rates = [];
      v.addEventListener("ratechange", function () {
        rates.push(v.playbackRate);
      });
      T("rate-default", function () { return v.playbackRate; });
      v.playbackRate = 2;
      T("rate-2", function () { return v.playbackRate; });
      v.playbackRate = 100;
      T("rate-clamped", function () { return v.playbackRate; });
      v.playbackRate = 1;
      var actions = [];
      navigator.mediaSession.setActionHandler("play",
        function (detail) { actions.push(detail.action); });
      navigator.mediaSession.setActionHandler("seekto",
        function (detail) {
          actions.push(detail.action + "@" + detail.seekTime);
        });
      T("dispatch-handler", function () {
        return __plutoMediaSessionDispatch("play", {});
      });
      T("dispatch-seekto", function () {
        return __plutoMediaSessionDispatch("seekto",
          { seekTime: 12 });
      });
      T("actions", function () { return actions.join(","); });
      navigator.mediaSession.setActionHandler("pause", null);
      T("dispatch-default-pause", function () {
        return __plutoMediaSessionDispatch("pause", {}) +
          ":" + v.paused + ":" +
          navigator.mediaSession.playbackState;
      });
      T("dispatch-bogus", function () {
        return __plutoMediaSessionDispatch("bogus", {});
      });
      var tracks = v.textTracks;
      T("track-mode", function () {
        return tracks.length + ":" +
          (tracks[0] ? tracks[0].mode + ":" +
            tracks[0].kind : "none");
      });
      if (tracks[0]) {
        tracks[0].mode = "hidden";
        T("track-hidden", function () {
          return tracks[0].mode;
        });
        tracks[0].mode = "showing";
      }
      Promise.resolve().then(function () {
        T("ratechange-events", function () {
          return rates.join(",");
        });
      });
    "##,
        "actions:play,seekto@12",
    ),
    (
        "image-bitmap-formats",
        r##"
      function bytes(b64) {
        var raw = atob(b64);
        var out = new Uint8Array(raw.length);
        for (var i = 0; i < raw.length; i++) {
          out[i] = raw.charCodeAt(i);
        }
        return out;
      }
      var formats = [
        ["jpeg", "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAgGBgcGBQgHBwcJCQgKDBQNDAsLDBkSEw8UHRofHh0aHBwgJC4nICIsIxwcKDcpLDAxNDQ0Hyc5PTgyPC4zNDL/2wBDAQkJCQwLDBgNDRgyIRwhMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjL/wAARCAADAAQDASIAAhEBAxEB/8QAHwAAAQUBAQEBAQEAAAAAAAAAAAECAwQFBgcICQoL/8QAtRAAAgEDAwIEAwUFBAQAAAF9AQIDAAQRBRIhMUEGE1FhByJxFDKBkaEII0KxwRVS0fAkM2JyggkKFhcYGRolJicoKSo0NTY3ODk6Q0RFRkdISUpTVFVWV1hZWmNkZWZnaGlqc3R1dnd4eXqDhIWGh4iJipKTlJWWl5iZmqKjpKWmp6ipqrKztLW2t7i5usLDxMXGx8jJytLT1NXW19jZ2uHi4+Tl5ufo6erx8vP09fb3+Pn6/8QAHwEAAwEBAQEBAQEBAQAAAAAAAAECAwQFBgcICQoL/8QAtREAAgECBAQDBAcFBAQAAQJ3AAECAxEEBSExBhJBUQdhcRMiMoEIFEKRobHBCSMzUvAVYnLRChYkNOEl8RcYGRomJygpKjU2Nzg5OkNERUZHSElKU1RVVldYWVpjZGVmZ2hpanN0dXZ3eHl6goOEhYaHiImKkpOUlZaXmJmaoqOkpaanqKmqsrO0tba3uLm6wsPExcbHyMnK0tPU1dbX2Nna4uPk5ebn6Onq8vP09fb3+Pn6/9oADAMBAAIRAxEAPwDkKKKK8U/TD//Z"],
        ["gif", "R0lGODdhBAADAIEAAMgeHgAAAAAAAAAAACwAAAAABAADAAAICAABCBxIUGBAADs="],
        ["webp", "UklGRjoAAABXRUJQVlA4IC4AAACwAQCdASoEAAMAAUAmJaACdLoABDAAAP7x3I/4DdfFtMv/vYL/3YL/3YL/WwAA"],
        ["svg", "PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHdpZHRoPSI0IiBoZWlnaHQ9IjMiPjxyZWN0IHdpZHRoPSI0IiBoZWlnaHQ9IjMiIGZpbGw9InJnYigyMDAsMzAsMzApIi8+PC9zdmc+"]
      ];
      var chain = Promise.resolve();
      formats.forEach(function (entry) {
        chain = chain.then(function () {
          return createImageBitmap(new Blob(
            [bytes(entry[1])])).then(function (bitmap) {
            T(entry[0], function () {
              return bitmap.width + "x" + bitmap.height;
            });
            bitmap.close();
          }, function (e) {
            T(entry[0], function () {
              return "reject:" + e.name + ":" + e.message;
            });
          });
        });
      });
      chain.then(function () {
        return createImageBitmap(new Blob(
          [bytes("aGVsbG8=")]));
      }).then(function () {
        T("garbage", function () { return "resolved"; });
      }, function (e) {
        T("garbage", function () { return "reject:" + e.name; });
      });
    "##,
        "svg:4x3",
    ),
];

#[test]
fn host_completion_async_differential() {
    // Force the memory clipboard in both engines: the
    // sandbox has no wl-copy/xclip, and a developer
    // machine's real clipboard must not be touched.
    // SAFETY: this test binary's only env reader is the
    // clipboard backend; the differential lock below
    // serializes the realm work.
    unsafe { std::env::set_var("PLUTO_CLIPBOARD", "memory") };
    let (_guard, mut realm) = realm();
    let scripts: Vec<(&str, &str)> = ASYNC.iter().map(|(n, s, _)| (*n, *s)).collect();
    let mismatches = run_differential(&mut realm, &scripts, 1);
    report("async", ASYNC.len(), &mismatches);
    // Identical output is not enough: each script's marker
    // must be present in the QuickJS run (tok matched it).
    for (name, script, marker) in ASYNC {
        let quick = diff_async_quick(script);
        assert!(
            quick.contains(marker),
            "{name}: marker {marker:?} missing from {quick}"
        );
    }
    unsafe { std::env::remove_var("PLUTO_CLIPBOARD") };
}
