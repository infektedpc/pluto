//! RT6 React proof (Erin 2026-12-18 Node/Deno/Bun/React/
//! WinterTC programme): real React 19.2.5 + ReactDOM 19.2.5
//! + scheduler 0.27.0 production CommonJS builds (vendored
//! verbatim in tests/fixtures/react/, see PROVENANCE.md
//! there; no CDN, no bundler) render a component tree in
//! tok-js inside Pluto, differential against the same build
//! + same app script under QuickJS in the same harness.
//!
//! The app is written with React.createElement calls --
//! exactly what a classic-runtime JSX transform emits; no
//! JSX/bundler claim. A tiny CommonJS shim maps the three
//! known specifiers (react, react-dom, react-dom/client,
//! scheduler) and provides the `process.env.NODE_ENV` the
//! production builds read; Pluto's page realm itself gains
//! no Node globals. Observables compared identical after
//! every step: container innerHTML, textContent, DOM
//! structure counts, effect/cleanup log, keyed-node identity
//! across a list reorder, and the unmounted container.
//! See tok-js docs/RUNTIME-COMPAT.md RT6.

use std::sync::Mutex;

use pluto_js::{EvalKind, JsEngine, JsValue, RealmConfig, TabJs, TokJsRealm};

static LOCK: Mutex<()> = Mutex::new(());

const REACT: &str = include_str!("fixtures/react/react.production.js");
const REACT_DOM: &str = include_str!("fixtures/react/react-dom.production.js");
const REACT_DOM_CLIENT: &str = include_str!("fixtures/react/react-dom-client.production.js");
const SCHEDULER: &str = include_str!("fixtures/react/scheduler.production.js");

const DIFF_DOC: &str = "<!doctype html><html><head><title>React</title>\
    </head><body><div id=\"root\"></div></body></html>";

fn diff_host() -> pluto_js::bindings::test_host::TestHost {
    pluto_js::bindings::test_host::TestHost::from_html(DIFF_DOC)
}

/// The one app script both engines run, byte-identical.
/// Async steps with a macrotask flush after each action so
/// React's scheduler (MessageChannel/setTimeout) settles the
/// same way in both realms.
fn app_script() -> String {
    let loader = format!(
        "globalThis.process = {{ env: {{ NODE_ENV: 'production' }}, \
         emit: function () {{}} }};\n\
         var __mods = {{}}; var __cache = {{}};\n\
         function __def(name, fn) {{ __mods[name] = fn; }}\n\
         function __req(name) {{\n\
           if (__cache[name]) return __cache[name].exports;\n\
           var m = {{ exports: {{}} }}; __cache[name] = m;\n\
           __mods[name](m, m.exports, __req);\n\
           return m.exports;\n\
         }}\n\
         __def('react', function (module, exports, require) {{\n{REACT}\n}});\n\
         __def('scheduler', function (module, exports, require) {{\n{SCHEDULER}\n}});\n\
         __def('react-dom', function (module, exports, require) {{\n{REACT_DOM}\n}});\n\
         __def('react-dom/client', function (module, exports, require) {{\n{REACT_DOM_CLIENT}\n}});\n"
    );
    let app = r##"
globalThis.__out = [];
globalThis.__done = false;
(async function () {
  var out = globalThis.__out;
  function snap(label) {
    var c = document.getElementById("root");
    out.push(label + " html=" + c.innerHTML);
    out.push(label + " text=" + c.textContent);
    out.push(label + " structure=div:" +
      c.querySelectorAll("div").length +
      " button:" + c.querySelectorAll("button").length +
      " li:" + c.querySelectorAll("li").length +
      " input:" + c.querySelectorAll("input").length);
  }
  async function flush() {
    for (var i = 0; i < 5; i++)
      await new Promise(function (r) { setTimeout(r, 0); });
  }
  try {
    var React = __req("react");
    var ReactDOM = __req("react-dom");
    var ReactDOMClient = __req("react-dom/client");
    var h = React.createElement;
    out.push("versions react=" + React.version +
      " react-dom=" + ReactDOM.version);
    out.push("shape createRoot=" +
      typeof ReactDOMClient.createRoot +
      " flushSync=" + typeof ReactDOM.flushSync +
      " useState=" + typeof React.useState +
      " useEffect=" + typeof React.useEffect);
    var effects = [];
    function App() {
      var countState = React.useState(0);
      var count = countState[0], setCount = countState[1];
      var itemsState = React.useState([
        { id: "a", label: "alpha" },
        { id: "b", label: "beta" },
        { id: "c", label: "gamma" }
      ]);
      var items = itemsState[0], setItems = itemsState[1];
      var textState = React.useState("hi");
      var text = textState[0], setText = textState[1];
      React.useEffect(function () {
        effects.push("effect:" + count);
        return function () { effects.push("cleanup:" + count); };
      }, [count]);
      return h("div", { className: "app", id: "app" },
        h("h1", null, "Counter"),
        h("p", { id: "count" }, "count:", count),
        h("button", {
          id: "inc", type: "button",
          onClick: function () { setCount(count + 1); }
        }, "increment"),
        h("button", {
          id: "shuffle", type: "button",
          onClick: function () {
            setItems([
              { id: "c", label: "gamma" },
              { id: "a", label: "alpha!" },
              { id: "d", label: "delta" }
            ]);
          }
        }, "shuffle"),
        h("ul", { id: "items" }, items.map(function (item) {
          return h("li", { key: item.id, "data-id": item.id },
            item.label);
        })),
        h("input", {
          id: "name", value: text,
          onChange: function (e) { setText(e.target.value); }
        }),
        h("span", { id: "echo" }, "echo:", text));
    }
    var container = document.getElementById("root");
    var root = ReactDOMClient.createRoot(container);
    ReactDOM.flushSync(function () { root.render(h(App)); });
    await flush();
    snap("mount");
    out.push("effects=" + effects.join(","));
    var liB = container.querySelector('[data-id="b"]');
    var liA = container.querySelector('[data-id="a"]');
    out.push("keyed-before b=" + (liB && liB.textContent) +
      " a=" + (liA && liA.textContent));

    document.getElementById("inc").click();
    await flush();
    snap("click1");
    out.push("effects=" + effects.join(","));

    document.getElementById("inc").dispatchEvent(
      new MouseEvent("click", { bubbles: true, cancelable: true }));
    await flush();
    snap("click2");

    document.getElementById("shuffle").click();
    await flush();
    snap("shuffle");
    var liA2 = container.querySelector('[data-id="a"]');
    out.push("keyed-identity a-same-node=" + (liA2 === liA) +
      " b-removed=" +
      (container.querySelector('[data-id="b"]') === null) +
      " order=" + Array.prototype.map.call(
        container.querySelectorAll("li"),
        function (li) { return li.getAttribute("data-id"); }
      ).join(","));

    var input = document.getElementById("name");
    // Type like a user: React tracks the value through its
    // own descriptor on the node, so set through the
    // prototype setter (the testing-library native-setter
    // shape), then dispatch the input event.
    var proto = Object.getPrototypeOf(input);
    var desc = null;
    while (proto && !desc) {
      desc = Object.getOwnPropertyDescriptor(proto, "value");
      proto = Object.getPrototypeOf(proto);
    }
    out.push("input-setter=" + !!(desc && desc.set));
    if (desc && desc.set) desc.set.call(input, "hello react");
    else input.value = "hello react";
    out.push("input-value=" + input.value);
    input.dispatchEvent(
      new Event("input", { bubbles: true, cancelable: true }));
    await flush();
    snap("input");

    // Node.nodeValue: character data reads/writes through,
    // elements read null and ignore writes (RT6 gap: this
    // accessor was missing in both engines, so React text
    // updates landed as expandos and never painted).
    var countEl = document.getElementById("count");
    var textNode = countEl.childNodes[countEl.childNodes.length - 1];
    out.push("nodeValue text=" + textNode.nodeValue +
      " element=" + countEl.nodeValue);
    textNode.nodeValue = "2";
    document.getElementById("count").nodeValue = "ignored";
    snap("nodeValue");

    root.unmount();
    await flush();
    snap("unmount");
    out.push("effects=" + effects.join(","));

    var root2 = ReactDOMClient.createRoot(container);
    ReactDOM.flushSync(function () { root2.render(h(App)); });
    await flush();
    snap("remount");
    root2.unmount();
    await flush();
    snap("unmount2");
    out.push("effects=" + effects.join(","));
  } catch (e) {
    out.push("throw:" + (e && e.name) + ":" + (e && e.message));
  }
  globalThis.__done = true;
})();
"##;
    format!("{loader}{app}")
}

fn run_quick(script: &str) -> (String, Vec<(String, String)>, usize) {
    let mut tab = TabJs::new(&RealmConfig::default()).expect("quickjs tab");
    tab.set_dom_host(Box::new(diff_host()));
    let _ = tab.eval_script(script, "react-proof.js");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let _ = tab.run_until_idle();
        let done = tab
            .eval_value("__done === true")
            .unwrap_or(JsValue::Bool(false));
        if done == JsValue::Bool(true) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "quick react proof timed out"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let value = tab
        .eval_value("__out.join('\\n')")
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    let errors = tab.script_errors().len();
    let console = tab.take_console_lines();
    (format!("{value:?}"), console, errors)
}

fn run_tok(realm: &mut TokJsRealm, script: &str) -> (String, Vec<(String, String)>, usize) {
    realm.set_dom_host(Box::new(diff_host()));
    realm.set_visible(true);
    realm.take_script_errors();
    realm.take_console_lines();
    realm.reset_observers_custom_elements_selection();
    let _ = realm.eval_expr("__plutoResetStageL()");
    realm.set_virtual_clock(false);
    let _ = realm.eval(EvalKind::Classic, script, "react-proof.js");
    let _ = realm.script_task_checkpoint();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let _ = realm.run_turn();
        let done = realm
            .eval_expr("__done === true")
            .unwrap_or(JsValue::Bool(false));
        if done == JsValue::Bool(true) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "tok react proof timed out"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let value = realm
        .eval_expr("__out.join('\\n')")
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    let errors = realm.take_script_errors().len();
    let console = realm.take_console_lines();
    realm.reset_timers();
    realm.reset_observers_custom_elements_selection();
    let _ = realm.eval_expr("__plutoResetStageL()");
    realm.clear_dom_host();
    (format!("{value:?}"), console, errors)
}

#[test]
fn react_dom_proof_differential() {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let script = app_script();
    let (quick, quick_console, quick_errors) = run_quick(&script);
    let mut realm = TokJsRealm::new().expect("claim tok-js realm");
    let (tok, tok_console, tok_errors) = run_tok(&mut realm, &script);
    eprintln!("react proof quick:\n{quick}");
    eprintln!("react proof tok:\n{tok}");
    assert_eq!(quick, tok, "react observables differ between engines");
    assert_eq!(
        quick_console, tok_console,
        "react console lines differ between engines"
    );
    assert_eq!(quick_errors, 0, "quick script errors");
    assert_eq!(tok_errors, 0, "tok script errors");
    // The proof actually rendered and updated, not just
    // identically failed.
    for needle in [
        "versions react=19.2.5 react-dom=19.2.5",
        "count:0",
        "count:1",
        "count:2",
        "effects=effect:0,cleanup:0,effect:1,cleanup:1,effect:2",
        "keyed-identity a-same-node=true b-removed=true order=c,a,d",
        "echo:hello react",
        "unmount html=",
        "remount",
    ] {
        assert!(tok.contains(needle), "missing {needle:?} in:\n{tok}");
    }
    assert!(!tok.contains("throw:"), "app threw:\n{tok}");
}
