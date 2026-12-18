//! SOAP family round 2 differential tests (Erin 2026-12-18:
//! whole REST family first, then SOAP). DOMParser /
//! XMLSerializer / XMLDocument + XML node surface /
//! namespaces / XPath basics / XHR responseXML. One shared
//! implementation (src/bindings/xml_family.js) runs verbatim
//! in both engines; these scripts pin identical observables
//! and the SOAP envelope build -> serialize -> parse ->
//! extract round-trip. See tok-js docs/WEB-API-TOP50.md R2.

use std::sync::Mutex;

use pluto_js::{EvalKind, JsEngine, JsValue, RealmConfig, TabJs, TokJsRealm};

static LOCK: Mutex<()> = Mutex::new(());

fn realm() -> (std::sync::MutexGuard<'static, ()>, TokJsRealm) {
    let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    (guard, TokJsRealm::new().expect("claim tok-js realm"))
}

const DIFF_DOC: &str = "<!doctype html><html><head><title>Test Page</title></head><body><p id=\"para\">hello</p><form id=\"f\"><input name=\"a\" value=\"1\"></form></body></html>";
const DIFF_ORIGIN: &str = "https://example.com/";

fn diff_host() -> pluto_js::bindings::test_host::TestHost {
    pluto_js::bindings::test_host::TestHost::from_html(DIFF_DOC)
}

const SOAP_RESPONSE: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><soap:Envelope xmlns:soap=\"http://schemas.xmlsoap.org/soap/envelope/\"><soap:Body><m:GetPriceResponse xmlns:m=\"urn:example\"><m:Price currency=\"USD\">42.50</m:Price></m:GetPriceResponse></soap:Body></soap:Envelope>";

/// Deterministic fetch mock: SOAP/XML/HTML/plain routes for
/// XHR responseXML + fetch->DOMParser paths.
struct MockFetchBackend {
    origin: Option<pluto_ipc::Origin>,
}

impl MockFetchBackend {
    fn new() -> Self {
        Self {
            origin: Some(pluto_ipc::Origin::from_url(DIFF_ORIGIN)),
        }
    }
}

impl pluto_js::bindings::fetch::FetchBackend for MockFetchBackend {
    fn document_origin(&self) -> Option<pluto_ipc::Origin> {
        self.origin.clone()
    }

    fn start_fetch(
        &self,
        request: pluto_js::bindings::fetch::FetchRequest,
        done: std::sync::mpsc::Sender<pluto_js::bindings::fetch::FetchCompletion>,
    ) {
        let id = request.id;
        let (tx, rx) = std::sync::mpsc::channel();
        self.start_stream_fetch(request, tx);
        let mut body = Vec::new();
        let mut status = 0;
        let mut error = None;
        for event in rx {
            match event {
                pluto_js::bindings::fetch::FetchStreamEvent::Headers { status: s, .. } => {
                    status = s
                }
                pluto_js::bindings::fetch::FetchStreamEvent::Chunk { bytes, .. } => {
                    body.extend_from_slice(&bytes)
                }
                pluto_js::bindings::fetch::FetchStreamEvent::Done { .. } => break,
                pluto_js::bindings::fetch::FetchStreamEvent::Error { error: e, .. } => {
                    error = Some(e);
                    break;
                }
            }
        }
        let result = match error {
            Some(e) => Err(e),
            None => Ok(pluto_js::bindings::fetch::FetchResponse {
                status,
                status_text: String::new(),
                headers: Vec::new(),
                body,
                response_type: pluto_js::bindings::fetch::ResponseType::Basic,
            }),
        };
        let _ = done.send(pluto_js::bindings::fetch::FetchCompletion { id, result });
    }

    fn start_stream_fetch(
        &self,
        request: pluto_js::bindings::fetch::FetchRequest,
        stream_tx: std::sync::mpsc::Sender<pluto_js::bindings::fetch::FetchStreamEvent>,
    ) {
        use pluto_js::bindings::fetch::{FetchStreamEvent, ResponseType};
        let id = request.id;
        let path = request
            .url
            .split("://")
            .nth(1)
            .map(|rest| match rest.find('/') {
                Some(at) => &rest[at..],
                None => "/",
            })
            .unwrap_or(&request.url)
            .to_string();
        let path = path.split(['?', '#']).next().unwrap_or("/").to_string();
        let (status, content_type, body): (u16, &str, String) = match path.as_str() {
            "/soap" => (200, "application/soap+xml; charset=utf-8", SOAP_RESPONSE.into()),
            "/soap-echo" => {
                let len = request.body.as_deref().map(|b| b.len()).unwrap_or(0);
                (
                    200,
                    "application/soap+xml",
                    format!(
                        "<soap:Envelope xmlns:soap=\"http://schemas.xmlsoap.org/soap/envelope/\"><soap:Body><Result>{len}</Result></soap:Body></soap:Envelope>"
                    ),
                )
            }
            "/xml" => (200, "text/xml", "<root a=\"1\"><item>one</item><item>two</item></root>".into()),
            "/xml-as-text" => (200, "text/plain", "<root><item>forced</item></root>".into()),
            "/badxml" => (200, "application/xml", "<root><item></root>".into()),
            "/html" => (
                200,
                "text/html",
                "<!doctype html><html><head><title>Hi</title></head><body><p id=\"x\">page</p></body></html>".into(),
            ),
            "/plain" => (200, "text/plain", "just text".into()),
            _ => (404, "text/plain", "nope".into()),
        };
        let send = |event: FetchStreamEvent| {
            let _ = stream_tx.send(event);
        };
        send(FetchStreamEvent::Headers {
            id,
            status,
            status_text: "OK".into(),
            headers: vec![("Content-Type".to_string(), content_type.to_string())],
            response_type: ResponseType::Basic,
        });
        send(FetchStreamEvent::Chunk {
            id,
            bytes: body.into_bytes(),
        });
        send(FetchStreamEvent::Done { id });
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
    tab.set_fetch_backend(std::sync::Arc::new(MockFetchBackend::new()));
    let value = tab
        .eval_value(&diff_wrap(script))
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    let console = tab.take_console_lines();
    format!("{value:?}|{console:?}")
}

fn diff_tok(realm: &mut TokJsRealm, script: &str) -> String {
    realm.set_dom_host(Box::new(diff_host()));
    realm.set_fetch_backend(std::sync::Arc::new(MockFetchBackend::new()));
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
    realm.clear_fetch_backend();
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
    tab.set_fetch_backend(std::sync::Arc::new(MockFetchBackend::new()));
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
    realm.set_fetch_backend(std::sync::Arc::new(MockFetchBackend::new()));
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
    realm.clear_fetch_backend();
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

const SOAP_SYNC: &[(&str, &str)] = &[
    (
        "ctor-shape",
        r##"
        var out = [];
        ["DOMParser","XMLSerializer","XMLDocument","HTMLDocument",
         "XPathEvaluator","XPathExpression","XPathResult",
         "CDATASection","ProcessingInstruction","Attr",
         "DocumentType","NamedNodeMap","DOMImplementation"]
        .forEach(function (n) {
          var C = globalThis[n];
          var d = Object.getOwnPropertyDescriptor(globalThis, n);
          out.push(n + "=" + typeof C + "/" + (C && C.name) + "/" +
            (C && C.length) + "/tag=" +
            (C && C.prototype && C.prototype[Symbol.toStringTag]) +
            "/ctor=" + (C && C.prototype &&
              C.prototype.constructor === C) +
            "/g=" + (d && [d.writable, d.enumerable,
              d.configurable].join("")));
        });
        out.push("parse-len=" +
          DOMParser.prototype.parseFromString.length);
        out.push("ser-len=" +
          XMLSerializer.prototype.serializeToString.length);
        out.push("chain=" +
          (Object.getPrototypeOf(XMLDocument.prototype) ===
            Document.prototype) + "/" +
          (Object.getPrototypeOf(DOMParser.prototype) ===
            Object.prototype) + "/" +
          (Object.getPrototypeOf(XPathResult.prototype) ===
            Object.prototype));
        out.push("own=" + Object.keys(new DOMParser()).length +
          "/" + Object.keys(new XMLSerializer()).length);
        return out.join(",");
        "##,
    ),
    (
        "illegal-and-brand-and-subclass",
        r##"
        var out = [];
        function T(label, fn) { try { out.push(label + ":" + fn()); }
          catch (e) { out.push(label + ":throw:" + e.name); } }
        ["DOMParser","XMLSerializer","XPathEvaluator"].forEach(
          function (n) {
            T(n + "()", function () {
              return typeof globalThis[n]();
            });
            T("new " + n, function () {
              return Object.prototype.toString.call(
                new globalThis[n]());
            });
          });
        ["XMLDocument","HTMLDocument","XPathExpression",
         "XPathResult","CDATASection","ProcessingInstruction",
         "Attr","DocumentType","NamedNodeMap"].forEach(
          function (n) {
            T("new " + n, function () {
              return typeof new globalThis[n]();
            });
          });
        T("brand-parse", function () {
          return DOMParser.prototype.parseFromString
            .call({}, "<a/>", "text/xml").documentElement.localName;
        });
        T("brand-ser", function () {
          return XMLSerializer.prototype.serializeToString
            .call({}, document.documentElement);
        });
        T("brand-result", function () {
          return Object.getOwnPropertyDescriptor(
            XPathResult.prototype, "resultType").get.call({});
        });
        class MyParser extends DOMParser {}
        class MySer extends XMLSerializer {}
        var mp = new MyParser(), ms = new MySer();
        out.push("subclass=" + (mp instanceof DOMParser) + "/" +
          (mp instanceof MyParser) + "/" +
          mp.parseFromString("<a/>", "text/xml")
            .documentElement.localName + "/" +
          (ms instanceof XMLSerializer) + "/" +
          ms.serializeToString(
            mp.parseFromString("<a>x</a>", "text/xml")
              .documentElement));
        return out.join(",");
        "##,
    ),
    (
        "parse-types",
        r##"
        var out = [];
        var p = new DOMParser();
        function show(label, doc) {
          var root = doc.documentElement;
          out.push(label + "=" + doc.contentType + "/" +
            (root && root.nodeName) + "/" +
            (root && root.namespaceURI) + "/" +
            (doc instanceof Document) + "/" +
            (doc instanceof XMLDocument) + "/" +
            Object.prototype.toString.call(doc) + "/" +
            doc.nodeType + "/" + doc.nodeName);
        }
        show("xml", p.parseFromString("<r/>", "text/xml"));
        show("appxml", p.parseFromString("<r/>", "application/xml"));
        show("xhtml", p.parseFromString(
          "<html xmlns='http://www.w3.org/1999/xhtml'><head>" +
          "<title>T</title></head><body><p>hi</p></body></html>",
          "application/xhtml+xml"));
        show("svg", p.parseFromString(
          "<svg xmlns='http://www.w3.org/2000/svg'><rect/></svg>",
          "image/svg+xml"));
        show("html", p.parseFromString(
          "<title>Hi</title><p>page</p>", "text/html"));
        var xhtml = p.parseFromString(
          "<html xmlns='http://www.w3.org/1999/xhtml'><head>" +
          "<title>T</title></head><body><p>hi</p></body></html>",
          "application/xhtml+xml");
        out.push("xhtml-parts=" + xhtml.title + "/" +
          xhtml.head.localName + "/" + xhtml.body.localName +
          "/" + xhtml.body.textContent);
        function T(label, fn) { try { out.push(label + ":" + fn()); }
          catch (e) { out.push(label + ":throw:" + e.name); } }
        T("bad-type", function () {
          return p.parseFromString("<r/>", "text/plain");
        });
        T("no-type", function () {
          return p.parseFromString("<r/>");
        });
        T("no-args", function () { return p.parseFromString(); });
        T("case-type", function () {
          return p.parseFromString("<r/>", "TEXT/XML")
            .documentElement.localName;
        });
        return out.join(",");
        "##,
    ),
    (
        "soap-roundtrip",
        r##"
        var SOAP = "http://schemas.xmlsoap.org/soap/envelope/";
        var doc = document.implementation.createDocument(
          SOAP, "soap:Envelope", null);
        var env = doc.documentElement;
        var header = doc.createElementNS(SOAP, "soap:Header");
        var auth = doc.createElementNS("urn:auth", "a:Token");
        auth.textContent = "s3cret & <token>";
        header.appendChild(auth);
        env.appendChild(header);
        var body = doc.createElementNS(SOAP, "soap:Body");
        env.appendChild(body);
        var call = doc.createElementNS("urn:example", "m:GetPrice");
        call.setAttributeNS("urn:example", "m:currency", "USD");
        var item = doc.createElementNS("urn:example", "m:Item");
        item.textContent = "Widget";
        call.appendChild(item);
        body.appendChild(call);
        var xml = new XMLSerializer().serializeToString(doc);
        var parsed = new DOMParser().parseFromString(xml, "text/xml");
        var out = [xml];
        out.push("root=" + parsed.documentElement.localName + "/" +
          parsed.documentElement.prefix + "/" +
          parsed.documentElement.namespaceURI);
        out.push("item=" + parsed
          .getElementsByTagNameNS("urn:example", "Item")[0]
          .textContent);
        out.push("currency=" + parsed
          .getElementsByTagNameNS("urn:example", "GetPrice")[0]
          .getAttributeNS("urn:example", "currency"));
        out.push("token=" + parsed
          .getElementsByTagNameNS("urn:auth", "Token")[0]
          .textContent);
        var resolver = function (prefix) {
          return { soap: SOAP, m: "urn:example",
                   a: "urn:auth" }[prefix] || null;
        };
        out.push("xpath-item=" + parsed.evaluate(
          "//m:Item/text()", parsed, resolver,
          XPathResult.STRING_TYPE, null).stringValue);
        out.push("xpath-token=" + parsed.evaluate(
          "/soap:Envelope/soap:Header/a:Token", parsed, resolver,
          XPathResult.FIRST_ORDERED_NODE_TYPE, null)
          .singleNodeValue.textContent);
        out.push("reserialize=" +
          (new XMLSerializer().serializeToString(parsed) === xml));
        return out.join("|");
        "##,
    ),
    (
        "soap-host-build",
        r##"
        var SOAP = "http://schemas.xmlsoap.org/soap/envelope/";
        var env = document.createElementNS(SOAP, "soap:Envelope");
        var body = document.createElementNS(SOAP, "soap:Body");
        var call = document.createElementNS("urn:example", "m:Ping");
        call.setAttributeNS("urn:example", "m:id", "7");
        call.textContent = "hello";
        body.appendChild(call);
        env.appendChild(body);
        var out = [];
        out.push("names=" + env.tagName + "/" + env.localName +
          "/" + env.prefix + "/" + env.namespaceURI + "/" +
          (env instanceof Element) + "/" + (env instanceof Node));
        out.push("attr=" + call.getAttributeNS("urn:example", "id") +
          "/" + call.hasAttributeNS("urn:example", "id") + "/" +
          call.getAttribute("m:id"));
        var found = env.getElementsByTagNameNS("urn:example", "Ping");
        out.push("found=" + found.length + "/" +
          found.item(0).textContent + "/" +
          (found[0] === call) + "/" +
          Object.prototype.toString.call(found));
        out.push("xml=" + new XMLSerializer().serializeToString(env));
        call.removeAttributeNS("urn:example", "id");
        out.push("attr-after=" +
          call.getAttributeNS("urn:example", "id") + "/" +
          call.hasAttribute("m:id"));
        var div = document.createElement("div");
        out.push("html-el=" + div.tagName + "/" + div.localName +
          "/" + div.prefix + "/" + div.namespaceURI);
        out.push("host-ser=" + new XMLSerializer()
          .serializeToString(document.getElementById("para")));
        return out.join("|");
        "##,
    ),
    (
        "namespaces",
        r##"
        var out = [];
        var p = new DOMParser();
        var doc = p.parseFromString(
          "<r xmlns='urn:default' xmlns:p='urn:p' a='plain' " +
          "p:a='prefixed'><c/><p:c/><d xmlns=''><e/></d>" +
          "<f xmlns:p='urn:p2'><p:g/></f></r>", "text/xml");
        var root = doc.documentElement;
        out.push("root=" + root.namespaceURI + "/" + root.prefix +
          "/" + root.localName);
        out.push("attrs=" + root.getAttributeNS(null, "a") + "/" +
          root.getAttributeNS("urn:default", "a") + "/" +
          root.getAttributeNS("urn:p", "a") + "/" +
          root.getAttributeNames().join("+"));
        out.push("kids=" + Array.from(root.childNodes).map(
          function (n) {
            return n.localName + "@" + n.namespaceURI;
          }).join(","));
        out.push("nested=" + doc
          .getElementsByTagNameNS("urn:p2", "g").length + "/" +
          doc.getElementsByTagNameNS(null, "e").length + "/" +
          doc.getElementsByTagNameNS("*", "c").length + "/" +
          doc.getElementsByTagNameNS("urn:p", "*").length);
        var el = doc.createElementNS("urn:x", "x:thing");
        el.setAttributeNS("urn:x", "x:id", "1");
        el.setAttribute("plain", "2");
        out.push("setget=" + el.getAttributeNS("urn:x", "id") +
          "/" + el.hasAttributeNS("urn:x", "id") + "/" +
          el.attributes.length + "/" +
          el.attributes.getNamedItemNS("urn:x", "id").value +
          "/" + el.attributes.item(1).name + "/" +
          Object.prototype.toString.call(el.attributes));
        el.removeAttributeNS("urn:x", "id");
        out.push("removed=" + el.getAttributeNS("urn:x", "id") +
          "/" + el.attributes.length);
        function T(label, fn) { try { out.push(label + ":" + fn()); }
          catch (e) { out.push(label + ":throw:" + e.name); } }
        T("prefix-no-ns", function () {
          return doc.createElementNS(null, "p:thing").localName;
        });
        T("bad-qname", function () {
          return doc.createElementNS("urn:x", "a:b:c").localName;
        });
        T("xmlns-wrong", function () {
          return doc.createElementNS("urn:x", "xmlns:thing")
            .localName;
        });
        T("xml-prefix", function () {
          var e = doc.createElementNS(
            "http://www.w3.org/XML/1998/namespace", "xml:thing");
          return e.prefix + "/" + e.namespaceURI;
        });
        return out.join("|");
        "##,
    ),
    (
        "malformed-parsererror",
        r##"
        var out = [];
        var p = new DOMParser();
        var cases = [
          ["mismatch", "<a><b></a>"],
          ["unclosed", "<a><b>"],
          ["bad-charref", "<a>&#0;</a>"],
          ["undef-entity", "<a>&nope;</a>"],
          ["text-outside", "hello<a/>"],
          ["two-roots", "<a/><b/>"],
          ["comment-dashdash", "<a><!-- x -- y --></a>"],
          ["cdata-close-text", "<a>]]></a>"],
          ["unquoted-attr", "<a b=c/>"],
          ["lt-attr", "<a b='<c>'/>"],
          ["undeclared-prefix", "<p:a/>"],
          ["dup-attr", "<a b='1' b='2'/>"],
          ["dup-expanded",
            "<a xmlns:p='urn:x' xmlns:q='urn:x' p:b='1' q:b='2'/>"],
          ["empty", ""],
          ["just-text", "hello"]
        ];
        cases.forEach(function (pair) {
          var doc = p.parseFromString(pair[1], "application/xml");
          var root = doc.documentElement;
          out.push(pair[0] + "=" + root.localName + "/" +
            root.namespaceURI + "/" + doc.contentType + "/" +
            root.textContent.indexOf("XML Parsing Error:") +
            "/" + (doc instanceof XMLDocument));
        });
        return out.join("|");
        "##,
    ),
    (
        "entities-xxe",
        r##"
        var out = [];
        var p = new DOMParser();
        var doc = p.parseFromString(
          "<r a='&lt;&amp;&quot;'>&lt;tag&gt; &amp; &#65; " +
          "&#x42; &#128512;</r>", "text/xml");
        out.push("predefined=" + doc.documentElement.textContent +
          "/" + doc.documentElement.getAttribute("a"));
        var internal = p.parseFromString(
          "<!DOCTYPE r [<!ENTITY greeting 'Hello &amp; welcome'>" +
          "<!ENTITY markup '<b>bold</b> text'>]>" +
          "<r a='&greeting;'>&greeting; &markup;</r>", "text/xml");
        out.push("internal=" + internal.documentElement
          .getAttribute("a") + "/" +
          new XMLSerializer().serializeToString(internal));
        var xxe = p.parseFromString(
          "<?xml version='1.0'?><!DOCTYPE r [" +
          "<!ENTITY xxe SYSTEM 'file:///etc/passwd'>]>" +
          "<r>&xxe;</r>", "text/xml");
        out.push("xxe=" + xxe.documentElement.localName + "/" +
          xxe.documentElement.textContent
            .indexOf("external entity") + "/" +
          xxe.documentElement.textContent.indexOf("root:"));
        var extDtd = p.parseFromString(
          "<!DOCTYPE r SYSTEM 'http://evil.example/x.dtd'>" +
          "<r>safe</r>", "text/xml");
        out.push("ext-dtd=" + extDtd.documentElement.localName +
          "/" + extDtd.documentElement.textContent + "/" +
          extDtd.doctype.systemId);
        var laughs = "<!DOCTYPE l [<!ENTITY a 'xxxxxxxxxx'>";
        for (var i = 1; i < 9; i++) {
          var prev = i === 1 ? "a" : "a" + (i - 1);
          laughs += "<!ENTITY a" + i + " '" +
            ("&" + prev + ";").repeat(10) + "'>";
        }
        laughs += "]><l>&a8;</l>";
        var laughed = p.parseFromString(laughs, "text/xml");
        out.push("laughs=" + laughed.documentElement.localName);
        var param = p.parseFromString(
          "<!DOCTYPE r [<!ENTITY % pe SYSTEM " +
          "'http://evil.example/pe'> %pe;]><r>ok</r>", "text/xml");
        out.push("param=" + param.documentElement.localName +
          "/" + param.documentElement.textContent);
        return out.join("|");
        "##,
    ),
    (
        "node-surface",
        r##"
        var out = [];
        var doc = new DOMParser().parseFromString(
          "<?xml version='1.0'?><?pi-target some data?>" +
          "<!DOCTYPE root [<!ENTITY e 'v'>]>" +
          "<root a='1'>text<!--note--><![CDATA[raw <x>]]>" +
          "<child>kid</child>tail</root><!--after-->",
          "text/xml");
        out.push("kids=" + Array.from(doc.childNodes).map(
          function (n) { return n.nodeType + ":" + n.nodeName; })
          .join(","));
        var root = doc.documentElement;
        out.push("rootkids=" + Array.from(root.childNodes).map(
          function (n) {
            return n.nodeType + ":" + n.nodeName + "=" +
              JSON.stringify(n.data !== undefined ? n.data
                : n.textContent);
          }).join(","));
        out.push("doctype=" + doc.doctype.name + "/" +
          doc.doctype.publicId + "/" + doc.doctype.systemId +
          "/" + (doc.doctype instanceof DocumentType) + "/" +
          Object.prototype.toString.call(doc.doctype));
        var pi = doc.childNodes[0];
        out.push("pi=" + pi.target + "/" + pi.data + "/" +
          (pi instanceof ProcessingInstruction) + "/" +
          Object.prototype.toString.call(pi));
        var cdata = root.childNodes[2];
        out.push("cdata=" + (cdata instanceof CDATASection) + "/" +
          (cdata instanceof Text) + "/" + cdata.data + "/" +
          Object.prototype.toString.call(cdata));
        var comment = root.childNodes[1];
        out.push("comment=" + (comment instanceof Comment) + "/" +
          comment.data);
        out.push("text=" + root.textContent + "/" +
          root.firstChild.nextSibling.nodeName + "/" +
          root.lastChild.previousSibling.localName + "/" +
          root.firstElementChild.localName + "/" +
          root.childElementCount + "/" +
          root.children.length + "/" +
          root.children.item(0).localName);
        out.push("owner=" + (root.ownerDocument === doc) + "/" +
          doc.ownerDocument + "/" + root.parentNode.nodeName +
          "/" + root.parentElement + "/" + root.isConnected +
          "/" + (root.getRootNode() === doc));
        var created = doc.createCDATASection("x]]>y".slice(0, 1));
        var createdPi = doc.createProcessingInstruction("t", "d");
        var createdComment = doc.createComment("c");
        var createdText = doc.createTextNode("t");
        out.push("created=" + created.nodeType + "/" +
          createdPi.nodeType + "/" + createdComment.nodeType +
          "/" + createdText.nodeType);
        function T(label, fn) { try { out.push(label + ":" + fn()); }
          catch (e) { out.push(label + ":throw:" + e.name); } }
        T("cdata-bad", function () {
          return doc.createCDATASection("a]]>b").data;
        });
        T("pi-xml", function () {
          return doc.createProcessingInstruction("xml", "d").target;
        });
        T("second-root", function () {
          doc.appendChild(doc.createElement("other"));
          return "appended";
        });
        T("cycle", function () {
          root.firstElementChild.appendChild(root);
          return "appended";
        });
        return out.join("|");
        "##,
    ),
    (
        "tree-ops",
        r##"
        var out = [];
        var doc = document.implementation.createDocument(
          null, "root", null);
        var root = doc.documentElement;
        var a = doc.createElement("a"); a.textContent = "A";
        var b = doc.createElement("b"); b.textContent = "B";
        var c = doc.createElement("c"); c.textContent = "C";
        root.appendChild(a);
        root.appendChild(c);
        root.insertBefore(b, c);
        out.push("order=" + Array.from(root.childNodes).map(
          function (n) { return n.localName; }).join(""));
        var clone = root.cloneNode(true);
        clone.firstChild.textContent = "changed";
        out.push("clone=" + clone.textContent + "/" +
          root.textContent + "/" +
          (clone.ownerDocument === doc) + "/" +
          clone.parentNode);
        root.replaceChild(doc.createElement("z"), b);
        out.push("replaced=" + Array.from(root.childNodes).map(
          function (n) { return n.localName; }).join(""));
        root.removeChild(a);
        out.push("removed=" + root.textContent + "/" + a.parentNode);
        root.append("text", doc.createElement("d"));
        root.prepend(doc.createElement("first"));
        out.push("append-prepend=" + Array.from(root.childNodes)
          .map(function (n) {
            return n.nodeType === 3 ? "#text" : n.localName;
          }).join(","));
        var frag = doc.createDocumentFragment();
        var x = doc.createElement("x"), y = doc.createElement("y");
        frag.appendChild(x); frag.appendChild(y);
        root.appendChild(frag);
        out.push("frag=" + frag.childNodes.length + "/" +
          root.lastChild.localName + "/" +
          (frag instanceof DocumentFragment));
        out.push("contains=" + root.contains(x) + "/" +
          x.contains(root) + "/" + root.contains(null));
        out.push("position=" +
          root.compareDocumentPosition(x) + "/" +
          x.compareDocumentPosition(root) + "/" +
          x.compareDocumentPosition(y) + "/" +
          y.compareDocumentPosition(x) + "/" +
          x.compareDocumentPosition(x));
        var messy = doc.createElement("messy");
        messy.appendChild(doc.createTextNode("one"));
        messy.appendChild(doc.createTextNode(""));
        messy.appendChild(doc.createTextNode("two"));
        messy.normalize();
        out.push("normalize=" + messy.childNodes.length + "/" +
          messy.textContent);
        messy.textContent = null;
        out.push("clear=" + messy.childNodes.length + "/" +
          JSON.stringify(messy.textContent));
        return out.join("|");
        "##,
    ),
    (
        "serializer",
        r##"
        var out = [];
        var ser = new XMLSerializer();
        var doc = new DOMParser().parseFromString(
          "<r a='&quot;&lt;&amp;&#9;&#10;' empty=''>" +
          "text &lt;&amp;&gt;<empty/><![CDATA[a]]]]><![CDATA[>b]]>" +
          "<!--c--><?pi d?></r>", "text/xml");
        out.push("round=" + ser.serializeToString(doc));
        out.push("element=" +
          ser.serializeToString(doc.documentElement));
        out.push("text=" +
          ser.serializeToString(doc.documentElement.firstChild));
        out.push("attr=" + ser.serializeToString(
          doc.documentElement.attributes.getNamedItem("a")));
        var built = document.implementation.createDocument(
          "urn:default", "root", null);
        var child = built.createElementNS("urn:other", "o:child");
        child.setAttributeNS("urn:other", "o:id", "1");
        built.documentElement.appendChild(child);
        var plain = built.createElement("plain");
        built.documentElement.appendChild(plain);
        out.push("ns-synth=" + ser.serializeToString(built));
        function T(label, fn) { try { out.push(label + ":" + fn()); }
          catch (e) { out.push(label + ":throw:" + e.name); } }
        T("null", function () { return ser.serializeToString(null); });
        T("no-arg", function () { return ser.serializeToString(); });
        T("plain-obj", function () {
          return ser.serializeToString({});
        });
        return out.join("|");
        "##,
    ),
    (
        "xpath-basics",
        r##"
        var out = [];
        var doc = new DOMParser().parseFromString(
          "<catalog><book id='b1' lang='en'><title>Alpha</title>" +
          "<price>10</price></book><book id='b2' lang='fr'>" +
          "<title>Beta</title><price>20</price></book>" +
          "<mag id='m1'><title>Gamma</title></mag></catalog>",
          "text/xml");
        function nodes(expr, context) {
          var result = doc.evaluate(expr, context || doc, null,
            XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null);
          var names = [];
          for (var i = 0; i < result.snapshotLength; i++) {
            var n = result.snapshotItem(i);
            names.push(n.nodeType === 2 ? "@" + n.name + "=" + n.value
              : n.localName + ":" + n.textContent);
          }
          return names.join(",");
        }
        out.push("abs=" + nodes("/catalog/book/title"));
        out.push("desc=" + nodes("//title"));
        out.push("pred-num=" + nodes("//book[1]/title"));
        out.push("pred-last=" + nodes("//book[last()]/title"));
        out.push("pred-attr=" + nodes("//book[@lang='fr']/title"));
        out.push("pred-child=" +
          nodes("//book[price>15]/title"));
        out.push("pred-contains=" +
          nodes("//title[contains(.,'ph')]"));
        out.push("pred-and=" +
          nodes("//book[@id='b1' and @lang='en']/title"));
        out.push("attr=" + nodes("//book/@id"));
        out.push("union=" + nodes("//mag/title | //book[1]/title"));
        out.push("parent=" + nodes("//title[.='Beta']/../@id"));
        out.push("ancestor=" +
          nodes("//title[.='Alpha']/ancestor::catalog"));
        out.push("sibling=" +
          nodes("//book[1]/following-sibling::book/title"));
        out.push("relative=" + nodes("book/title",
          doc.documentElement));
        out.push("count=" + doc.evaluate("count(//book)", doc,
          null, XPathResult.NUMBER_TYPE, null).numberValue);
        out.push("sum=" + doc.evaluate("sum(//price)", doc, null,
          XPathResult.NUMBER_TYPE, null).numberValue);
        out.push("string=" + doc.evaluate("string(//book[2]/title)",
          doc, null, XPathResult.STRING_TYPE, null).stringValue);
        out.push("boolean=" + doc.evaluate("boolean(//mag)", doc,
          null, XPathResult.BOOLEAN_TYPE, null).booleanValue);
        out.push("any=" + doc.evaluate("//book", doc, null,
          XPathResult.ANY_TYPE, null).resultType + "/" +
          doc.evaluate("1+2*3", doc, null, XPathResult.ANY_TYPE,
            null).numberValue);
        var iter = doc.evaluate("//title", doc, null,
          XPathResult.ORDERED_NODE_ITERATOR_TYPE, null);
        var seen = [];
        var node;
        while ((node = iter.iterateNext()) !== null) {
          seen.push(node.textContent);
        }
        out.push("iter=" + seen.join(",") + "/" +
          iter.invalidIteratorState);
        var expr = doc.createExpression("//book", null);
        out.push("expr-type=" + (expr instanceof XPathExpression) +
          "/" + Object.prototype.toString.call(expr));
        var good = doc.createExpression("//title", null);
        out.push("expr-eval=" + good.evaluate(doc,
          XPathResult.FIRST_ORDERED_NODE_TYPE, null)
          .singleNodeValue.textContent);
        var evaluator = new XPathEvaluator();
        out.push("evaluator=" + evaluator.evaluate(
          "count(//title)", doc, null, XPathResult.NUMBER_TYPE,
          null).numberValue);
        out.push("constants=" + XPathResult.ANY_TYPE + "/" +
          XPathResult.FIRST_ORDERED_NODE_TYPE + "/" +
          doc.evaluate("//title", doc, null, 9, null)
            .FIRST_ORDERED_NODE_TYPE);
        function T(label, fn) { try { out.push(label + ":" + fn()); }
          catch (e) { out.push(label + ":throw:" + e.name); } }
        T("bad-expr", function () {
          return doc.evaluate("//book[", doc, null, 0, null)
            .resultType;
        });
        T("bad-prefix", function () {
          return doc.evaluate("//x:book", doc, null, 0, null)
            .resultType;
        });
        T("type-mismatch", function () {
          return doc.evaluate("count(//book)", doc, null,
            XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null)
            .snapshotLength;
        });
        T("wrong-getter", function () {
          return doc.evaluate("//book", doc, null,
            XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null)
            .numberValue;
        });
        return out.join("|");
        "##,
    ),
    (
        "html-and-implementation",
        r##"
        var out = [];
        var doc = new DOMParser().parseFromString(
          "<!doctype html><html><head><title>Page Title</title>" +
          "</head><body><p id='x'>hello</p><p>world</p></body>" +
          "</html>", "text/html");
        out.push("html=" + doc.title + "/" + doc.body.textContent +
          "/" + doc.querySelector("#x").textContent + "/" +
          doc.getElementById("x").textContent + "/" +
          doc.documentElement.tagName + "/" + doc.head.tagName +
          "/" + doc.contentType + "/" + (doc instanceof Document) +
          "/" + (doc instanceof XMLDocument) + "/" +
          Object.prototype.toString.call(doc));
        out.push("html-tags=" + doc.getElementsByTagName("p").length +
          "/" + doc.querySelectorAll("p").length);
        var impl = document.implementation;
        out.push("impl=" + Object.prototype.toString.call(impl) +
          "/" + impl.hasFeature("XML", "1.0") + "/" +
          (document.implementation === impl));
        var created = impl.createHTMLDocument("Made");
        out.push("created-html=" + created.title + "/" +
          created.body.textContent + "/" +
          Object.prototype.toString.call(created));
        var xmlDoc = impl.createDocument(null, null, null);
        out.push("empty-xml=" + xmlDoc.documentElement + "/" +
          (xmlDoc instanceof XMLDocument) + "/" +
          xmlDoc.contentType);
        var dt = impl.createDocumentType("root", "-//X//DTD//EN",
          "root.dtd");
        var withDt = impl.createDocument("urn:x", "x:root", dt);
        out.push("with-dt=" + withDt.doctype.name + "/" +
          withDt.doctype.publicId + "/" +
          new XMLSerializer().serializeToString(withDt));
        out.push("xml-impl-identity=" +
          (withDt.implementation === withDt.implementation) + "/" +
          Object.prototype.toString.call(withDt.implementation));
        return out.join("|");
        "##,
    ),
    (
        "query-and-innerhtml",
        r##"
        var out = [];
        var doc = new DOMParser().parseFromString(
          "<root><item id='a' class='hot big'>one</item>" +
          "<item id='b' class='cold'>two</item>" +
          "<wrap><item id='c' class='hot'>three</item></wrap>" +
          "</root>", "text/xml");
        function ids(list) {
          return Array.from(list).map(function (n) {
            return n.getAttribute("id");
          }).join(",");
        }
        out.push("tag=" + ids(doc.querySelectorAll("item")));
        out.push("id=" + doc.querySelector("#b").textContent);
        out.push("class=" + ids(doc.querySelectorAll(".hot")));
        out.push("attr=" + ids(doc.querySelectorAll("[class='cold']")));
        out.push("desc=" + ids(doc.querySelectorAll("wrap item")));
        out.push("child=" + ids(doc.querySelectorAll("root > item")));
        out.push("comma=" + ids(doc.querySelectorAll("#a, #c")));
        out.push("byid=" + doc.getElementById("c").textContent +
          "/" + doc.getElementById("nope"));
        out.push("byclass=" +
          doc.getElementsByClassName("hot").length + "/" +
          doc.getElementsByClassName("hot big").length);
        var a = doc.getElementById("a");
        out.push("matches=" + a.matches("item.hot") + "/" +
          a.matches("item.cold") + "/" +
          a.closest("root").localName + "/" + a.closest("nope"));
        out.push("inner=" + doc.documentElement.innerHTML);
        var wrap = doc.querySelector("wrap");
        wrap.innerHTML = "<item id='d'>four</item>text";
        out.push("inner-set=" + wrap.innerHTML + "/" +
          wrap.textContent);
        out.push("outer=" + wrap.outerHTML);
        function T(label, fn) { try { out.push(label + ":" + fn()); }
          catch (e) { out.push(label + ":throw:" + e.name); } }
        T("inner-bad", function () {
          wrap.innerHTML = "<item>";
          return wrap.innerHTML;
        });
        T("bad-selector", function () {
          return doc.querySelectorAll(">>>").length;
        });
        return out.join("|");
        "##,
    ),
    (
        "attr-and-import",
        r##"
        var out = [];
        var doc = document.implementation.createDocument(
          null, "root", null);
        var root = doc.documentElement;
        var attr = doc.createAttributeNS("urn:x", "x:id");
        attr.value = "42";
        out.push("attr=" + attr.name + "/" + attr.localName + "/" +
          attr.prefix + "/" + attr.namespaceURI + "/" +
          attr.ownerElement + "/" + (attr instanceof Attr) + "/" +
          Object.prototype.toString.call(attr));
        var replaced = root.setAttributeNodeNS(attr);
        out.push("set-node=" + replaced + "/" +
          root.getAttributeNS("urn:x", "id") + "/" +
          (attr.ownerElement === root));
        var attr2 = doc.createAttributeNS("urn:x", "x:id");
        attr2.value = "43";
        var old = root.setAttributeNodeNS(attr2);
        out.push("replace-node=" + old.value + "/" +
          root.getAttributeNS("urn:x", "id") + "/" +
          old.ownerElement);
        var removed = root.attributes.removeNamedItemNS("urn:x", "id");
        out.push("map-remove=" + removed.value + "/" +
          root.attributes.length);
        var other = new DOMParser().parseFromString(
          "<other><kid/></other>", "text/xml");
        var imported = doc.importNode(other.documentElement, true);
        out.push("import=" + imported.localName + "/" +
          imported.firstChild.localName + "/" +
          (imported.ownerDocument === doc) + "/" +
          (other.documentElement.ownerDocument === other));
        var adopted = doc.adoptNode(other.documentElement);
        out.push("adopt=" + (adopted.ownerDocument === doc) + "/" +
          other.documentElement + "/" +
          (adopted === other.documentElement));
        return out.join("|");
        "##,
    ),
];

const SOAP_ASYNC: &[(&str, &str)] = &[
    (
        "xhr-soap-document",
        r##"
        var x = new XMLHttpRequest();
        x.open("GET", "/soap");
        x.responseType = "document";
        x.onload = function () {
          var doc = x.responseXML;
          out.push("doc=" + (doc instanceof XMLDocument) + "/" +
            doc.contentType + "/" +
            doc.documentElement.localName + "/" +
            doc.getElementsByTagNameNS("urn:example", "Price")[0]
              .textContent + "/" +
            doc.getElementsByTagNameNS("urn:example", "Price")[0]
              .getAttribute("currency"));
          out.push("identity=" + (x.response === doc) + "/" +
            (x.responseXML === doc));
          out.push("xpath=" + doc.evaluate("//*[local-name()='Price']",
            doc, null, XPathResult.STRING_TYPE, null).stringValue);
        };
        x.send();
        "##,
    ),
    (
        "xhr-xml-default-type",
        r##"
        var x = new XMLHttpRequest();
        x.open("GET", "/xml");
        x.onload = function () {
          out.push("xml=" + x.responseXML.documentElement
            .localName + "/" +
            x.responseXML.getElementsByTagName("item").length +
            "/" + x.responseXML.getElementsByTagName("item")[1]
              .textContent);
          out.push("response-is-text=" +
            (typeof x.response) + "/" +
            x.response.indexOf("<root"));
        };
        x.send();
        "##,
    ),
    (
        "xhr-plain-and-html-rules",
        r##"
        var plain = new XMLHttpRequest();
        plain.open("GET", "/plain");
        plain.responseType = "document";
        plain.onload = function () {
          out.push("plain=" + plain.responseXML + "/" +
            plain.response);
        };
        plain.send();
        var htmlDefault = new XMLHttpRequest();
        htmlDefault.open("GET", "/html");
        htmlDefault.onload = function () {
          out.push("html-default=" + htmlDefault.responseXML);
        };
        htmlDefault.send();
        var htmlDoc = new XMLHttpRequest();
        htmlDoc.open("GET", "/html");
        htmlDoc.responseType = "document";
        htmlDoc.onload = function () {
          out.push("html-doc=" + htmlDoc.responseXML.title + "/" +
            htmlDoc.responseXML.contentType + "/" +
            htmlDoc.responseXML.getElementById("x").textContent +
            "/" + (htmlDoc.responseXML instanceof XMLDocument));
        };
        htmlDoc.send();
        "##,
    ),
    (
        "xhr-badxml-and-override",
        r##"
        var bad = new XMLHttpRequest();
        bad.open("GET", "/badxml");
        bad.onload = function () {
          out.push("bad=" + bad.responseXML.documentElement
            .localName + "/" + bad.responseXML.contentType);
        };
        bad.send();
        var forced = new XMLHttpRequest();
        forced.open("GET", "/xml-as-text");
        forced.overrideMimeType("application/xml");
        forced.onload = function () {
          out.push("forced=" + forced.responseXML
            .getElementsByTagName("item")[0].textContent);
        };
        forced.send();
        var unforced = new XMLHttpRequest();
        unforced.open("GET", "/xml-as-text");
        unforced.onload = function () {
          out.push("unforced=" + unforced.responseXML);
        };
        unforced.send();
        "##,
    ),
    (
        "xhr-soap-post",
        r##"
        var SOAP = "http://schemas.xmlsoap.org/soap/envelope/";
        var doc = document.implementation.createDocument(
          SOAP, "soap:Envelope", null);
        var body = doc.createElementNS(SOAP, "soap:Body");
        doc.documentElement.appendChild(body);
        var call = doc.createElementNS("urn:example", "m:Ping");
        call.textContent = "hello";
        body.appendChild(call);
        var payload = new XMLSerializer().serializeToString(doc);
        var x = new XMLHttpRequest();
        x.open("POST", "/soap-echo");
        x.setRequestHeader("Content-Type",
          "application/soap+xml; charset=utf-8");
        x.responseType = "document";
        x.onload = function () {
          out.push("echo=" + x.responseXML
            .getElementsByTagName("Result")[0].textContent +
            "/" + payload.length);
        };
        x.send(payload);
        "##,
    ),
    (
        "fetch-text-domparser",
        r##"
        fetch("/soap").then(function (r) {
          out.push("fetch-type=" +
            r.headers.get("content-type"));
          return r.text();
        }).then(function (text) {
          var doc = new DOMParser().parseFromString(
            text, "application/xml");
          out.push("fetch-doc=" + doc
            .getElementsByTagNameNS("urn:example", "Price")[0]
            .textContent);
        });
        fetch("/xml").then(function (r) { return r.text(); })
          .then(function (text) {
            var doc = new DOMParser().parseFromString(
              text, "text/xml");
            out.push("fetch-xml=" + Array.from(
              doc.getElementsByTagName("item")).map(
              function (n) { return n.textContent; }).join(","));
          });
        "##,
    ),
];

#[test]
fn soap_sync_differential() {
    let (_guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, SOAP_SYNC, false);
    assert!(
        mismatches.is_empty(),
        "SOAP sync mismatches ({} of {}):\n{}",
        mismatches.len(),
        SOAP_SYNC.len(),
        mismatches
            .iter()
            .map(|(name, quick, tok)| format!("{name}\n  quick: {quick}\n  tok:   {tok}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn soap_async_differential() {
    let (_guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, SOAP_ASYNC, true);
    assert!(
        mismatches.is_empty(),
        "SOAP async mismatches ({} of {}):\n{}",
        mismatches.len(),
        SOAP_ASYNC.len(),
        mismatches
            .iter()
            .map(|(name, quick, tok)| format!("{name}\n  quick: {quick}\n  tok:   {tok}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
}
