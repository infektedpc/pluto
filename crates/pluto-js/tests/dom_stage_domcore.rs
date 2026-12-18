//! DOM core + events interface-shape round R3 differential
//! tests (Erin 2026-12-18 top-50 Web API interfaces):
//! Window / Document / Element / HTMLElement / Node /
//! EventTarget / Event + Mouse/Keyboard/Pointer/Custom/
//! Message subclasses / Navigator / Location / History /
//! NodeList / HTMLCollection / DocumentFragment /
//! HTMLAnchor/Image/Input/FormElement / CharacterData /
//! Text / Comment / Attr / NamedNodeMap. One shared
//! implementation (src/bindings/dom_core_family.js) runs
//! verbatim in both engines over native prototype chains;
//! these scripts pin identical observables. See tok-js
//! docs/WEB-API-TOP50.md R3.

use std::sync::Mutex;

use pluto_js::{EvalKind, JsEngine, JsValue, RealmConfig, TabJs, TokJsRealm};

static LOCK: Mutex<()> = Mutex::new(());

fn realm() -> (std::sync::MutexGuard<'static, ()>, TokJsRealm) {
    let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    (guard, TokJsRealm::new().expect("claim tok-js realm"))
}

const DIFF_DOC: &str = "<!doctype html><html><head><title>Test Page</title></head><body><div id=\"d\" class=\"c1 c2\" data-x=\"1\" data-foo-bar=\"2\"><p id=\"para\">hello</p><!--note--></div><a id=\"a\" href=\"/x\">link</a><img id=\"i\" src=\"/i.png\" alt=\"pic\"><form id=\"f\" action=\"/go\" method=\"post\"><input name=\"n1\" value=\"v1\"><input name=\"n2\" type=\"checkbox\" checked><select name=\"s\"><option>one</option><option selected>two</option></select></form></body></html>";

fn diff_host() -> pluto_js::bindings::test_host::TestHost {
    pluto_js::bindings::test_host::TestHost::from_html(DIFF_DOC)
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
    let value = tab
        .eval_value(&diff_wrap(script))
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    let console = tab.take_console_lines();
    format!("{value:?}|{console:?}")
}

fn diff_tok(realm: &mut TokJsRealm, script: &str) -> String {
    realm.set_dom_host(Box::new(diff_host()));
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
    realm.clear_dom_host();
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
            let q = diff_async_quick(script);
            let t = diff_async_tok(realm, script);
            (q, t)
        } else {
            let q = diff_quick(script);
            let t = diff_tok(realm, script);
            (q, t)
        };
        if quick != tok {
            mismatches.push((name.to_string(), quick, tok));
        }
    }
    mismatches
}

const SYNC: &[(&str, &str)] = &[
    (
        "ctor-shape",
        r##"
        var out = [];
        ["Window","Document","HTMLDocument","XMLDocument",
         "Element","HTMLElement","Node","EventTarget","Event",
         "UIEvent","Navigator","Location","History",
         "MouseEvent","KeyboardEvent","PointerEvent",
         "CustomEvent","MessageEvent","DocumentFragment",
         "HTMLAnchorElement","HTMLImageElement",
         "HTMLInputElement","HTMLFormElement","HTMLDivElement",
         "CharacterData","Text","Comment","Attr",
         "NamedNodeMap","NodeList","HTMLCollection",
         "HTMLFormControlsCollection","DOMTokenList",
         "DOMStringMap","SVGElement"]
        .forEach(function (n) {
          var C = globalThis[n];
          var d = Object.getOwnPropertyDescriptor(globalThis, n);
          var pd = C && Object.getOwnPropertyDescriptor(C, "prototype");
          out.push(n + "=" + typeof C + "/" + (C && C.name) + "/" +
            (C && C.length) + "/tag=" +
            (C && C.prototype && C.prototype[Symbol.toStringTag]) +
            "/ctor=" + (C && C.prototype &&
              C.prototype.constructor === C) +
            "/g=" + (d && [d.writable, d.enumerable,
              d.configurable].join("")) +
            "/pd=" + (pd && [pd.writable, pd.enumerable,
              pd.configurable].join("")) +
            "/parent=" + (C && C.prototype &&
              Object.getPrototypeOf(C.prototype) &&
              Object.getPrototypeOf(C.prototype)[Symbol.toStringTag]));
        });
        return out.join("\n");
        "##,
    ),
    (
        "instanceof-matrix",
        r##"
        var d = document.getElementById("d");
        var a = document.getElementById("a");
        var img = document.getElementById("i");
        var form = document.getElementById("f");
        var input = form.querySelector("input");
        var text = document.getElementById("para").firstChild;
        var comment = d.childNodes[1];
        var frag = document.createDocumentFragment();
        var svg = document.createElementNS(
          "http://www.w3.org/2000/svg", "svg");
        var unknown = document.createElement("unknowntag");
        function io(o, names) {
          return names.map(function (n) {
            return n + "=" + (o instanceof globalThis[n]);
          }).join(",");
        }
        return [
          "window " + io(window, ["Window","EventTarget"]) +
            " tag=" + Object.prototype.toString.call(window) +
            " self=" + (self === window) +
            " protoIsWindowProto=" +
            (Object.getPrototypeOf(window) === Window.prototype),
          "document " + io(document,
            ["HTMLDocument","Document","Node","EventTarget",
             "XMLDocument"]) +
            " tag=" + Object.prototype.toString.call(document),
          "div " + io(d, ["HTMLDivElement","HTMLElement",
            "Element","Node","EventTarget"]) +
            " tag=" + Object.prototype.toString.call(d),
          "a " + io(a, ["HTMLAnchorElement","HTMLElement",
            "Element"]),
          "img " + io(img, ["HTMLImageElement","HTMLElement"]),
          "form " + io(form, ["HTMLFormElement","HTMLElement"]),
          "input " + io(input,
            ["HTMLInputElement","HTMLElement"]),
          "text " + io(text,
            ["Text","CharacterData","Node","Comment"]) +
            " data=" + text.data,
          "comment " + io(comment,
            ["Comment","CharacterData","Node","Text"]) +
            " data=" + comment.data,
          "frag " + io(frag,
            ["DocumentFragment","Node","EventTarget"]),
          "svg " + io(svg, ["Element","HTMLElement","Node"]) +
            " ns=" + svg.namespaceURI,
          "unknown " + io(unknown, ["HTMLElement","Element"]) +
            " ctor=" + unknown.constructor.name,
          "navigator " + io(navigator, ["Navigator"]) +
            " tag=" + Object.prototype.toString.call(navigator),
          "location " + io(location, ["Location"]) +
            " tag=" + Object.prototype.toString.call(location),
          "history " + io(history, ["History"]) +
            " tag=" + Object.prototype.toString.call(history),
          "body " + io(document.body,
            ["HTMLBodyElement","HTMLElement"]),
          "html " + io(document.documentElement,
            ["HTMLHtmlElement","HTMLElement"]),
          "head " + io(document.head,
            ["HTMLHeadElement","HTMLElement"]),
          "attr " + io(d.attributes[0],
            ["Attr","Node","EventTarget"]),
          "namednodemap " + io(d.attributes, ["NamedNodeMap"]),
          "classList " + io(d.classList, ["DOMTokenList"]),
          "dataset " + io(d.dataset, ["DOMStringMap"]),
          "childNodes " + io(d.childNodes,
            ["NodeList","HTMLCollection"]),
          "children " + io(d.children,
            ["HTMLCollection","NodeList"]),
          "HTMLElementProtoDistinct=" +
            (HTMLElement.prototype !== Element.prototype) +
            " htmlProtoIoElement=" +
            (HTMLElement.prototype instanceof Element) +
            " elementProtoIoHTMLElement=" +
            (Element.prototype instanceof HTMLElement),
          "TextProtoDistinct=" +
            (Text.prototype !== Comment.prototype)
        ].join("\n");
        "##,
    ),
    (
        "illegal-ctors",
        r##"
        var out = [];
        ["Window","Document","HTMLDocument","XMLDocument",
         "Element","Node","Navigator","Location","History",
         "CharacterData","Attr","NamedNodeMap","NodeList",
         "HTMLCollection","HTMLFormControlsCollection",
         "DocumentFragment","HTMLAnchorElement",
         "HTMLImageElement","HTMLInputElement",
         "HTMLFormElement","DOMTokenList","DOMStringMap",
         "SVGElement"]
        .forEach(function (n) {
          try { new globalThis[n](); out.push(n + "=constructed"); }
          catch (e) { out.push(n + "=" + e.name + ":" + e.message); }
        });
        try { new HTMLElement(); out.push("HTMLElement=constructed"); }
        catch (e) { out.push("HTMLElement=" + e.name + ":" + e.message); }
        ["EventTarget","Event","MouseEvent","Text","Comment"]
        .forEach(function (n) {
          try {
            var v = globalThis[n]("x");
            out.push(n + "-no-new=returned");
          } catch (e) {
            out.push(n + "-no-new=" + e.name);
          }
        });
        return out.join("\n");
        "##,
    ),
    (
        "window-navigator-location-history",
        r##"
        var out = [];
        out.push("href=" + location.href);
        out.push("protocol=" + location.protocol +
          " host=" + location.host +
          " pathname=" + location.pathname);
        out.push("locationToString=" + String(location));
        out.push("docLocationSame=" +
          (document.location === location) +
          " winNavSame=" + (window.navigator === navigator) +
          " winHistSame=" + (window.history === history) +
          " winDocSame=" + (window.document === document));
        out.push("navUA=" + typeof navigator.userAgent + "/" +
          (navigator.userAgent.length > 0) +
          " language=" + typeof navigator.language +
          " onLine=" + typeof navigator.onLine +
          " platform=" + typeof navigator.platform);
        out.push("historyLen=" + history.length +
          " state=" + history.state);
        history.pushState({ n: 1 }, "", "/pushed");
        out.push("afterPush len=" + history.length +
          " state=" + JSON.stringify(history.state) +
          " pathname=" + location.pathname);
        history.replaceState({ n: 2 }, "", "/replaced");
        out.push("afterReplace len=" + history.length +
          " state=" + JSON.stringify(history.state) +
          " pathname=" + location.pathname);
        out.push("protoMembers=" +
          ["document","navigator","location","history",
           "window","self"].map(function (n) {
            var d = Object.getOwnPropertyDescriptor(
              Window.prototype, n);
            return n + ":" + (d && typeof d.get);
          }).join(","));
        out.push("navProtoUA=" + typeof Object
          .getOwnPropertyDescriptor(Navigator.prototype,
            "userAgent"));
        out.push("locProtoHref=" + typeof Object
          .getOwnPropertyDescriptor(Location.prototype, "href")
          .get);
        out.push("histProto=" +
          ["length","state","pushState","back"].map(
            function (n) {
              var d = Object.getOwnPropertyDescriptor(
                History.prototype, n);
              return n + ":" + (d &&
                (d.get ? "function" : typeof d.value));
            }).join(","));
        return out.join("\n");
        "##,
    ),
    (
        "nodelist",
        r##"
        var d = document.getElementById("d");
        var cn = d.childNodes;
        var out = [];
        out.push("identity=" + (d.childNodes === cn) +
          " isArray=" + Array.isArray(cn) +
          " tag=" + Object.prototype.toString.call(cn) +
          " len=" + cn.length +
          " item0=" + cn.item(0).tagName +
          " item9=" + cn.item(9) +
          " index1Type=" + cn[1].nodeType);
        var seen = [];
        cn.forEach(function (n, i, list) {
          seen.push(i + ":" + n.nodeType + ":" +
            (list === cn));
        });
        out.push("forEach=" + seen.join(","));
        out.push("from=" + Array.from(cn).length +
          " spreadKeys=" + Array.from(cn.keys()).join(",") +
          " entries=" + Array.from(cn.entries()).map(
            function (e) { return e[0]; }).join(",") +
          " values=" + Array.from(cn.values()).length);
        var q = document.querySelectorAll("p, a");
        out.push("qsa len=" + q.length +
          " io=" + (q instanceof NodeList) +
          " item1=" + q.item(1).tagName);
        var span = document.createElement("span");
        d.appendChild(span);
        out.push("live cn=" + cn.length +
          " last=" + cn[cn.length - 1].tagName +
          " qsaStatic=" + q.length);
        d.removeChild(span);
        out.push("liveAfterRemove=" + cn.length);
        out.push("keys=" + Object.keys(cn).join(",") +
          " has0=" + ("0" in cn) + " has9=" + ("9" in cn));
        var frag = document.createDocumentFragment();
        frag.appendChild(document.createElement("b"));
        out.push("fragQsa=" +
          frag.querySelectorAll("b").length +
          " fragChildren=" + frag.children.length +
          " fragChildNodes=" + frag.childNodes.length);
        out.push("proto=" +
          ["length","item","forEach","entries","keys",
           "values"].map(function (n) {
            var desc = Object.getOwnPropertyDescriptor(
              NodeList.prototype, n);
            return n + ":" + (desc &&
              (desc.get ? "function" : typeof desc.value)) +
              "/" + (desc && desc.enumerable);
          }).join(",") +
          " iter=" + (NodeList.prototype[Symbol.iterator] ===
            NodeList.prototype.values));
        return out.join("\n");
        "##,
    ),
    (
        "htmlcollection",
        r##"
        var out = [];
        var children = document.body.children;
        out.push("identity=" +
          (document.body.children === children) +
          " io=" + (children instanceof HTMLCollection) +
          " ioNL=" + (children instanceof NodeList) +
          " tag=" + Object.prototype.toString.call(children) +
          " len=" + children.length +
          " item0=" + children.item(0).tagName +
          " item99=" + children.item(99) +
          " namedF=" + children.namedItem("f").tagName +
          " namedProp=" + children.f.tagName +
          " namedMissing=" + children.namedItem("nope") +
          " forEach=" + typeof children.forEach);
        out.push("from=" + Array.from(children).map(
          function (el) { return el.tagName; }).join(","));
        var byTag = document.getElementsByTagName("input");
        out.push("byTag len=" + byTag.length +
          " io=" + (byTag instanceof HTMLCollection) +
          " named=" + byTag.namedItem("n1").value);
        var byClass = document.getElementsByClassName("c1");
        var byClassEmpty =
          document.getElementsByClassName("nope-class");
        out.push("byClass=" + byClass.length +
          " empty=" + byClassEmpty.length +
          " emptyIo=" +
          (byClassEmpty instanceof HTMLCollection));
        out.push("forms=" + document.forms.length +
          " formsIo=" +
          (document.forms instanceof HTMLCollection) +
          " formsNamed=" + document.forms.namedItem("f").id +
          " images=" + document.images.length +
          " links=" + document.links.length);
        var form = document.getElementById("f");
        out.push("formElements=" + form.elements.length +
          " ioFormControls=" + (form.elements instanceof
            HTMLFormControlsCollection) +
          " ioHTMLCollection=" + (form.elements instanceof
            HTMLCollection) +
          " tag=" + Object.prototype.toString.call(
            form.elements) +
          " named=" + form.elements.namedItem("n2").type);
        var select = form.querySelector("select");
        out.push("options=" + select.options.length +
          " optionsIo=" +
          (select.options instanceof HTMLCollection));
        var extra = document.createElement("section");
        document.body.appendChild(extra);
        out.push("live children=" + children.length +
          " last=" + children[children.length - 1].tagName);
        document.body.removeChild(extra);
        out.push("liveAfterRemove=" + children.length);
        out.push("proto=" +
          ["length","item","namedItem"].map(function (n) {
            var desc = Object.getOwnPropertyDescriptor(
              HTMLCollection.prototype, n);
            return n + ":" + (desc &&
              (desc.get ? "function" : typeof desc.value));
          }).join(","));
        return out.join("\n");
        "##,
    ),
    (
        "events-shape",
        r##"
        function shape(e, C) {
          return C.name + " ioEvent=" + (e instanceof Event) +
            " ioSelf=" + (e instanceof C) +
            " tag=" + Object.prototype.toString.call(e) +
            " type=" + e.type +
            " ownKeys=" + Object.keys(e).join(",") +
            " bubbles=" + e.bubbles +
            " cancelable=" + e.cancelable +
            " composed=" + e.composed +
            " target=" + e.target +
            " currentTarget=" + e.currentTarget +
            " phase=" + e.eventPhase +
            " prevented=" + e.defaultPrevented +
            " trusted=" + e.isTrusted +
            " ts=" + typeof e.timeStamp;
        }
        var out = [
          shape(new Event("x", { bubbles: true,
            cancelable: true, composed: true }), Event),
          shape(new UIEvent("u", { detail: 3 }), UIEvent),
          shape(new MouseEvent("click", { clientX: 3,
            clientY: 4, screenX: 5, button: 1, buttons: 2,
            ctrlKey: true }), MouseEvent),
          shape(new KeyboardEvent("keydown", { key: "a",
            code: "KeyA", repeat: true }), KeyboardEvent),
          shape(new PointerEvent("pointerdown",
            { pointerId: 7, pointerType: "mouse",
              isPrimary: true }), PointerEvent),
          shape(new CustomEvent("y", { detail: 42 }),
            CustomEvent),
          shape(new MessageEvent("message",
            { data: "hi", origin: "https://example.com" }),
            MessageEvent)
        ];
        var mouse = new MouseEvent("click",
          { clientX: 3, ctrlKey: true });
        out.push("mouseFields=" + [mouse.clientX, mouse.screenX,
          mouse.ctrlKey, mouse.shiftKey, mouse.button,
          mouse.relatedTarget, mouse.detail, mouse.view,
          mouse.offsetX].join(",") +
          " modifier=" + mouse.getModifierState("Control"));
        var kb = new KeyboardEvent("keydown",
          { key: "a", code: "KeyA", altKey: true });
        out.push("kbFields=" + [kb.key, kb.code, kb.location,
          kb.repeat, kb.isComposing, kb.altKey].join(",") +
          " modifier=" + kb.getModifierState("Alt"));
        var ptr = new PointerEvent("pointerdown",
          { pointerId: 7, pressure: 0.5 });
        out.push("ptrFields=" + [ptr.pointerId, ptr.width,
          ptr.pressure, ptr.pointerType, ptr.isPrimary,
          ptr.clientX].join(","));
        out.push("customDetail=" +
          new CustomEvent("y", { detail: 42 }).detail +
          " messageData=" +
          new MessageEvent("message", { data: "hi" }).data);
        out.push("constants=" + [Event.NONE,
          Event.CAPTURING_PHASE, Event.AT_TARGET,
          Event.BUBBLING_PHASE, Event.prototype.AT_TARGET,
          Node.ELEMENT_NODE, Node.TEXT_NODE,
          Node.COMMENT_NODE, Node.DOCUMENT_NODE,
          Node.DOCUMENT_FRAGMENT_NODE,
          Node.prototype.ELEMENT_NODE,
          KeyboardEvent.DOM_KEY_LOCATION_LEFT].join(","));
        var ev = new Event("z", { cancelable: true });
        ev.preventDefault();
        out.push("preventDefault=" + ev.defaultPrevented +
          " returnValue=" + ev.returnValue);
        var ev2 = new Event("z");
        ev2.preventDefault();
        out.push("preventDefaultNonCancelable=" +
          ev2.defaultPrevented);
        ev2.initEvent("w", true, false);
        out.push("initEvent=" + ev2.type + "/" + ev2.bubbles +
          "/" + ev2.cancelable);
        out.push("composedPathEmpty=" +
          new Event("q").composedPath().length);
        try {
          Object.getOwnPropertyDescriptor(Event.prototype,
            "type").get.call({});
          out.push("brand=no-throw");
        } catch (e) { out.push("brand=" + e.name); }
        out.push("protoDesc=" +
          [["Event","type"],["Event","target"],
           ["CustomEvent","detail"],["MouseEvent","clientX"],
           ["KeyboardEvent","key"],["PointerEvent","pointerId"],
           ["MessageEvent","data"]].map(function (pair) {
            var d = Object.getOwnPropertyDescriptor(
              globalThis[pair[0]].prototype, pair[1]);
            return pair[0] + "." + pair[1] + ":" +
              (d && typeof d.get) + "/" + (d && d.enumerable) +
              "/" + (d && d.configurable);
          }).join(","));
        return out.join("\n");
        "##,
    ),
    (
        "eventtarget-dispatch",
        r##"
        var out = [];
        var target = new EventTarget();
        out.push("standalone io=" +
          (target instanceof EventTarget) +
          " tag=" + Object.prototype.toString.call(target));
        var seen = [];
        target.addEventListener("x", function (e) {
          seen.push("a:" + (e.target === target) + ":" +
            (e.currentTarget === target) + ":" +
            e.eventPhase + ":" + e.composedPath().length);
        });
        target.addEventListener("x", function () {
          seen.push("b");
        }, { once: true });
        target.dispatchEvent(new Event("x"));
        target.dispatchEvent(new Event("x"));
        out.push("standaloneDispatch=" + seen.join(","));
        var order = [];
        var d = document.getElementById("d");
        var p = document.getElementById("para");
        document.addEventListener("click", function (e) {
          order.push("doc-cap:" + e.eventPhase);
        }, true);
        d.addEventListener("click", function (e) {
          order.push("div-bubble:" + e.eventPhase + ":" +
            (e.target === p) + ":" +
            (e.currentTarget === d));
        });
        p.addEventListener("click", function (e) {
          order.push("p-target:" + e.eventPhase + ":" +
            e.composedPath().map(function (n) {
              return n === window ? "window"
                : n === document ? "document"
                : n.tagName || n.nodeName;
            }).join(">"));
        });
        window.addEventListener("click", function () {
          order.push("win-bubble");
        });
        var ret = p.dispatchEvent(new MouseEvent("click",
          { bubbles: true, cancelable: true }));
        out.push("order=" + order.join(",") + " ret=" + ret);
        var stopped = [];
        d.addEventListener("stop-test", function (e) {
          stopped.push("div");
          e.stopPropagation();
        });
        document.addEventListener("stop-test", function () {
          stopped.push("doc");
        });
        p.dispatchEvent(new Event("stop-test",
          { bubbles: true }));
        out.push("stopPropagation=" + stopped.join(","));
        var prevented = p.dispatchEvent(new Event("click",
          { bubbles: true, cancelable: true }));
        out.push("dispatchReturn=" + prevented);
        return out.join("\n");
        "##,
    ),
    (
        "subclassing",
        r##"
        var out = [];
        function t(label, fn) {
          try { out.push(label + "=" + fn()); }
          catch (e) {
            out.push(label + "=THROW " + e.name + ":" +
              e.message);
          }
        }
        t("EventTargetSub", function () {
          class S extends EventTarget {}
          var s = new S();
          var got = 0;
          s.addEventListener("x", function () { got++; });
          s.dispatchEvent(new Event("x"));
          return (s instanceof EventTarget) + "/" + got +
            "/" + Object.prototype.toString.call(s);
        });
        t("EventSub", function () {
          class S extends Event {}
          var e = new S("x", { bubbles: true });
          return (e instanceof Event) + "/" + e.type + "/" +
            e.bubbles + "/" +
            Object.prototype.toString.call(e);
        });
        t("CustomEventSub", function () {
          class S extends CustomEvent {}
          var e = new S("x", { detail: 9 });
          return (e instanceof CustomEvent) + "/" +
            (e instanceof Event) + "/" + e.detail;
        });
        t("MouseEventSub", function () {
          class S extends MouseEvent {}
          var e = new S("click", { clientX: 8 });
          return (e instanceof MouseEvent) + "/" + e.clientX;
        });
        t("HTMLElementSub", function () {
          class S extends HTMLElement {}
          customElements.define("x-domcore-el", S);
          var e = document.createElement("x-domcore-el");
          var direct = new S();
          return (e instanceof S) + "/" +
            (e instanceof HTMLElement) + "/" +
            (e instanceof Element) + "/" + e.tagName + "/" +
            (direct instanceof S) + "/" + direct.tagName;
        });
        t("NodeListSubIllegal", function () {
          class S extends NodeList {}
          try { new S(); return "constructed"; }
          catch (e) { return e.name; }
        });
        return out.join("\n");
        "##,
    ),
    (
        "characterdata",
        r##"
        var out = [];
        var text = new Text("hello");
        out.push("text io=" + (text instanceof Text) + "/" +
          (text instanceof CharacterData) + " data=" +
          text.data + " len=" + text.length +
          " nodeType=" + text.nodeType);
        text.appendData(" world");
        out.push("appendData=" + text.data +
          " substring=" + text.substringData(6, 5));
        text.insertData(5, ",");
        text.deleteData(5, 1);
        text.replaceData(0, 5, "HELLO");
        out.push("mutators=" + text.data);
        var comment = new Comment("note");
        out.push("comment io=" + (comment instanceof Comment) +
          "/" + (comment instanceof CharacterData) +
          " data=" + comment.data + " len=" + comment.length);
        var host = document.createElement("div");
        var t1 = document.createTextNode("abc");
        host.appendChild(t1);
        var t2 = t1.splitText(1);
        out.push("splitText=" + t1.data + "/" + t2.data +
          " whole=" + t1.wholeText +
          " childNodes=" + host.childNodes.length);
        var para = document.getElementById("para");
        para.firstChild.data = "changed";
        out.push("dataSetter=" + para.textContent);
        try {
          text.substringData(99, 1);
          out.push("substringOob=no-throw");
        } catch (e) { out.push("substringOob=" + e.name); }
        out.push("protoDesc=" +
          ["data","length","appendData","substringData"].map(
            function (n) {
              var d = Object.getOwnPropertyDescriptor(
                CharacterData.prototype, n);
              return n + ":" + (d &&
                (d.get ? "function" : typeof d.value));
            }).join(","));
        return out.join("\n");
        "##,
    ),
    (
        "attr-namednodemap",
        r##"
        var d = document.getElementById("d");
        var map = d.attributes;
        var out = [];
        out.push("identity=" + (d.attributes === map) +
          " io=" + (map instanceof NamedNodeMap) +
          " tag=" + Object.prototype.toString.call(map) +
          " len=" + map.length +
          " item0=" + map.item(0).name +
          " item99=" + map.item(99) +
          " getNamedItem=" + map.getNamedItem("class").value +
          " namedProp=" + map.id.value +
          " missing=" + map.getNamedItem("nope"));
        var attr = map.getNamedItem("data-x");
        out.push("attr io=" + (attr instanceof Attr) + "/" +
          (attr instanceof Node) + " name=" + attr.name +
          " value=" + attr.value + " nodeType=" +
          attr.nodeType + " nodeName=" + attr.nodeName +
          " owner=" + (attr.ownerElement === d) +
          " specified=" + attr.specified +
          " identity=" + (d.getAttributeNode("data-x") ===
            attr) +
          " indexIdentity=" + (map[2] === attr ||
            map.getNamedItem("data-x") === attr));
        attr.value = "99";
        out.push("attrValueSetter=" + d.getAttribute("data-x"));
        d.setAttribute("data-new", "7");
        out.push("live len=" + map.length +
          " new=" + map.getNamedItem("data-new").value);
        var created = document.createAttribute("title");
        out.push("created io=" + (created instanceof Attr) +
          " name=" + created.name + " value=" +
          JSON.stringify(created.value) + " owner=" +
          created.ownerElement);
        created.value = "hi";
        var replaced = map.setNamedItem(created);
        out.push("setNamedItem replaced=" + replaced +
          " getAttr=" + d.getAttribute("title") +
          " ownerNow=" + (created.ownerElement === d));
        var removed = map.removeNamedItem("title");
        out.push("removeNamedItem=" + removed.name + "/" +
          d.getAttribute("title") + " len=" + map.length);
        try {
          map.removeNamedItem("title");
          out.push("removeMissing=no-throw");
        } catch (e) { out.push("removeMissing=" + e.name); }
        out.push("proto=" +
          ["length","item","getNamedItem","setNamedItem",
           "removeNamedItem","getNamedItemNS",
           "setNamedItemNS","removeNamedItemNS"].map(
            function (n) {
              var desc = Object.getOwnPropertyDescriptor(
                NamedNodeMap.prototype, n);
              return n + ":" + (desc &&
                (desc.get ? "function" : typeof desc.value));
            }).join(","));
        return out.join("\n");
        "##,
    ),
    (
        "dataset-classlist",
        r##"
        var d = document.getElementById("d");
        var out = [];
        out.push("dataset identity=" +
          (d.dataset === d.dataset) +
          " io=" + (d.dataset instanceof DOMStringMap) +
          " x=" + d.dataset.x + " fooBar=" +
          d.dataset.fooBar +
          " keys=" + Object.keys(d.dataset).sort().join(","));
        d.dataset.newKey = "v";
        out.push("datasetSet=" + d.getAttribute("data-new-key") +
          " read=" + d.dataset.newKey);
        delete d.dataset.newKey;
        out.push("datasetDelete=" +
          d.getAttribute("data-new-key"));
        out.push("classList identity=" +
          (d.classList === d.classList) +
          " io=" + (d.classList instanceof DOMTokenList) +
          " value=" + d.classList.value +
          " len=" + d.classList.length +
          " contains=" + d.classList.contains("c1") +
          " item=" + d.classList.item(1));
        d.classList.add("c3");
        d.classList.remove("c1");
        out.push("classListMutate=" + d.className +
          " toggle=" + d.classList.toggle("c2") + "/" +
          d.className);
        var seen = [];
        d.classList.forEach(function (t) { seen.push(t); });
        out.push("classListForEach=" + seen.join(",") +
          " from=" + Array.from(d.classList).join(","));
        out.push("datasetDescHTMLElement=" + typeof Object
          .getOwnPropertyDescriptor(HTMLElement.prototype,
            "dataset").get);
        return out.join("\n");
        "##,
    ),
    (
        "tag-interfaces",
        r##"
        var a = document.getElementById("a");
        var img = document.getElementById("i");
        var form = document.getElementById("f");
        var input = form.querySelector("input");
        var checkbox = form.querySelectorAll("input")[1];
        var out = [];
        out.push("anchor href=" + a.href + " pathname=" +
          a.pathname + " text=" + a.textContent);
        a.href = "/y";
        out.push("anchorSet=" + a.getAttribute("href") +
          " href=" + a.href);
        out.push("img src=" + img.src + " alt=" + img.alt +
          " complete=" + typeof img.complete);
        out.push("input value=" + input.value + " type=" +
          input.type + " name=" + input.name +
          " form=" + (input.form === form));
        input.value = "changed";
        out.push("inputSet=" + input.value);
        out.push("checkbox checked=" + checkbox.checked +
          " type=" + checkbox.type);
        out.push("form action=" + form.action +
          " method=" + form.method + " length=" +
          form.length + " elements=" + form.elements.length);
        out.push("protoDesc=" +
          [["HTMLAnchorElement","href"],
           ["HTMLImageElement","src"],
           ["HTMLInputElement","value"],
           ["HTMLFormElement","action"],
           ["HTMLFormElement","elements"]].map(
            function (pair) {
              var d = Object.getOwnPropertyDescriptor(
                globalThis[pair[0]].prototype, pair[1]);
              return pair[0] + "." + pair[1] + ":" +
                (d && typeof d.get);
            }).join(","));
        return out.join("\n");
        "##,
    ),
    (
        "document-shape",
        r##"
        var out = [];
        out.push("title=" + document.title);
        document.title = "New Title";
        out.push("titleSet=" + document.title);
        out.push("readyState=" +
          (["loading","interactive","complete"].indexOf(
            document.readyState) >= 0) +
          " URL=" + (document.URL === location.href) +
          " compatMode=" + document.compatMode +
          " characterSet=" + document.characterSet);
        out.push("defaultView=" +
          (document.defaultView === window) +
          " documentElement=" +
          document.documentElement.tagName +
          " body=" + document.body.tagName +
          " head=" + document.head.tagName);
        var el = document.createElement("div");
        out.push("createElement io=" +
          (el instanceof HTMLDivElement) + "/" +
          (el instanceof HTMLElement) + " tag=" + el.tagName +
          " ownerDoc=" + (el.ownerDocument === document));
        out.push("protoDesc=" +
          ["title","body","documentElement","createElement",
           "getElementById","querySelectorAll"].map(
            function (n) {
              var d = Object.getOwnPropertyDescriptor(
                Document.prototype, n) ||
                Object.getOwnPropertyDescriptor(
                  HTMLDocument.prototype, n);
              return n + ":" + (d &&
                (d.get ? "function" : typeof d.value)) + "/" +
                (d && d.enumerable);
            }).join(","));
        out.push("nodeDesc=" +
          ["nodeType","nodeName","childNodes","parentNode",
           "appendChild"].map(function (n) {
            var d = Object.getOwnPropertyDescriptor(
              Node.prototype, n);
            return n + ":" + (d &&
              (d.get ? "function" : typeof d.value)) + "/" +
              (d && d.enumerable) + "/" +
              (d && d.configurable);
          }).join(","));
        out.push("elementDesc=" +
          ["tagName","id","classList","attributes",
           "children","querySelectorAll","getAttribute"].map(
            function (n) {
              var d = Object.getOwnPropertyDescriptor(
                Element.prototype, n);
              return n + ":" + (d &&
                (d.get ? "function" : typeof d.value)) + "/" +
                (d && d.enumerable);
            }).join(","));
        out.push("eventTargetDesc=" +
          ["addEventListener","removeEventListener",
           "dispatchEvent"].map(function (n) {
            var d = Object.getOwnPropertyDescriptor(
              EventTarget.prototype, n);
            return n + ":" + (d && typeof d.value) + "/" +
              (d && d.writable) + "/" + (d && d.enumerable) +
              "/" + (d && d.configurable);
          }).join(","));
        return out.join("\n");
        "##,
    ),
    (
        "xml-cross-check",
        r##"
        var doc = new DOMParser().parseFromString(
          "<root a='1'><item>one</item><item>two</item></root>",
          "text/xml");
        var root = doc.documentElement;
        return [
          "doc io=" + (doc instanceof XMLDocument) + "/" +
            (doc instanceof Document) + "/" +
            (doc instanceof HTMLDocument),
          "root io=" + (root instanceof Element) + "/" +
            (root instanceof HTMLElement),
          "childNodes io=" +
            (root.childNodes instanceof NodeList) +
            " len=" + root.childNodes.length,
          "qsa io=" +
            (root.querySelectorAll("item") instanceof
              NodeList) +
            " len=" + root.querySelectorAll("item").length,
          "children io=" +
            (root.children instanceof HTMLCollection) +
            " len=" + root.children.length,
          "attributes io=" +
            (root.attributes instanceof NamedNodeMap) +
            " len=" + root.attributes.length +
            " a=" + root.attributes.getNamedItem("a").value
        ].join("\n");
        "##,
    ),
];

const ASYNC: &[(&str, &str)] = &[
    (
        "dispatch-async-order",
        r##"
        var d = document.getElementById("d");
        d.addEventListener("async-test", function (e) {
          __T("listener", function () {
            return e.type + ":" + (e.target === d) + ":" +
              e.detail;
          });
        });
        setTimeout(function () {
          d.dispatchEvent(new CustomEvent("async-test",
            { detail: 5 }));
          __T("after", function () { return "done"; });
        }, 0);
        "##,
    ),
    (
        "custom-element-connected",
        r##"
        class S extends HTMLElement {
          connectedCallback() {
            __T("connected", () => this.tagName);
          }
        }
        customElements.define("x-domcore-async", S);
        var e = document.createElement("x-domcore-async");
        document.body.appendChild(e);
        __T("io", function () {
          return (e instanceof S) + "/" +
            (e instanceof HTMLElement);
        });
        "##,
    ),
];

#[test]
fn dom_core_sync_differential() {
    let (_guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, SYNC, false);
    assert!(
        mismatches.is_empty(),
        "{} sync mismatches:\n{}",
        mismatches.len(),
        mismatches
            .iter()
            .map(|(name, quick, tok)| {
                format!("--- {name}\nquick: {quick}\ntok:   {tok}")
            })
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn dom_core_async_differential() {
    let (_guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, ASYNC, true);
    assert!(
        mismatches.is_empty(),
        "{} async mismatches:\n{}",
        mismatches.len(),
        mismatches
            .iter()
            .map(|(name, quick, tok)| {
                format!("--- {name}\nquick: {quick}\ntok:   {tok}")
            })
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn dom_core_reset_restores_shape() {
    // The tok realm is reused across scripts with a reset
    // between them; the interface shape must be identical on
    // the second run (snapshot/reset path).
    let (_guard, mut realm) = realm();
    let script = SYNC[1].1;
    let first = diff_tok(&mut realm, script);
    let second = diff_tok(&mut realm, script);
    assert_eq!(first, second, "shape changed across reset");
    assert!(
        first.contains("window Window=true,EventTarget=true"),
        "unexpected shape: {first}"
    );
}



