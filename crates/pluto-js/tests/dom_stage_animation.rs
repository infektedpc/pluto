//! Animation / WAAPI round R8 differential tests (Erin
//! 2026-12-18 "continue to do rounds and rounds of js
//! api's"; ranking + audit in tok-js/docs/
//! WEB-API-NEXT.md — Animation/KeyframeEffect 58).
//! QuickJS had Element.animate forwarding to the host
//! animation engine with a plain-object Animation
//! (instanceof false); tok-js had no animate at all.
//! One shared family file (src/bindings/
//! animation_family.js, QuickJS via api178.rs, tok-js
//! prelude part 21) is the spec shape + timing model
//! in both, forwarding sampling to the same DomHost
//! engine (QuickJS native animate capture, tok-js host
//! op 1103). Scripts are deterministic: pause + explicit
//! currentTime seeks, relations instead of wall-clock
//! values; async scripts use short durations and
//! finished/ready promises.

use std::sync::{Arc, Mutex};

use pluto_js::host::DomHost;
use pluto_js::{EvalKind, JsEngine, JsValue, RealmConfig, TabJs, TokJsRealm};

static LOCK: Mutex<()> = Mutex::new(());

fn realm() -> (std::sync::MutexGuard<'static, ()>, TokJsRealm) {
    let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    (guard, TokJsRealm::new().expect("claim tok-js realm"))
}

const DIFF_DOC: &str = "<!doctype html><html><head><title>Test Page</title></head><body><div id=a>hello <b id=b>bold</b> world</div><p id=p>para</p><div id=css>css</div></body></html>";

fn diff_host() -> pluto_js::bindings::test_host::TestHost {
    let mut host = pluto_js::bindings::test_host::TestHost::from_html(DIFF_DOC);
    // A host CSS animation on #css, as the production
    // engine reports @keyframes animations.
    let css = host.get_element_by_id("css").expect("css el");
    host.css_animations.insert(css, vec!["pulse".to_string()]);
    host
}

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
    let _ = realm.eval_expr("__plutoResetAnimation()");
}

fn tok_teardown(realm: &mut TokJsRealm) {
    realm.set_virtual_clock(false);
    realm.reset_timers();
    realm.reset_observers_custom_elements_selection();
    let _ = realm.eval_expr("__plutoResetStageL()");
    let _ = realm.eval_expr("__plutoResetAnimation()");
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
    mode: u8,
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
        eprintln!("animation {label}: {total}/{total} identical");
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
        "presence-shape",
        r##"
      var ifaces = ["Animation","AnimationEffect",
        "KeyframeEffect","AnimationTimeline",
        "DocumentTimeline","AnimationPlaybackEvent",
        "CSSAnimation","CSSTransition"];
      var out = ifaces.map(function (n) {
        var c = globalThis[n];
        var d = Object.getOwnPropertyDescriptor(
          globalThis, n);
        return n + ":" + typeof c + "/" + c.name + "/" +
          c.length + "/" + c.prototype[Symbol.toStringTag] +
          "/enum:" + d.enumerable + "/w:" + d.writable +
          "/cfg:" + d.configurable;
      });
      out.push("chains:" +
        (Object.getPrototypeOf(Animation) === EventTarget) +
        "/" + (Object.getPrototypeOf(KeyframeEffect) ===
          AnimationEffect) +
        "/" + (Object.getPrototypeOf(DocumentTimeline) ===
          AnimationTimeline) +
        "/" + (Object.getPrototypeOf(CSSAnimation) ===
          Animation) +
        "/" + (Object.getPrototypeOf(CSSTransition) ===
          Animation) +
        "/" + (Object.getPrototypeOf(
          AnimationPlaybackEvent) === Event));
      out.push("protochains:" +
        (Object.getPrototypeOf(Animation.prototype) ===
          EventTarget.prototype) + "/" +
        (Object.getPrototypeOf(KeyframeEffect.prototype) ===
          AnimationEffect.prototype) + "/" +
        (Object.getPrototypeOf(
          DocumentTimeline.prototype) ===
          AnimationTimeline.prototype) + "/" +
        (Object.getPrototypeOf(CSSAnimation.prototype) ===
          Animation.prototype) + "/" +
        (Object.getPrototypeOf(
          AnimationPlaybackEvent.prototype) ===
          Event.prototype));
      out.push("animate:" + Element.prototype.animate.name +
        "/" + Element.prototype.animate.length + "/" +
        Element.prototype.getAnimations.name + "/" +
        Element.prototype.getAnimations.length + "/" +
        Document.prototype.getAnimations.length);
      var td = Object.getOwnPropertyDescriptor(
        Document.prototype, "timeline");
      out.push("timeline-desc:" + typeof td.get + "/" +
        td.enumerable + "/" + td.configurable + "/" +
        td.get.name);
      var pd = Object.getOwnPropertyDescriptor(
        Animation.prototype, "playState");
      var cd = Object.getOwnPropertyDescriptor(
        Animation.prototype, "currentTime");
      out.push("anim-desc:" + typeof pd.get + "/" +
        typeof pd.set + "/" + pd.enumerable + "/" +
        typeof cd.get + "/" + typeof cd.set + "/" +
        cd.get.name + "/" + cd.set.name);
      out.push("keys:" +
        Object.getOwnPropertyNames(Animation.prototype)
          .join(","));
      out.push("effect-keys:" +
        Object.getOwnPropertyNames(
          KeyframeEffect.prototype).join(",") + "|" +
        Object.getOwnPropertyNames(
          AnimationEffect.prototype).join(","));
      return out.join(";");
    "##,
    ),
    (
        "illegal-brand",
        r##"
      function attempt(label, fn) {
        try { return label + ":" + fn(); }
        catch (e) {
          return label + ":throw:" + e.name + ":" + e.message;
        }
      }
      var el = document.getElementById("a");
      return [
        attempt("effect", function () {
          return new AnimationEffect(); }),
        attempt("timeline", function () {
          return new AnimationTimeline(); }),
        attempt("cssanim", function () {
          return new CSSAnimation(); }),
        attempt("csstrans", function () {
          return new CSSTransition(); }),
        attempt("anim-no-new", function () {
          return Animation(); }),
        attempt("kfe-no-new", function () {
          return KeyframeEffect(el, []); }),
        attempt("dt-no-new", function () {
          return DocumentTimeline(); }),
        attempt("play-brand", function () {
          return Animation.prototype.play.call({}); }),
        attempt("state-brand", function () {
          return Object.getOwnPropertyDescriptor(
            Animation.prototype, "playState").get.call({}); }),
        attempt("timing-brand", function () {
          return AnimationEffect.prototype.getTiming
            .call({}); }),
        attempt("target-brand", function () {
          return Object.getOwnPropertyDescriptor(
            KeyframeEffect.prototype, "target").get
            .call({}); }),
        attempt("animate-brand", function () {
          return Element.prototype.animate.call(document,
            [], 100); }),
        attempt("getanims-brand", function () {
          return Element.prototype.getAnimations.call({}); }),
        attempt("cssname-brand", function () {
          return Object.getOwnPropertyDescriptor(
            CSSAnimation.prototype, "animationName").get
            .call(new Animation()); }),
        attempt("bad-effect", function () {
          return new Animation({}); }),
        attempt("bad-timeline", function () {
          return new Animation(null, {}); }),
        attempt("bad-target", function () {
          return new KeyframeEffect(
            document.getElementById("a").firstChild, []); })
      ].join(";");
    "##,
    ),
    (
        "animate-basic",
        r##"
      var el = document.getElementById("a");
      var a = el.animate([{ opacity: "0" },
        { opacity: "1" }],
        { duration: 1000, fill: "forwards", id: "fade" });
      var pending0 = a.pending;
      a.pause();
      a.currentTime = 250;
      var ct = a.effect.getComputedTiming();
      return [
        a instanceof Animation, a instanceof EventTarget,
        Object.prototype.toString.call(a),
        a.constructor === Animation,
        Object.keys(a).length, a.playState, a.currentTime,
        a.playbackRate, a.id, pending0, a.replaceState,
        a.timeline === document.timeline,
        a.effect instanceof KeyframeEffect,
        a.effect instanceof AnimationEffect,
        a.effect.target === el, a.effect.pseudoElement,
        a.effect.composite, a.effect.iterationComposite,
        JSON.stringify(a.effect.getTiming()),
        ct.progress, ct.currentIteration, ct.localTime,
        ct.endTime, ct.activeDuration, ct.duration,
        a.ready instanceof Promise,
        a.finished instanceof Promise,
        a.onfinish, a.oncancel, a.onremove,
        Math.abs((a.startTime + 250) -
          document.timeline.currentTime) < 50,
        el.getAnimations().length,
        el.getAnimations()[0] === a
      ].join("/");
    "##,
    ),
    (
        "keyframes-forms",
        r##"
      var el = document.getElementById("a");
      function kf(input) {
        return JSON.stringify(
          new KeyframeEffect(el, input, 1000)
            .getKeyframes());
      }
      var e = new KeyframeEffect(el,
        [{ opacity: 0 }, { opacity: 1 }], 1000);
      e.setKeyframes({ opacity: [0, 0.5, 1],
        transform: ["scale(1)", "scale(2)"] });
      return [
        kf([{ opacity: "0" }, { opacity: "0.5" },
          { opacity: "1" }]),
        kf([{ opacity: "0" }]),
        kf({ opacity: [0, 1] }),
        kf({ opacity: 0 }),
        kf([{ opacity: 0, offset: 0.25 },
          { opacity: 1 }]),
        kf([{ opacity: 0, easing: "ease-in",
          composite: "add" }, { opacity: 1 }]),
        kf([{ cssFloat: "left" }, { cssFloat: "right" }]),
        kf(null),
        kf([]),
        kf({}),
        JSON.stringify(e.getKeyframes())
      ].join(";");
    "##,
    ),
    (
        "validation",
        r##"
      var el = document.getElementById("a");
      function attempt(label, fn) {
        try { return label + ":ok:" + fn(); }
        catch (e) { return label + ":throw:" + e.name; }
      }
      return [
        attempt("offset-high", function () {
          return el.animate([{ opacity: 0, offset: 2 }], 1)
            .playState; }),
        attempt("offset-order", function () {
          return el.animate([{ opacity: 0, offset: 1 },
            { opacity: 1, offset: 0 }], 1).playState; }),
        attempt("offset-nan", function () {
          return el.animate([{ opacity: 0, offset: NaN }], 1)
            .playState; }),
        attempt("bezier-x", function () {
          return el.animate([], { duration: 1,
            easing: "cubic-bezier(2, 0, 0, 1)" })
            .playState; }),
        attempt("bezier-ok", function () {
          var a = el.animate([], { duration: 1,
            easing: "cubic-bezier(0.1, 2, 0.9, -1)" });
          a.cancel(); return a.effect.getTiming().easing; }),
        attempt("steps0", function () {
          return el.animate([], { duration: 1,
            easing: "steps(0)" }).playState; }),
        attempt("steps-none1", function () {
          return el.animate([], { duration: 1,
            easing: "steps(1, jump-none)" }).playState; }),
        attempt("steps-ok", function () {
          var a = el.animate([], { duration: 1,
            easing: "steps(4, jump-both)" });
          a.cancel(); return a.effect.getTiming().easing; }),
        attempt("easing-bad", function () {
          return el.animate([], { duration: 1,
            easing: "wobble" }).playState; }),
        attempt("linear-ok", function () {
          var a = el.animate([], { duration: 1,
            easing: "linear(0, 0.5 25%, 1)" });
          a.cancel(); return a.effect.getTiming().easing; }),
        attempt("fill-bad", function () {
          return el.animate([], { duration: 1,
            fill: "sideways" }).playState; }),
        attempt("direction-bad", function () {
          return el.animate([], { duration: 1,
            direction: "up" }).playState; }),
        attempt("composite-bad", function () {
          return el.animate([], { duration: 1,
            composite: "multiply" }).playState; }),
        attempt("pseudo-bad", function () {
          return el.animate([], { duration: 1,
            pseudoElement: "before" }).playState; }),
        attempt("pseudo-ok", function () {
          var a = el.animate([], { duration: 1,
            pseudoElement: "::before" });
          var p = a.effect.pseudoElement;
          a.cancel(); return p; }),
        attempt("duration-neg", function () {
          return el.animate([], -1).playState; }),
        attempt("duration-nan", function () {
          return el.animate([], NaN).playState; }),
        attempt("iterations-neg", function () {
          return el.animate([], { duration: 1,
            iterations: -1 }).playState; }),
        attempt("iterationStart-neg", function () {
          return el.animate([], { duration: 1,
            iterationStart: -0.5 }).playState; }),
        attempt("delay-nan", function () {
          return el.animate([], { duration: 1,
            delay: NaN }).playState; }),
        attempt("delay-inf", function () {
          return el.animate([], { duration: 1,
            delay: Infinity }).playState; }),
        attempt("keyframes-num", function () {
          return el.animate(42, 1).playState; })
      ].join(";");
    "##,
    ),
    (
        "timing-computed",
        r##"
      var el = document.getElementById("a");
      function probe(options, seek) {
        var a = el.animate([{ opacity: 0 },
          { opacity: 1 }], options);
        a.pause();
        a.currentTime = seek;
        var ct = a.effect.getComputedTiming();
        var out = [ct.progress, ct.currentIteration,
          ct.endTime, ct.activeDuration].join(",");
        a.cancel();
        return out;
      }
      var e = new KeyframeEffect(el, [{ opacity: 0 }],
        { duration: 500 });
      var before = JSON.stringify(e.getTiming());
      e.updateTiming({ delay: 100, fill: "both" });
      var dict = e.getTiming();
      dict.delay = 999;
      return [
        probe({ duration: 1000, delay: 200,
          fill: "backwards" }, 100),
        probe({ duration: 1000, delay: 200 }, 100),
        probe({ duration: 1000, iterations: 2.5,
          direction: "alternate", fill: "forwards" }, 2250),
        probe({ duration: 1000, direction: "reverse" },
          250),
        probe({ duration: 1000, iterationStart: 0.5 },
          250),
        probe({ duration: 1000, endDelay: 300,
          fill: "forwards" }, 1200),
        probe({ duration: 1000 }, 1500),
        probe({ duration: 1000, fill: "forwards" }, 1500),
        probe({ duration: 0, fill: "forwards" }, 0),
        before,
        JSON.stringify(e.getTiming()),
        e.getComputedTiming().localTime,
        e.getComputedTiming().progress
      ].join(";");
    "##,
    ),
    (
        "state-machine",
        r##"
      var el = document.getElementById("a");
      var a = new Animation(new KeyframeEffect(el,
        [{ opacity: 0 }, { opacity: 1 }], 1000));
      var out = [a.playState, a.currentTime, a.startTime];
      a.pause();
      out.push(a.playState, a.currentTime);
      a.currentTime = 400;
      out.push(a.playState, a.currentTime);
      a.play();
      a.pause();
      out.push(a.playState, a.currentTime >= 400 &&
        a.currentTime < 500);
      a.finish();
      out.push(a.playState, a.currentTime);
      a.play();
      a.pause();
      out.push(a.playState, a.currentTime < 100);
      a.cancel();
      out.push(a.playState, a.currentTime, a.startTime);
      var b = el.animate([{ opacity: 0 },
        { opacity: 1 }], 1000);
      b.finish();
      b.reverse();
      out.push(b.playbackRate, b.playState);
      b.pause();
      b.currentTime = 250;
      out.push(b.playState, b.currentTime);
      b.reverse();
      b.pause();
      out.push(b.playbackRate, b.playState);
      b.cancel();
      return out.join("/");
    "##,
    ),
    (
        "setters",
        r##"
      var el = document.getElementById("a");
      function attempt(label, fn) {
        try { return label + ":" + fn(); }
        catch (e) { return label + ":throw:" + e.name; }
      }
      var a = el.animate([{ opacity: 0 },
        { opacity: 1 }], 1000);
      a.pause();
      var out = [];
      a.currentTime = 2000;
      out.push(a.playState, a.currentTime);
      a.currentTime = 500;
      out.push(a.playState, a.currentTime);
      a.playbackRate = 2;
      out.push(a.playbackRate, a.currentTime);
      a.updatePlaybackRate(0.5);
      out.push(a.playbackRate, a.pending);
      a.playbackRate = 0;
      out.push(a.playbackRate, a.currentTime);
      a.playbackRate = 1;
      a.currentTime = null;
      out.push(a.playState, a.currentTime);
      out.push(attempt("ct-nan", function () {
        a.currentTime = NaN; return a.playState; }));
      out.push(attempt("rate-nan", function () {
        a.playbackRate = NaN; return a.playbackRate; }));
      out.push(attempt("start-undef", function () {
        a.startTime = undefined; return a.startTime; }));
      a.currentTime = 300;
      a.startTime = null;
      out.push(a.playState, a.currentTime, a.startTime);
      a.timeline = null;
      out.push(a.timeline, a.currentTime);
      out.push(attempt("play-no-timeline", function () {
        a.play(); return a.playState; }));
      a.timeline = document.timeline;
      out.push(a.timeline === document.timeline,
        a.currentTime);
      a.cancel();
      var inf = el.animate([{ opacity: 0 },
        { opacity: 1 }],
        { duration: 1000, iterations: Infinity });
      out.push(attempt("finish-inf", function () {
        inf.finish(); return inf.playState; }));
      inf.cancel();
      return out.join("/");
    "##,
    ),
    (
        "effect-assoc",
        r##"
      var el = document.getElementById("a");
      var p = document.getElementById("p");
      var e = new KeyframeEffect(el, [{ opacity: 0 },
        { opacity: 1 }], 1000);
      var a = new Animation(e);
      var b = new Animation(e);
      var out = [a.effect, b.effect === e];
      b.pause();
      b.currentTime = 100;
      out.push(e.getComputedTiming().localTime);
      e.target = p;
      out.push(e.target === p,
        p.getAnimations().length,
        el.getAnimations().length);
      e.composite = "add";
      e.iterationComposite = "accumulate";
      e.pseudoElement = "::after";
      out.push(e.composite, e.iterationComposite,
        e.pseudoElement);
      b.effect = null;
      out.push(b.effect, e.getComputedTiming().localTime);
      b.cancel();
      return out.join("/");
    "##,
    ),
    (
        "get-animations",
        r##"
      var el = document.getElementById("a");
      var child = document.getElementById("b");
      var a1 = el.animate([{ opacity: 0 },
        { opacity: 1 }], 10000);
      var a2 = child.animate([{ opacity: 0 },
        { opacity: 1 }], 10000);
      var out = [
        el.getAnimations().length,
        el.getAnimations({ subtree: true }).length,
        el.getAnimations({ subtree: false }).length,
        document.getAnimations().length
      ];
      a1.finish();
      out.push(el.getAnimations().length);
      a1.persist();
      out.push(el.getAnimations().length,
        el.getAnimations()[0] === a1, a1.replaceState);
      var a3 = el.animate([{ opacity: 0 },
        { opacity: 1 }],
        { duration: 10000, fill: "forwards" });
      a3.finish();
      out.push(el.getAnimations().length);
      a2.cancel();
      out.push(el.getAnimations({ subtree: true }).length,
        document.getAnimations().length);
      a1.cancel();
      a3.cancel();
      out.push(document.getAnimations().length);
      return out.join("/");
    "##,
    ),
    (
        "css-animation",
        r##"
      var el = document.getElementById("css");
      var list = el.getAnimations();
      var a = list[0];
      var out = [
        list.length, a instanceof CSSAnimation,
        a instanceof Animation, a.animationName, a.id,
        Object.prototype.toString.call(a), a.playState,
        typeof a.currentTime, a.effect.target === el,
        a.timeline === document.timeline,
        el.getAnimations()[0] === a,
        document.getAnimations().indexOf(a) >= 0
      ];
      a.pause();
      out.push(a.playState);
      a.play();
      out.push(a.playState);
      a.finish();
      out.push(a.playState, el.getAnimations().length);
      a.cancel();
      out.push(a.playState, el.getAnimations().length);
      return out.join("/");
    "##,
    ),
    (
        "commit-styles",
        r##"
      var el = document.getElementById("a");
      var a = el.animate([
        { opacity: "0", transform: "translateX(0px)",
          backgroundColor: "rgb(0, 0, 0)" },
        { opacity: "1", transform: "translateX(100px)",
          backgroundColor: "rgb(255, 255, 255)" }],
        { duration: 1000, fill: "forwards" });
      a.pause();
      a.currentTime = 500;
      a.commitStyles();
      var out = [el.style.opacity, el.style.transform,
        el.style.backgroundColor];
      a.cancel();
      var orphan = new Animation();
      try {
        orphan.commitStyles();
        out.push("no-throw");
      } catch (e) {
        out.push("throw:" + e.name);
      }
      return out.join("/");
    "##,
    ),
    (
        "subclassing",
        r##"
      var el = document.getElementById("a");
      class MyEffect extends KeyframeEffect {}
      class MyAnim extends Animation {}
      class MyTimeline extends DocumentTimeline {}
      class MyEvent extends AnimationPlaybackEvent {}
      var e = new MyEffect(el, [{ opacity: 0 },
        { opacity: 1 }], 1000);
      var a = new MyAnim(e);
      a.pause();
      a.currentTime = 125;
      var tl = new MyTimeline();
      var ev = new MyEvent("finish",
        { currentTime: 5, timelineTime: 9 });
      var out = [
        e instanceof MyEffect, e instanceof KeyframeEffect,
        e.target === el, a instanceof MyAnim,
        a instanceof Animation, a.playState, a.currentTime,
        tl instanceof MyTimeline,
        tl instanceof DocumentTimeline,
        tl instanceof AnimationTimeline,
        typeof tl.currentTime,
        ev instanceof MyEvent,
        ev instanceof AnimationPlaybackEvent,
        ev instanceof Event, ev.type, ev.currentTime,
        ev.timelineTime
      ];
      a.cancel();
      return out.join("/");
    "##,
    ),
    (
        "playback-event",
        r##"
      var e1 = new AnimationPlaybackEvent("finish");
      var e2 = new AnimationPlaybackEvent("cancel",
        { currentTime: null, timelineTime: 42,
          bubbles: true });
      function attempt(label, fn) {
        try { return label + ":" + fn(); }
        catch (err) { return label + ":throw:" + err.name; }
      }
      return [
        e1.type, e1.currentTime, e1.timelineTime,
        e1 instanceof Event,
        Object.prototype.toString.call(e1),
        e2.currentTime, e2.timelineTime, e2.bubbles,
        attempt("brand", function () {
          return Object.getOwnPropertyDescriptor(
            AnimationPlaybackEvent.prototype,
            "currentTime").get.call({}); }),
        attempt("nan", function () {
          return new AnimationPlaybackEvent("finish",
            { currentTime: NaN }).currentTime; })
      ].join("/");
    "##,
    ),
    (
        "document-timeline",
        r##"
      var tl = document.timeline;
      var shifted = new DocumentTimeline(
        { originTime: tl.currentTime });
      var el = document.getElementById("a");
      var a = el.animate([{ opacity: 0 },
        { opacity: 1 }],
        { duration: 1000, timeline: shifted });
      a.pause();
      a.currentTime = 10;
      var out = [
        tl instanceof DocumentTimeline,
        tl instanceof AnimationTimeline,
        document.timeline === tl,
        typeof tl.currentTime,
        Math.abs(shifted.currentTime) < 50,
        a.timeline === shifted, a.currentTime, a.playState
      ];
      a.cancel();
      return out.join("/");
    "##,
    ),
    (
        "disconnected",
        r##"
      var el = document.createElement("div");
      var a = el.animate([{ opacity: 0 },
        { opacity: 1 }], 1000);
      a.pause();
      a.currentTime = 100;
      var out = [a.playState, a.currentTime,
        el.getAnimations().length,
        document.getAnimations().indexOf(a)];
      a.cancel();
      return out.join("/");
    "##,
    ),
    (
        "animation-events-shape",
        r##"
      var e = new AnimationEvent("animationend",
        { animationName: "pulse", elapsedTime: 1.5,
          pseudoElement: "::before" });
      var t = new TransitionEvent("transitionend",
        { propertyName: "opacity", elapsedTime: 0.5 });
      return [
        AnimationEvent.name, AnimationEvent.length,
        e instanceof Event, e.animationName, e.elapsedTime,
        e.pseudoElement,
        Object.prototype.toString.call(e),
        TransitionEvent.name, TransitionEvent.length,
        t instanceof Event, t.propertyName, t.elapsedTime,
        t.pseudoElement,
        Object.prototype.toString.call(t)
      ].join("/");
    "##,
    ),
];

const ASYNC: &[(&str, &str)] = &[
    (
        "finished-natural",
        r##"
      var el = document.getElementById("a");
      var a = el.animate([{ opacity: 0 },
        { opacity: 1 }], 30);
      var events = [];
      a.onfinish = function (e) {
        events.push("onfinish:" + e.type + ":" +
          e.currentTime + ":" +
          (typeof e.timelineTime) + ":" +
          (e.target === a) + ":" +
          (e instanceof AnimationPlaybackEvent));
      };
      a.addEventListener("finish", function () {
        events.push("listener");
      });
      T("pending0", function () { return a.pending; });
      a.ready.then(function (r) {
        T("ready", function () {
          return (r === a) + "/" + a.pending;
        });
      });
      a.finished.then(function (r) {
        T("finished", function () {
          return (r === a) + "/" + a.playState + "/" +
            a.currentTime + "/" + events.join(",");
        });
        T("relevant", function () {
          return el.getAnimations().length;
        });
      });
    "##,
    ),
    (
        "cancel-rejects",
        r##"
      var el = document.getElementById("a");
      var a = el.animate([{ opacity: 0 },
        { opacity: 1 }], 10000);
      var oldFinished = a.finished;
      var events = [];
      a.oncancel = function (e) {
        events.push("oncancel:" + e.currentTime + ":" +
          (typeof e.timelineTime));
      };
      oldFinished.then(function () {
        T("finished", function () { return "resolved"; });
      }, function (e) {
        T("finished", function () {
          return "rejected:" + e.name + "/" + a.playState +
            "/" + a.currentTime + "/" +
            (a.finished !== oldFinished) + "/" +
            events.join(",");
        });
      });
      a.cancel();
      T("sync", function () {
        return a.playState + "/" + events.length;
      });
    "##,
    ),
    (
        "ready-pending",
        r##"
      var el = document.getElementById("a");
      var a = el.animate([{ opacity: 0 },
        { opacity: 1 }], 10000);
      T("pending-play", function () { return a.pending; });
      a.ready.then(function () {
        T("ready-play", function () {
          return a.pending + "/" + a.playState;
        });
        a.pause();
        T("pending-pause", function () {
          return a.pending + "/" + a.playState;
        });
        return a.ready;
      }).then(function () {
        T("ready-pause", function () {
          return a.pending + "/" + a.playState;
        });
        a.updatePlaybackRate(2);
        T("pending-rate", function () {
          return a.pending + "/" + a.playbackRate;
        });
        return a.ready;
      }).then(function () {
        T("ready-rate", function () {
          return a.pending + "/" + a.playbackRate;
        });
        a.cancel();
      });
    "##,
    ),
    (
        "finish-event",
        r##"
      var el = document.getElementById("a");
      var a = el.animate([{ opacity: 0 },
        { opacity: 1 }],
        { duration: 10000, fill: "forwards" });
      var count = 0;
      a.addEventListener("finish", function (e) {
        count++;
        T("event", function () {
          return count + ":" + e.currentTime + ":" +
            a.playState;
        });
      });
      a.finish();
      T("sync", function () {
        return a.playState + "/" + a.currentTime + "/" +
          count;
      });
      a.finished.then(function () {
        T("finished", function () {
          return count + "/" +
            el.getAnimations().length;
        });
        a.cancel();
      });
    "##,
    ),
    (
        "reverse-natural",
        r##"
      var el = document.getElementById("a");
      var a = el.animate([{ opacity: 0 },
        { opacity: 1 }], 40);
      a.pause();
      a.currentTime = 40;
      a.reverse();
      T("reversed", function () {
        return a.playbackRate + "/" + a.playState;
      });
      a.finished.then(function () {
        T("finished", function () {
          return a.playState + "/" + a.currentTime;
        });
      });
    "##,
    ),
    (
        "seek-finished-cycle",
        r##"
      var el = document.getElementById("a");
      var a = el.animate([{ opacity: 0 },
        { opacity: 1 }], 1000);
      a.pause();
      var first = a.finished;
      a.finish();
      first.then(function () {
        T("first", function () { return a.playState; });
        a.currentTime = 500;
        T("seek-back", function () {
          return a.playState + "/" + a.currentTime + "/" +
            (a.finished !== first);
        });
        var second = a.finished;
        a.finish();
        return second;
      }).then(function () {
        T("second", function () {
          return a.playState + "/" + a.currentTime;
        });
        a.cancel();
      });
    "##,
    ),
    (
        "css-async",
        r##"
      var el = document.getElementById("css");
      var a = el.getAnimations()[0];
      T("adopted", function () {
        return (a instanceof CSSAnimation) + "/" +
          a.animationName + "/" + a.playState;
      });
      a.pause();
      a.ready.then(function () {
        T("paused", function () {
          return a.playState + "/" + a.pending;
        });
        a.play();
        return a.ready;
      }).then(function () {
        T("playing", function () { return a.playState; });
        a.cancel();
      });
      a.finished.then(function () {
        T("finished", function () { return "resolved"; });
      }, function (e) {
        T("finished", function () {
          return "rejected:" + e.name + "/" + a.playState;
        });
      });
    "##,
    ),
];

#[test]
fn animation_sync_differential() {
    let (mut _guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, SYNC, 0);
    report("sync", SYNC.len(), &mismatches);
}

#[test]
fn animation_async_differential() {
    let (mut _guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, ASYNC, 1);
    report("async", ASYNC.len(), &mismatches);
}

/// Host forwarding is identical: both engines send the
/// same AnimateSpec to the DomHost and forward the same
/// play-state controls (QuickJS native capture, tok-js
/// op 1103).
#[test]
fn animation_host_forwarding() {
    use pluto_js::host::WaapiOp;
    let (mut _guard, mut realm) = realm();
    let script = "var a = document.getElementById('a')\
        .animate([{opacity: '0'}, {opacity: '1'}], \
        {duration: 1000, fill: 'forwards'}); \
        a.pause(); a.currentTime = 250; a.finish(); 'done'";
    // QuickJS
    let qlog = Arc::new(Mutex::new(
        pluto_js::bindings::test_host::TestHostLog::default(),
    ));
    let mut tab = TabJs::new(&RealmConfig::default()).expect("quickjs tab");
    tab.set_dom_host(Box::new(
        pluto_js::bindings::test_host::TestHost::from_html_with_log(DIFF_DOC, Arc::clone(&qlog)),
    ));
    let _ = tab.eval_value(&diff_wrap(script));
    // tok-js
    let tlog = Arc::new(Mutex::new(
        pluto_js::bindings::test_host::TestHostLog::default(),
    ));
    realm.set_dom_host(Box::new(
        pluto_js::bindings::test_host::TestHost::from_html_with_log(DIFF_DOC, Arc::clone(&tlog)),
    ));
    realm.set_visible(true);
    let _ = realm.eval_expr("__plutoResetAnimation()");
    let _ = realm.eval_expr(&diff_wrap(script));
    tok_teardown(&mut realm);
    for (label, log) in [("quick", &qlog), ("tok", &tlog)] {
        let logged = log.lock().unwrap();
        assert_eq!(logged.animate_requests.len(), 1, "{label}");
        let (_, _, spec) = &logged.animate_requests[0];
        assert_eq!(spec.duration_ms, 1000.0, "{label}");
        assert_eq!(spec.fill, "forwards", "{label}");
        let offsets: Vec<f32> = spec.steps.iter().map(|(o, _)| *o).collect();
        assert_eq!(offsets, vec![0.0, 1.0], "{label}");
        assert_eq!(
            spec.steps[1].1,
            vec![("opacity".to_string(), "1".to_string())],
            "{label}"
        );
        let ops: Vec<WaapiOp> = logged.waapi_controls.iter().map(|(_, _, op)| *op).collect();
        assert_eq!(
            ops,
            vec![WaapiOp::Pause, WaapiOp::Seek(250.0), WaapiOp::Finish],
            "{label}"
        );
    }
}

#[test]
fn animation_reset_restores_shape() {
    let (mut _guard, mut realm) = realm();
    tok_setup(&mut realm);
    let script = "typeof Animation + '/' + \
        typeof KeyframeEffect + '/' + \
        typeof Element.prototype.animate + '/' + \
        (document.timeline instanceof DocumentTimeline) + \
        '/' + document.getElementById('a')\
        .animate([{opacity: 0}, {opacity: 1}], 1000)\
        .playState";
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
    assert!(format!("{after:?}").contains("function/function/function/true/running"));
}
