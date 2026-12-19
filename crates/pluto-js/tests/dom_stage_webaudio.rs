//! WebAudio round R6 differential tests (Erin 2026-12-18
//! "continue to do rounds and rounds of js api's"; ranking
//! + audit in tok-js/docs/WEB-API-NEXT.md — AudioContext
//! rank 51, ~5.4% of page loads, whole family missing in
//! both engines before this round). One shared
//! implementation (src/bindings/webaudio_family.js) runs
//! verbatim in both engines (QuickJS via api178.rs, tok-js
//! as prelude part 19); neither engine had a native
//! WebAudio to differ from, so spec shape + deterministic
//! offline-rendered samples are the oracle, pinned
//! identically in both. Sample observables are rounded to
//! 4 decimals (float32 vs float64 intermediate noise).
//! Realtime AudioContext is a silent sink (no host audio
//! device): state machine + currentTime shape only, never
//! raw clock values.

use std::sync::Mutex;

use pluto_js::{EvalKind, JsEngine, JsValue, RealmConfig, TabJs, TokJsRealm};

static LOCK: Mutex<()> = Mutex::new(());

fn realm() -> (std::sync::MutexGuard<'static, ()>, TokJsRealm) {
    let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    (guard, TokJsRealm::new().expect("claim tok-js realm"))
}

const DIFF_DOC: &str =
    "<!doctype html><html><head><title>Test Page</title></head><body></body></html>";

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
        eprintln!("webaudio {label}: {total}/{total} identical");
        return;
    }
    let mut msg = format!("{} {label} mismatches of {total}:", mismatches.len());
    for (name, quick, tok) in mismatches {
        msg.push_str(&format!("\n--- {name}\nquick: {quick}\ntok:   {tok}"));
    }
    panic!("{msg}");
}

const SYNC: &[(&str, &str)] = &[
    (
        "webaudio-presence",
        r##"
      var ifaces = ["BaseAudioContext","AudioContext",
        "OfflineAudioContext","AudioNode",
        "AudioScheduledSourceNode","AudioDestinationNode",
        "AudioParam","AudioBuffer","AudioListener",
        "PeriodicWave","OscillatorNode",
        "AudioBufferSourceNode","ConstantSourceNode",
        "GainNode","AnalyserNode","BiquadFilterNode",
        "IIRFilterNode","DelayNode","WaveShaperNode",
        "DynamicsCompressorNode","ConvolverNode",
        "StereoPannerNode","PannerNode",
        "ChannelSplitterNode","ChannelMergerNode",
        "ScriptProcessorNode","MediaElementAudioSourceNode",
        "MediaStreamAudioSourceNode","AudioWorklet",
        "AudioWorkletNode","OfflineAudioCompletionEvent",
        "AudioProcessingEvent"];
      var missing = ifaces.filter(function (n) {
        return typeof globalThis[n] !== "function";
      });
      var shape = ifaces.map(function (n) {
        var c = globalThis[n];
        return n + ":" + c.name + "/" + c.length;
      }).join(",");
      return "missing=" + missing.join(",") + " " + shape +
        " webkit=" + (webkitAudioContext === AudioContext);
    "##,
    ),
    (
        "webaudio-illegal-ctors",
        r##"
      var out = [];
      ["BaseAudioContext","AudioNode",
       "AudioScheduledSourceNode","AudioDestinationNode",
       "AudioParam","AudioListener","AudioWorklet",
       "ScriptProcessorNode"].forEach(function (n) {
        try { new globalThis[n](); out.push(n + ":no-throw"); }
        catch (e) { out.push(n + ":" + e.name + ":" +
          e.message); }
      });
      try { AudioContext(); out.push("nocall:no-throw"); }
      catch (e) { out.push("nocall:" + e.name); }
      try { new AudioWorkletNode(new AudioContext(), "x");
        out.push("worklet:no-throw"); }
      catch (e) { out.push("worklet:" + e.name); }
      return out.join("|");
    "##,
    ),
    (
        "webaudio-context-shape",
        r##"
      var out = [];
      var ctx = new AudioContext();
      out.push([ctx instanceof AudioContext,
        ctx instanceof BaseAudioContext,
        ctx instanceof EventTarget,
        ctx.constructor === AudioContext,
        Object.prototype.toString.call(ctx),
        ctx.state, ctx.sampleRate,
        typeof ctx.currentTime, ctx.currentTime >= 0,
        ctx.destination instanceof AudioDestinationNode,
        ctx.destination instanceof AudioNode,
        Object.prototype.toString.call(ctx.destination),
        ctx.destination.context === ctx,
        ctx.destination.numberOfInputs,
        ctx.destination.numberOfOutputs,
        ctx.destination.channelCount,
        ctx.destination.maxChannelCount,
        ctx.listener instanceof AudioListener,
        Object.prototype.toString.call(ctx.listener),
        ctx.listener.positionX instanceof AudioParam,
        ctx.audioWorklet instanceof AudioWorklet,
        Object.keys(ctx).join(",")].join("/"));
      var off = new OfflineAudioContext(2, 4410, 44100);
      out.push([off instanceof OfflineAudioContext,
        off instanceof BaseAudioContext,
        off instanceof AudioContext,
        Object.prototype.toString.call(off),
        off.state, off.length, off.sampleRate,
        off.destination.channelCount,
        off.destination.maxChannelCount,
        off.currentTime].join("/"));
      var off2 = new OfflineAudioContext({
        numberOfChannels: 1, length: 2205,
        sampleRate: 22050 });
      out.push([off2.length, off2.sampleRate,
        off2.destination.channelCount].join("/"));
      out.push("chain=" +
        (Object.getPrototypeOf(AudioContext.prototype) ===
          BaseAudioContext.prototype) + "/" +
        (Object.getPrototypeOf(
          OfflineAudioContext.prototype) ===
          BaseAudioContext.prototype) + "/" +
        (Object.getPrototypeOf(
          BaseAudioContext.prototype) ===
          EventTarget.prototype));
      var d = Object.getOwnPropertyDescriptor(
        BaseAudioContext.prototype, "destination");
      out.push("desc=" + [typeof d.get, d.enumerable,
        d.configurable, "destination" in ctx,
        ctx.hasOwnProperty("destination")].join("/"));
      var g = Object.getOwnPropertyDescriptor(globalThis,
        "AudioContext");
      out.push("global=" + [g.writable, g.enumerable,
        g.configurable].join("/"));
      return out.join("|");
    "##,
    ),
    (
        "webaudio-node-shape",
        r##"
      var ctx = new OfflineAudioContext(2, 4410, 44100);
      var out = [];
      var makers = [
        ["createOscillator","OscillatorNode",0,1],
        ["createBufferSource","AudioBufferSourceNode",0,1],
        ["createConstantSource","ConstantSourceNode",0,1],
        ["createGain","GainNode",1,1],
        ["createAnalyser","AnalyserNode",1,1],
        ["createBiquadFilter","BiquadFilterNode",1,1],
        ["createDelay","DelayNode",1,1],
        ["createWaveShaper","WaveShaperNode",1,1],
        ["createDynamicsCompressor",
          "DynamicsCompressorNode",1,1],
        ["createConvolver","ConvolverNode",1,1],
        ["createStereoPanner","StereoPannerNode",1,1],
        ["createPanner","PannerNode",1,1],
        ["createChannelSplitter","ChannelSplitterNode",1,6],
        ["createChannelMerger","ChannelMergerNode",6,1],
        ["createScriptProcessor","ScriptProcessorNode",1,1]
      ];
      makers.forEach(function (m) {
        var node = m[0] === "createScriptProcessor" ?
          ctx[m[0]](1024, 2, 2) : ctx[m[0]]();
        out.push([m[1],
          node instanceof globalThis[m[1]],
          node instanceof AudioNode,
          node instanceof EventTarget,
          node.constructor === globalThis[m[1]],
          Object.prototype.toString.call(node),
          node.context === ctx,
          node.numberOfInputs, node.numberOfOutputs,
          node.channelCount, node.channelCountMode,
          node.channelInterpretation,
          Object.keys(node).join(",")].join("/"));
      });
      var osc = ctx.createOscillator();
      out.push("scheduled=" +
        (osc instanceof AudioScheduledSourceNode) + "/" +
        (ctx.createGain() instanceof
          AudioScheduledSourceNode) + "/" +
        (Object.getPrototypeOf(OscillatorNode.prototype) ===
          AudioScheduledSourceNode.prototype) + "/" +
        (Object.getPrototypeOf(GainNode.prototype) ===
          AudioNode.prototype) + "/" +
        (Object.getPrototypeOf(AudioNode.prototype) ===
          EventTarget.prototype));
      return out.join("|");
    "##,
    ),
    (
        "webaudio-param-shape",
        r##"
      var ctx = new OfflineAudioContext(1, 4410, 44100);
      var osc = ctx.createOscillator();
      var gain = ctx.createGain();
      var out = [];
      out.push([osc.frequency instanceof AudioParam,
        Object.prototype.toString.call(osc.frequency),
        osc.frequency.value, osc.frequency.defaultValue,
        osc.detune.value, gain.gain.value,
        gain.gain.defaultValue, gain.gain.automationRate,
        osc.frequency === osc.frequency,
        Object.keys(osc.frequency).join(",")].join("/"));
      osc.frequency.value = 880;
      out.push("set=" + osc.frequency.value);
      var comp = ctx.createDynamicsCompressor();
      out.push([comp.threshold.value, comp.knee.value,
        comp.ratio.value, comp.attack.value,
        comp.release.value, comp.reduction,
        comp.threshold.minValue, comp.threshold.maxValue,
        comp.threshold.automationRate].join("/"));
      var filt = ctx.createBiquadFilter();
      out.push([filt.type, filt.frequency.value,
        filt.Q.value, filt.gain.value].join("/"));
      var delay = ctx.createDelay(2.5);
      out.push([delay.delayTime.value,
        delay.delayTime.maxValue].join("/"));
      try {
        AudioParam.prototype.setValueAtTime.call({}, 1, 0);
        out.push("brand:no-throw");
      } catch (e) { out.push("brand:" + e.name + ":" +
        e.message); }
      try { osc.frequency.setValueAtTime(NaN, 0);
        out.push("nan:no-throw"); }
      catch (e) { out.push("nan:" + e.name); }
      try { osc.frequency.exponentialRampToValueAtTime(0, 1);
        out.push("exp0:no-throw"); }
      catch (e) { out.push("exp0:" + e.name); }
      return out.join("|");
    "##,
    ),
    (
        "webaudio-buffer-shape",
        r##"
      var ctx = new OfflineAudioContext(2, 4410, 44100);
      var buf = ctx.createBuffer(2, 4410, 44100);
      var out = [];
      out.push([buf instanceof AudioBuffer,
        Object.prototype.toString.call(buf),
        buf.numberOfChannels, buf.length, buf.sampleRate,
        buf.duration,
        buf.getChannelData(0) instanceof Float32Array,
        buf.getChannelData(0).length,
        buf.getChannelData(0) === buf.getChannelData(0),
        buf.getChannelData(0) !== buf.getChannelData(1),
        Object.keys(buf).join(",")].join("/"));
      buf.getChannelData(0)[0] = 0.25;
      var copy = new Float32Array(4);
      buf.copyFromChannel(copy, 0);
      out.push("copyFrom=" + copy[0]);
      buf.copyToChannel(new Float32Array([0.5, -0.5]), 1, 2);
      out.push("copyTo=" + buf.getChannelData(1)[2] + "/" +
        buf.getChannelData(1)[3]);
      var direct = new AudioBuffer({ length: 100,
        sampleRate: 8000 });
      out.push([direct.numberOfChannels, direct.length,
        direct.duration].join("/"));
      try { buf.getChannelData(2); out.push("ch:no-throw"); }
      catch (e) { out.push("ch:" + e.name); }
      try { ctx.createBuffer(0, 100, 44100);
        out.push("badch:no-throw"); }
      catch (e) { out.push("badch:" + e.name); }
      try { ctx.createBuffer(1, 0, 44100);
        out.push("badlen:no-throw"); }
      catch (e) { out.push("badlen:" + e.name); }
      return out.join("|");
    "##,
    ),
    (
        "webaudio-connect-rules",
        r##"
      var ctx = new OfflineAudioContext(1, 4410, 44100);
      var other = new OfflineAudioContext(1, 4410, 44100);
      var osc = ctx.createOscillator();
      var gain = ctx.createGain();
      var out = [];
      out.push("ret=" + (osc.connect(gain) === gain));
      out.push("dup=" + (osc.connect(gain) === gain));
      gain.connect(ctx.destination);
      osc.connect(gain.gain);
      out.push("param=ok");
      try { osc.connect(other.destination);
        out.push("xctx:no-throw"); }
      catch (e) { out.push("xctx:" + e.name); }
      try { osc.connect(gain, 5); out.push("out:no-throw"); }
      catch (e) { out.push("out:" + e.name); }
      try { gain.connect(osc); out.push("in:no-throw"); }
      catch (e) { out.push("in:" + e.name); }
      try { osc.connect({}); out.push("junk:no-throw"); }
      catch (e) { out.push("junk:" + e.name); }
      osc.disconnect(gain);
      osc.disconnect();
      out.push("disconnect=ok");
      return out.join("|");
    "##,
    ),
    (
        "webaudio-node-ctors",
        r##"
      var ctx = new OfflineAudioContext(1, 4410, 44100);
      var out = [];
      var osc = new OscillatorNode(ctx,
        { type: "square", frequency: 220, detune: 100 });
      out.push([osc instanceof OscillatorNode, osc.type,
        osc.frequency.value, osc.detune.value,
        osc.context === ctx].join("/"));
      var gain = new GainNode(ctx, { gain: 0.25 });
      out.push("gain=" + gain.gain.value);
      var filt = new BiquadFilterNode(ctx,
        { type: "highpass", frequency: 1000, Q: 2 });
      out.push([filt.type, filt.frequency.value,
        filt.Q.value].join("/"));
      var an = new AnalyserNode(ctx, { fftSize: 512 });
      out.push([an.fftSize, an.frequencyBinCount,
        an.minDecibels, an.maxDecibels,
        an.smoothingTimeConstant].join("/"));
      try { new GainNode({}); out.push("badctx:no-throw"); }
      catch (e) { out.push("badctx:" + e.name); }
      try { GainNode(ctx); out.push("nocall:no-throw"); }
      catch (e) { out.push("nocall:" + e.name); }
      try { osc.type = "bogus"; out.push("type:no-throw"); }
      catch (e) { out.push("type:" + e.name); }
      try { an.fftSize = 100; out.push("fft:no-throw"); }
      catch (e) { out.push("fft:" + e.name); }
      try { filt.type = "bogus"; out.push("ftype:no-throw"); }
      catch (e) { out.push("ftype:" + e.name); }
      class MyGain extends GainNode {}
      var sub = new MyGain(ctx, { gain: 2 });
      out.push("sub=" + [sub instanceof MyGain,
        sub instanceof GainNode, sub.gain.value].join("/"));
      class MyCtx extends OfflineAudioContext {}
      var subCtx = new MyCtx(1, 441, 44100);
      out.push("subctx=" + [subCtx instanceof MyCtx,
        subCtx instanceof OfflineAudioContext,
        subCtx.length].join("/"));
      return out.join("|");
    "##,
    ),
    (
        "webaudio-analyser-biquad-shape",
        r##"
      var ctx = new OfflineAudioContext(1, 4410, 44100);
      var an = ctx.createAnalyser();
      var out = [];
      var td = new Float32Array(an.fftSize);
      an.getFloatTimeDomainData(td);
      out.push("td=" + td[0] + "/" + td.length);
      var bd = new Uint8Array(an.fftSize);
      an.getByteTimeDomainData(bd);
      out.push("bd=" + bd[0]);
      var fd = new Float32Array(an.frequencyBinCount);
      an.getFloatFrequencyData(fd);
      out.push("fd=" + fd[0]);
      var bf = new Uint8Array(an.frequencyBinCount);
      an.getByteFrequencyData(bf);
      out.push("bf=" + bf[0]);
      var filt = ctx.createBiquadFilter();
      var freqs = new Float32Array([0, 100, 350, 1000,
        10000, 22050]);
      var mag = new Float32Array(6);
      var phase = new Float32Array(6);
      filt.getFrequencyResponse(freqs, mag, phase);
      out.push("mag=" + Array.prototype.map.call(mag,
        function (v) { return v.toFixed(3); }).join(","));
      var iir = ctx.createIIRFilter([0.5, 0.5], [1, -0.5]);
      out.push("iir=" + (iir instanceof IIRFilterNode));
      var mag2 = new Float32Array(2);
      var phase2 = new Float32Array(2);
      iir.getFrequencyResponse(
        new Float32Array([0, 22050]), mag2, phase2);
      out.push("iirmag=" + mag2[0].toFixed(3) + "/" +
        mag2[1].toFixed(3));
      return out.join("|");
    "##,
    ),
    (
        "webaudio-honest-stubs",
        r##"
      var ctx = new AudioContext();
      var out = [];
      try { ctx.createMediaStreamDestination();
        out.push("msd:no-throw"); }
      catch (e) { out.push("msd:" + e.name); }
      try { ctx.createMediaElementSource(
          document.createElement("div"));
        out.push("mes:no-throw"); }
      catch (e) { out.push("mes:" + e.name); }
      var video = document.createElement("video");
      var src = ctx.createMediaElementSource(video);
      out.push("mes2=" + [src instanceof
        MediaElementAudioSourceNode,
        src.mediaElement === video].join("/"));
      try { ctx.createMediaElementSource(video);
        out.push("mes3:no-throw"); }
      catch (e) { out.push("mes3:" + e.name); }
      try { ctx.createMediaStreamSource({});
        out.push("mss:no-throw"); }
      catch (e) { out.push("mss:" + e.name); }
      out.push("sink=" + JSON.stringify(ctx.sinkId) + "/" +
        ctx.outputLatency + "/" +
        ctx.baseLatency.toFixed(5));
      var ts = ctx.getOutputTimestamp();
      out.push("ts=" + [typeof ts.contextTime,
        typeof ts.outputTimestamp].join("/"));
      return out.join("|");
    "##,
    ),
];

const ASYNC: &[(&str, &str)] = &[
    (
        "webaudio-render-osc-gain",
        r##"
      var ctx = new OfflineAudioContext(1, 4410, 44100);
      var osc = ctx.createOscillator();
      osc.frequency.value = 441;
      var gain = ctx.createGain();
      gain.gain.value = 0.5;
      osc.connect(gain);
      gain.connect(ctx.destination);
      var events = [];
      osc.onended = function (e) {
        events.push("ended:" + e.type + ":" +
          (e.target === osc));
      };
      ctx.oncomplete = function (e) {
        events.push("complete:" + e.type + ":" +
          (e instanceof OfflineAudioCompletionEvent) +
          ":" + e.renderedBuffer.length);
      };
      osc.start(0);
      osc.stop(0.05);
      ctx.startRendering().then(function (buf) {
        var d = buf.getChannelData(0);
        var peak = 0;
        for (var i = 0; i < d.length; i++) {
          peak = Math.max(peak, Math.abs(d[i]));
        }
        T("render", function () {
          return [buf instanceof AudioBuffer, buf.length,
            buf.numberOfChannels, peak.toFixed(3),
            d[0].toFixed(4), d[25].toFixed(4),
            d[4000].toFixed(4), ctx.state,
            ctx.currentTime.toFixed(3)].join("/");
        });
        T("events", function () { return events.join(","); });
      });
    "##,
    ),
    (
        "webaudio-render-automation",
        r##"
      function render(build) {
        var ctx = new OfflineAudioContext(1, 4410, 44100);
        build(ctx);
        return ctx.startRendering();
      }
      var p1 = render(function (ctx) {
        var cs = ctx.createConstantSource();
        cs.offset.setValueAtTime(0, 0);
        cs.offset.linearRampToValueAtTime(1, 0.1);
        cs.connect(ctx.destination);
        cs.start();
      });
      var p2 = render(function (ctx) {
        var cs = ctx.createConstantSource();
        cs.offset.setValueAtTime(1, 0);
        cs.offset.exponentialRampToValueAtTime(0.01, 0.1);
        cs.connect(ctx.destination);
        cs.start();
      });
      var p3 = render(function (ctx) {
        var cs = ctx.createConstantSource();
        cs.offset.setValueAtTime(0, 0);
        cs.offset.setTargetAtTime(1, 0, 0.01);
        cs.connect(ctx.destination);
        cs.start();
      });
      var p4 = render(function (ctx) {
        var cs = ctx.createConstantSource();
        cs.offset.setValueCurveAtTime(
          new Float32Array([0, 1, 0]), 0, 0.1);
        cs.connect(ctx.destination);
        cs.start();
      });
      var p5 = render(function (ctx) {
        var cs = ctx.createConstantSource();
        cs.offset.setValueAtTime(0.2, 0);
        cs.offset.setValueAtTime(0.8, 0.05);
        cs.offset.cancelScheduledValues(0.04);
        cs.connect(ctx.destination);
        cs.start();
      });
      Promise.all([p1, p2, p3, p4, p5]).then(
        function (bufs) {
          var names = ["linear", "exp", "target", "curve",
            "cancel"];
          bufs.forEach(function (buf, i) {
            var d = buf.getChannelData(0);
            T(names[i], function () {
              return [d[0].toFixed(3), d[2205].toFixed(3),
                d[4409].toFixed(3)].join("/");
            });
          });
        });
    "##,
    ),
    (
        "webaudio-render-buffer-source",
        r##"
      var ctx = new OfflineAudioContext(1, 8820, 44100);
      var buf = ctx.createBuffer(1, 4410, 44100);
      var ch = buf.getChannelData(0);
      for (var i = 0; i < ch.length; i++) ch[i] = i / 4410;
      var src = ctx.createBufferSource();
      src.buffer = buf;
      src.loop = true;
      src.connect(ctx.destination);
      src.start(0, 0.05);
      ctx.startRendering().then(function (out) {
        var d = out.getChannelData(0);
        T("loop", function () {
          return [d[0].toFixed(3), d[2204].toFixed(3),
            d[2205].toFixed(3), d[4410].toFixed(3),
            d[8819].toFixed(3)].join("/");
        });
      });
      var ctx2 = new OfflineAudioContext(1, 4410, 44100);
      var src2 = ctx2.createBufferSource();
      src2.buffer = buf;
      src2.playbackRate.value = 2;
      src2.connect(ctx2.destination);
      var ended = 0;
      src2.onended = function () { ended++; };
      src2.start();
      ctx2.startRendering().then(function (out) {
        var d = out.getChannelData(0);
        T("rate2", function () {
          return [d[0].toFixed(3), d[1102].toFixed(3),
            d[2205].toFixed(3), d[4409].toFixed(3),
            ended].join("/");
        });
      });
    "##,
    ),
    (
        "webaudio-render-graph",
        r##"
      // delay feedback + waveshaper + stereo panner +
      // splitter/merger + convolver, deterministic samples
      var ctx = new OfflineAudioContext(2, 4410, 44100);
      var cs = ctx.createConstantSource();
      cs.offset.value = 1;
      var delay = ctx.createDelay(1);
      delay.delayTime.value = 0.01;
      var fb = ctx.createGain();
      fb.gain.value = 0.5;
      cs.connect(delay);
      delay.connect(fb);
      fb.connect(delay);
      var pan = ctx.createStereoPanner();
      pan.pan.value = -1;
      delay.connect(pan);
      pan.connect(ctx.destination);
      cs.start(0);
      cs.stop(0.01);
      ctx.startRendering().then(function (buf) {
        var l = buf.getChannelData(0);
        var r = buf.getChannelData(1);
        T("delayfb", function () {
          return [l[0].toFixed(3), l[441].toFixed(3),
            l[882].toFixed(3), l[1323].toFixed(3),
            r[441].toFixed(3)].join("/");
        });
      });
      var ctx2 = new OfflineAudioContext(1, 441, 44100);
      var cs2 = ctx2.createConstantSource();
      cs2.offset.value = 0.5;
      var shaper = ctx2.createWaveShaper();
      shaper.curve = new Float32Array([-1, 0, 1]);
      cs2.connect(shaper);
      shaper.connect(ctx2.destination);
      cs2.start();
      ctx2.startRendering().then(function (buf) {
        T("shaper", function () {
          return buf.getChannelData(0)[100].toFixed(3);
        });
      });
      var ctx3 = new OfflineAudioContext(1, 4410, 44100);
      var impulse = ctx3.createBuffer(1, 441, 44100);
      impulse.getChannelData(0)[0] = 1;
      impulse.getChannelData(0)[220] = 0.5;
      var conv = ctx3.createConvolver();
      conv.normalize = false;
      conv.buffer = impulse;
      var cs3 = ctx3.createConstantSource();
      cs3.offset.value = 1;
      cs3.connect(conv);
      conv.connect(ctx3.destination);
      cs3.start(0);
      cs3.stop(0.001);
      ctx3.startRendering().then(function (buf) {
        var d = buf.getChannelData(0);
        T("convolver", function () {
          return [d[0].toFixed(3), d[100].toFixed(3),
            d[220].toFixed(3), d[300].toFixed(3)].join("/");
        });
      });
    "##,
    ),
    (
        "webaudio-render-analyser-filter",
        r##"
      var ctx = new OfflineAudioContext(1, 8192, 44100);
      var osc = ctx.createOscillator();
      osc.frequency.value = 44100 / 64;
      var an = ctx.createAnalyser();
      an.fftSize = 2048;
      an.smoothingTimeConstant = 0;
      osc.connect(an);
      an.connect(ctx.destination);
      osc.start();
      ctx.startRendering().then(function () {
        var fd = new Float32Array(an.frequencyBinCount);
        an.getFloatFrequencyData(fd);
        var peakBin = 0;
        for (var i = 1; i < fd.length; i++) {
          if (fd[i] > fd[peakBin]) peakBin = i;
        }
        var td = new Float32Array(an.fftSize);
        an.getFloatTimeDomainData(td);
        var peak = 0;
        for (var j = 0; j < td.length; j++) {
          peak = Math.max(peak, Math.abs(td[j]));
        }
        T("analyser", function () {
          return [peakBin, peak.toFixed(3),
            fd[peakBin] > fd[peakBin + 10]].join("/");
        });
      });
      // lowpass kills a high sine, passes a low one
      function filtered(freq) {
        var c = new OfflineAudioContext(1, 44100, 44100);
        var o = c.createOscillator();
        o.frequency.value = freq;
        var f = c.createBiquadFilter();
        f.type = "lowpass";
        f.frequency.value = 500;
        o.connect(f);
        f.connect(c.destination);
        o.start();
        return c.startRendering().then(function (buf) {
          var d = buf.getChannelData(0);
          var peak = 0;
          for (var i = 22050; i < d.length; i++) {
            peak = Math.max(peak, Math.abs(d[i]));
          }
          return peak;
        });
      }
      Promise.all([filtered(100), filtered(10000)]).then(
        function (peaks) {
          T("lowpass", function () {
            return peaks[0].toFixed(2) + "/" +
              peaks[1].toFixed(2);
          });
        });
    "##,
    ),
    (
        "webaudio-context-lifecycle",
        r##"
      var ctx = new AudioContext();
      var states = [ctx.state];
      ctx.onstatechange = function () {
        states.push(ctx.state);
      };
      ctx.resume().then(function () {
        T("resumed", function () { return ctx.state; });
        return ctx.suspend();
      }).then(function () {
        T("suspended", function () { return ctx.state; });
        return ctx.resume();
      }).then(function () {
        return ctx.close();
      }).then(function () {
        T("closed", function () {
          return ctx.state + ":" + states.join(",");
        });
        return ctx.resume();
      }).then(function () {
        T("resume-closed", function () { return "resolved"; });
      }, function (e) {
        T("resume-closed", function () { return e.name; });
      });
      var off = new OfflineAudioContext(1, 4410, 44100);
      var order = [];
      off.suspend(0.05).then(function () {
        order.push("suspend:" + off.state + ":" +
          off.currentTime.toFixed(3));
        return off.resume();
      }).then(function () {
        order.push("resume:" + off.state);
      });
      off.startRendering().then(function () {
        T("offline-suspend", function () {
          return order.join(",") + ":" + off.state;
        });
      });
      var off2 = new OfflineAudioContext(1, 441, 44100);
      off2.startRendering();
      off2.startRendering().then(function () {
        T("double-render", function () { return "resolved"; });
      }, function (e) {
        T("double-render", function () { return e.name; });
      });
    "##,
    ),
    (
        "webaudio-decode-wav",
        r##"
      var ctx = new OfflineAudioContext(1, 4410, 44100);
      function makeWav(sr, n, freq) {
        var bytes = new Uint8Array(44 + n * 2);
        var dv = new DataView(bytes.buffer);
        function wstr(o, s) {
          for (var i = 0; i < s.length; i++) {
            bytes[o + i] = s.charCodeAt(i);
          }
        }
        wstr(0, "RIFF"); dv.setUint32(4, 36 + n * 2, true);
        wstr(8, "WAVE"); wstr(12, "fmt ");
        dv.setUint32(16, 16, true);
        dv.setUint16(20, 1, true);
        dv.setUint16(22, 1, true);
        dv.setUint32(24, sr, true);
        dv.setUint32(28, sr * 2, true);
        dv.setUint16(32, 2, true);
        dv.setUint16(34, 16, true);
        wstr(36, "data"); dv.setUint32(40, n * 2, true);
        for (var i = 0; i < n; i++) {
          dv.setInt16(44 + i * 2, Math.round(
            Math.sin(2 * Math.PI * freq * i / sr) * 16384),
            true);
        }
        return bytes.buffer;
      }
      ctx.decodeAudioData(makeWav(44100, 4410, 441)).then(
        function (buf) {
          var d = buf.getChannelData(0);
          var peak = 0;
          for (var i = 0; i < d.length; i++) {
            peak = Math.max(peak, Math.abs(d[i]));
          }
          T("wav", function () {
            return [buf.length, buf.sampleRate,
              buf.numberOfChannels, peak.toFixed(2),
              d[0].toFixed(3)].join("/");
          });
        });
      ctx.decodeAudioData(makeWav(22050, 2205, 441)).then(
        function (buf) {
          T("wav-resample", function () {
            return buf.length + "/" + buf.sampleRate;
          });
        });
      ctx.decodeAudioData(new ArrayBuffer(16)).then(
        function () {
          T("wav-bad", function () { return "resolved"; });
        }, function (e) {
          T("wav-bad", function () { return e.name; });
        });
      var cb = [];
      ctx.decodeAudioData(makeWav(44100, 441, 441),
        function (buf) { cb.push("ok:" + buf.length); },
        function (e) { cb.push("err:" + e.name); });
      setTimeout(function () {
        T("wav-callback", function () { return cb.join(","); });
      }, 50);
    "##,
    ),
    (
        "webaudio-param-input-and-script",
        r##"
      // audio-rate param input: constant 0.25 into gain
      var ctx = new OfflineAudioContext(1, 4410, 44100);
      var cs = ctx.createConstantSource();
      cs.offset.value = 1;
      var gain = ctx.createGain();
      gain.gain.value = 0;
      var mod = ctx.createConstantSource();
      mod.offset.value = 0.25;
      mod.connect(gain.gain);
      cs.connect(gain);
      gain.connect(ctx.destination);
      cs.start();
      mod.start();
      ctx.startRendering().then(function (buf) {
        T("param-input", function () {
          return buf.getChannelData(0)[1000].toFixed(3);
        });
      });
      // script processor doubles samples
      var ctx2 = new OfflineAudioContext(1, 2048, 44100);
      var cs2 = ctx2.createConstantSource();
      cs2.offset.value = 0.3;
      var sp = ctx2.createScriptProcessor(1024, 1, 1);
      var calls = 0;
      sp.onaudioprocess = function (e) {
        calls++;
        var inp = e.inputBuffer.getChannelData(0);
        var outp = e.outputBuffer.getChannelData(0);
        for (var i = 0; i < inp.length; i++) {
          outp[i] = inp[i] * 2;
        }
      };
      cs2.connect(sp);
      sp.connect(ctx2.destination);
      cs2.start();
      ctx2.startRendering().then(function (buf) {
        var d = buf.getChannelData(0);
        T("script", function () {
          return [calls, d[0].toFixed(3),
            d[1024].toFixed(3), d[2047].toFixed(3),
            sp.bufferSize].join("/");
        });
      });
      // worklet addModule honest rejection
      var ac = new AudioContext();
      ac.audioWorklet.addModule("x.js").then(function () {
        T("worklet", function () { return "resolved"; });
      }, function (e) {
        T("worklet", function () { return e.name; });
      });
    "##,
    ),
];

#[test]
fn webaudio_sync_differential() {
    let (mut _guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, SYNC, 0);
    report("sync", SYNC.len(), &mismatches);
}

#[test]
fn webaudio_async_differential() {
    let (mut _guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, ASYNC, 1);
    report("async", ASYNC.len(), &mismatches);
}

#[test]
fn webaudio_reset_restores_shape() {
    let (mut _guard, mut realm) = realm();
    tok_setup(&mut realm);
    let script = "typeof AudioContext + '/' + \
        typeof OfflineAudioContext + '/' + \
        (new OfflineAudioContext(1, 441, 44100)).state";
    let before = realm
        .eval_expr(script)
        .unwrap_or_else(|e| JsValue::String(format!("{e}")));
    let _ = realm.reset();
    tok_setup(&mut realm);
    let after = realm
        .eval_expr(script)
        .unwrap_or_else(|e| JsValue::String(format!("{e}")));
    tok_teardown(&mut realm);
    assert_eq!(format!("{before:?}"), format!("{after:?}"));
    assert!(format!("{after:?}").contains("function/function/suspended"));
}
