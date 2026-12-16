//! Page proof (DOM programme FINAL): the same authored HTML
//! pages run in the QuickJS realm (`TabJs` + `TestHost`) and
//! the tok-js realm (`TokJsRealm` + identical `TestHost`),
//! with identical mock fetch/storage backends, and the
//! observable result is compared byte for byte: document
//! title, console lines, script-error count, and serialized
//! DOM (`document.documentElement.innerHTML`) after running
//! the loop to idle.
//!
//! Harness shape (honest limits): the document is parsed by
//! `TestHost::from_html` (real `pluto-html` DOM) and inline
//! `<script>` bodies are extracted in document order and
//! evaluated as script tasks. Scripts therefore see the fully
//! parsed document regardless of position; every authored
//! page puts its scripts at the end of `<body>` (module
//! scripts are deferred by definition), so this matches
//! parse-time execution for these pages. There is no saved
//! page corpus or WPT checkout in the tree to reuse (only
//! `fixtures/box-shadow-probe.html`), so the pages are
//! authored here, one per surface family. The tok-js realm
//! is one-per-process with no reset, so pages run
//! sequentially in it with the stage reset helpers between
//! pages and page-unique global names; QuickJS gets a fresh
//! tab per page. That asymmetry is itself a flip blocker
//! (TOK-JS-EMBEDDING.md, flip-readiness report).
//!
//! Run: `cargo test -p pluto-js --features tok-js --test
//! page_proof -- --nocapture` prints the per-page table.

use std::sync::Mutex;

use pluto_js::{EvalKind, JsEngine, JsValue, RealmConfig, TabJs, TokJsRealm};

static LOCK: Mutex<()> = Mutex::new(());

const ORIGIN: &str = "https://example.com/";

/// Deterministic fetch mock serving both engines: JSON and
/// text routes, a POST echo, 404 otherwise.
struct MockFetchBackend;

impl pluto_js::bindings::fetch::FetchBackend for MockFetchBackend {
    fn document_origin(&self) -> Option<pluto_ipc::Origin> {
        Some(pluto_ipc::Origin::from_url(ORIGIN))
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
            .split(['?', '#'])
            .next()
            .unwrap_or("/")
            .to_string();
        let (status, ctype, body): (u16, &str, Vec<u8>) = match path.as_str() {
            "/api/items" => (
                200,
                "application/json",
                br#"[{"name":"apple","price":3},{"name":"pear","price":5},{"name":"fig","price":7}]"#
                    .to_vec(),
            ),
            "/api/text" => (200, "text/plain", b"hello from mock".to_vec()),
            "/api/echo" => (
                200,
                "text/plain",
                request.body.clone().unwrap_or_default(),
            ),
            _ => (404, "text/plain", b"nope".to_vec()),
        };
        let _ = stream_tx.send(FetchStreamEvent::Headers {
            id,
            status,
            status_text: String::new(),
            headers: vec![("Content-Type".to_string(), ctype.to_string())],
            response_type: ResponseType::Basic,
        });
        let _ = stream_tx.send(FetchStreamEvent::Chunk { id, bytes: body });
        let _ = stream_tx.send(FetchStreamEvent::Done { id });
    }
}

/// Host driving a page needs after its scripts + idle, the
/// steps a shell would perform (rendering-step observer
/// delivery, traversal commit).
#[derive(Clone, Copy, PartialEq)]
enum HostAction {
    None,
    Observers,
    PopstateHash,
}

struct Page {
    name: &'static str,
    html: &'static str,
    host: HostAction,
}

const PAGES: &[Page] = &[
    Page {
        name: "static",
        host: HostAction::None,
        html: r##"<!doctype html><html><head><title>Static Page</title></head><body><h1 class="hd">Hello &amp; welcome</h1><table><tr><td>a</td><td>1</td></tr><tr><td>b</td><td>2</td></tr></table><p data-x="y">tail</p></body></html>"##,
    },
    Page {
        name: "dom-mutation",
        host: HostAction::None,
        html: r##"<!doctype html><html><head><title>Before</title></head><body><div id="app"><p id="para">Hello</p></div><ul id="list"></ul><script>
var ppList = document.getElementById("list");
["one","two","three"].forEach(function (t, i) {
  var li = document.createElement("li");
  li.textContent = t;
  li.dataset.idx = String(i);
  li.className = i === 1 ? "item hot" : "item";
  ppList.appendChild(li);
});
var ppPara = document.getElementById("para");
ppPara.classList.add("lead");
ppPara.classList.toggle("hot");
ppPara.setAttribute("data-state", "ready");
ppPara.style.color = "rgb(1, 2, 3)";
var ppExtra = document.createElement("span");
ppExtra.innerHTML = "<b>bold</b> and <i>italic</i>";
document.getElementById("app").appendChild(ppExtra);
var ppClone = ppList.children[0].cloneNode(true);
ppClone.textContent = "one-clone";
ppList.insertBefore(ppClone, ppList.children[1]);
ppList.removeChild(ppList.children[3]);
document.title = "After " + document.querySelectorAll("#list li").length;
console.log("items", ppList.children.length, ppPara.className, ppPara.dataset.state);
console.log("qs", document.querySelector(".hot").textContent, document.getElementById("app").children.length);
</script></body></html>"##,
    },
    Page {
        name: "event-delegation",
        host: HostAction::None,
        html: r##"<!doctype html><html><head><title>Events</title></head><body><ul id="menu"><li><button data-n="a">A</button></li><li><button data-n="b">B</button></li><li><button data-n="c">C</button></li></ul><div id="log"></div><script>
var ppLog = document.getElementById("log");
var ppSeen = [];
document.getElementById("menu").addEventListener("click", function (e) {
  ppSeen.push("bubble:" + e.target.dataset.n + ":" + e.currentTarget.id);
}, false);
document.getElementById("menu").addEventListener("click", function (e) {
  ppSeen.push("capture:" + e.target.dataset.n);
}, true);
document.addEventListener("ping", function (e) {
  ppSeen.push("ping:" + e.detail);
  e.preventDefault();
});
var ppBtns = document.querySelectorAll("button");
ppBtns[1].click();
ppBtns[2].click();
ppBtns[1].click();
var ppEv = new CustomEvent("ping", { bubbles: true, cancelable: true, detail: 42 });
var ppNotCanceled = ppBtns[0].dispatchEvent(ppEv);
ppBtns[0].dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
document.addEventListener("keydown", function (e) { ppSeen.push("key:" + e.key); });
ppBtns[0].dispatchEvent(new KeyboardEvent("keydown", { key: "Tab", bubbles: true }));
ppLog.textContent = ppSeen.join(" ");
console.log("delegation", ppSeen.length, "notCanceled", ppNotCanceled, "prevented", ppEv.defaultPrevented);
</script></body></html>"##,
    },
    Page {
        name: "form-validation",
        host: HostAction::None,
        html: r##"<!doctype html><html><head><title>Form</title></head><body><form id="f" action="/submit"><input id="name" name="name" required><input id="email" name="email" type="email" required><input id="age" name="age" type="number" min="0" max="120"><button id="go" type="submit">Go</button></form><div id="out"></div><script>
var ppForm = document.getElementById("f");
var ppOut = [];
var ppInvalid = [];
ppForm.addEventListener("invalid", function (e) { ppInvalid.push(e.target.id); }, true);
ppForm.addEventListener("submit", function (e) {
  e.preventDefault();
  var fd = new FormData(ppForm);
  ppOut.push("submit:" + fd.get("name") + ":" + fd.get("email") + ":" + fd.get("age"));
});
ppOut.push("empty-valid:" + ppForm.checkValidity());
document.getElementById("name").value = "Erin";
document.getElementById("email").value = "not-an-email";
var ppEmail = document.getElementById("email");
ppOut.push("email-valid:" + ppEmail.checkValidity() + ":typeMismatch:" + ppEmail.validity.typeMismatch);
ppOut.push("report:" + ppEmail.reportValidity());
document.getElementById("age").value = "200";
ppOut.push("age-valid:" + document.getElementById("age").checkValidity() + ":rangeOverflow:" + document.getElementById("age").validity.rangeOverflow);
ppEmail.value = "erin@example.com";
document.getElementById("age").value = "42";
ppOut.push("all-valid:" + ppForm.checkValidity());
ppForm.requestSubmit(document.getElementById("go"));
ppOut.push("invalid-events:" + ppInvalid.join(","));
document.getElementById("out").textContent = ppOut.join(" ");
console.log(ppOut.join(" "));
</script></body></html>"##,
    },
    Page {
        name: "fetch-render",
        host: HostAction::None,
        html: r##"<!doctype html><html><head><title>Fetch</title></head><body><ul id="items"></ul><div id="status">loading</div><script>
fetch("/api/items").then(function (r) {
  document.getElementById("status").textContent = "status:" + r.status + ":ok:" + r.ok;
  return r.json();
}).then(function (items) {
  var ul = document.getElementById("items");
  items.forEach(function (it) {
    var li = document.createElement("li");
    li.textContent = it.name + "=" + it.price;
    ul.appendChild(li);
  });
  return fetch("/api/echo", { method: "POST", body: "ping-body" });
}).then(function (r) { return r.text(); }).then(function (t) {
  document.getElementById("status").textContent += ":echo:" + t;
  console.log("fetched", document.getElementById("items").children.length);
}).catch(function (e) {
  document.getElementById("status").textContent = "error:" + e.message;
});
</script></body></html>"##,
    },
    Page {
        name: "storage",
        host: HostAction::None,
        html: r##"<!doctype html><html><head><title>Storage</title></head><body><div id="out"></div><script>
localStorage.setItem("theme", "dark");
localStorage.setItem("count", "3");
localStorage.setItem("theme", "light");
sessionStorage.setItem("tab", "one");
var ppKeys = [];
for (var i = 0; i < localStorage.length; i++) ppKeys.push(localStorage.key(i));
var ppBefore = [localStorage.getItem("theme"), localStorage.getItem("count"),
  sessionStorage.getItem("tab"), String(localStorage.length),
  String(sessionStorage.length), ppKeys.join(",")].join(":");
localStorage.removeItem("count");
document.cookie = "pp=1; path=/";
var ppAfter = [String(localStorage.length), String(localStorage.getItem("count")),
  document.cookie].join(":");
document.getElementById("out").textContent = ppBefore + " | " + ppAfter;
console.log("storage", ppBefore, "|", ppAfter);
</script></body></html>"##,
    },
    Page {
        name: "canvas",
        host: HostAction::None,
        html: r##"<!doctype html><html><head><title>Canvas</title></head><body><canvas id="cv" width="8" height="6"></canvas><div id="out"></div><script>
var ppCv = document.getElementById("cv");
var ppCtx = ppCv.getContext("2d");
ppCtx.fillStyle = "#ff0000";
ppCtx.fillRect(0, 0, 4, 6);
ppCtx.fillStyle = "rgb(0, 0, 255)";
ppCtx.fillRect(4, 0, 4, 3);
ppCtx.fillStyle = "#00ff00";
ppCtx.beginPath();
ppCtx.arc(6, 4, 1, 0, Math.PI * 2);
ppCtx.fill();
var ppData = ppCtx.getImageData(0, 0, 8, 6).data;
var ppPx = [ppData[0], ppData[1], ppData[2], ppData[3],
  ppData[16], ppData[17], ppData[18], ppData[19],
  ppData[(4 * 8 + 6) * 4], ppData[(4 * 8 + 6) * 4 + 1]].join(",");
var ppUrl = ppCv.toDataURL();
document.getElementById("out").textContent =
  "px:" + ppPx + " url:" + ppUrl.slice(0, 22) + " len:" + ppUrl.length;
console.log("canvas", ppPx, ppUrl.length);
</script></body></html>"##,
    },
    Page {
        name: "custom-element-shadow",
        host: HostAction::None,
        html: r##"<!doctype html><html><head><title>CE</title></head><body><x-card id="card1" label="First">light text</x-card><div id="log"></div><script>
var ppCeLog = [];
class PpCard extends HTMLElement {
  static get observedAttributes() { return ["label"]; }
  constructor() {
    super();
    var root = this.attachShadow({ mode: "open" });
    root.innerHTML = "<h2></h2><slot></slot>";
  }
  connectedCallback() {
    ppCeLog.push("connected:" + this.id);
    this.shadowRoot.querySelector("h2").textContent = this.getAttribute("label");
  }
  attributeChangedCallback(name, oldV, newV) {
    ppCeLog.push("attr:" + name + ":" + oldV + "->" + newV);
    if (this.shadowRoot) this.shadowRoot.querySelector("h2").textContent = newV;
  }
}
customElements.define("x-card", PpCard);
var ppCard1 = document.getElementById("card1");
ppCard1.setAttribute("label", "Renamed");
var ppCard2 = document.createElement("x-card");
ppCard2.id = "card2";
ppCard2.setAttribute("label", "Second");
ppCard2.textContent = "second light";
document.body.appendChild(ppCard2);
var ppSlot = ppCard1.shadowRoot.querySelector("slot");
var ppAssigned = ppSlot.assignedNodes().map(function (n) { return n.textContent; }).join(",");
document.getElementById("log").textContent = ppCeLog.join(" ") +
  " | shadow1:" + ppCard1.shadowRoot.innerHTML +
  " | assigned:" + ppAssigned +
  " | upgraded:" + (ppCard1 instanceof PpCard);
console.log("ce", ppCeLog.join(" "), ppAssigned);
</script></body></html>"##,
    },
    Page {
        name: "observers",
        host: HostAction::Observers,
        html: r##"<!doctype html><html><head><title>Observers</title></head><body><div id="box">start</div><div id="log"></div><script>
var ppObsLog = [];
var ppBox = document.getElementById("box");
function ppObsRender() {
  document.getElementById("log").textContent = ppObsLog.join(" ");
}
var ppMo = new MutationObserver(function (records) {
  records.forEach(function (r) {
    ppObsLog.push("mut:" + r.type + ":" + (r.attributeName || r.addedNodes.length));
  });
  ppObsRender();
});
ppMo.observe(ppBox, { childList: true, attributes: true });
var ppRo = new ResizeObserver(function (entries) {
  entries.forEach(function (e) {
    ppObsLog.push("resize:" + e.contentRect.width + "x" + e.contentRect.height);
  });
  ppObsRender();
});
ppRo.observe(ppBox);
var ppIo = new IntersectionObserver(function (entries) {
  entries.forEach(function (e) {
    ppObsLog.push("io:" + e.isIntersecting + ":" + e.intersectionRatio);
  });
  ppObsRender();
}, { threshold: 0.5 });
ppIo.observe(ppBox);
ppBox.setAttribute("data-seen", "1");
var ppKid = document.createElement("span");
ppKid.textContent = "kid";
ppBox.appendChild(ppKid);
console.log("observers armed");
</script></body></html>"##,
    },
    Page {
        name: "spa-router",
        host: HostAction::PopstateHash,
        html: r##"<!doctype html><html><head><title>SPA</title></head><body><nav id="nav"></nav><main id="view"></main><script>
function ppRender(route) {
  document.getElementById("view").textContent = "route:" + route;
  document.title = "SPA " + route;
}
ppRender("home");
history.pushState({ route: "about" }, "", "/about");
ppRender("about");
console.log("pushed", location.pathname, history.length, JSON.stringify(history.state));
window.addEventListener("popstate", function (e) {
  ppRender(e.state ? e.state.route : "none");
  console.log("popstate", JSON.stringify(e.state), location.pathname);
});
window.addEventListener("hashchange", function (e) {
  document.getElementById("nav").textContent = "hash:" + location.hash;
  console.log("hashchange", e.oldURL, e.newURL);
});
</script></body></html>"##,
    },
    Page {
        name: "async-render",
        host: HostAction::None,
        html: r##"<!doctype html><html><head><title>Async</title></head><body><div id="out">pending</div><script>
var ppOrder = [];
function ppDelay(ms, tag) {
  return new Promise(function (resolve) {
    setTimeout(function () { ppOrder.push(tag); resolve(tag); }, ms);
  });
}
async function ppMain() {
  ppOrder.push("start");
  var both = await Promise.all([ppDelay(10, "slow"), ppDelay(0, "fast")]);
  ppOrder.push("all:" + both.join(","));
  var text = await fetch("/api/text").then(function (r) { return r.text(); });
  ppOrder.push("fetch:" + text);
  document.getElementById("out").textContent = ppOrder.join(" ");
  console.log("async done", ppOrder.length);
}
queueMicrotask(function () { ppOrder.push("micro"); });
requestAnimationFrame(function () { ppOrder.push("raf"); });
Promise.resolve().then(function () { ppOrder.push("promise"); });
ppMain();
ppOrder.push("sync-end");
</script></body></html>"##,
    },
    Page {
        name: "cssom-timers",
        host: HostAction::None,
        html: r##"<!doctype html><html><head><title>CSSOM</title></head><body><div id="box" style="color: red">box</div><div id="out"></div><script>
var ppBox2 = document.getElementById("box");
ppBox2.style.setProperty("background-color", "rgb(9, 8, 7)");
ppBox2.style.fontSize = "20px";
var ppRect = ppBox2.getBoundingClientRect();
var ppTicks = 0;
var ppOrder2 = ["css:" + ppBox2.style.getPropertyValue("color"),
  "bg:" + ppBox2.style.backgroundColor,
  "rect:" + ppRect.width + "x" + ppRect.height,
  "mq:" + window.matchMedia("(min-width: 500px)").matches,
  "iw:" + window.innerWidth];
var ppIv = setInterval(function () {
  ppTicks++;
  ppOrder2.push("tick" + ppTicks);
  if (ppTicks >= 3) {
    clearInterval(ppIv);
    document.getElementById("out").textContent = ppOrder2.join(" ");
    console.log("timers done", ppTicks);
  }
}, 5);
setTimeout(function () { ppOrder2.push("timeout0"); }, 0);
</script></body></html>"##,
    },
    Page {
        name: "module",
        host: HostAction::None,
        html: r##"<!doctype html><html><head><title>Module</title></head><body><div id="out">pending</div><script type="module">
import { greet, items } from "./lib.js";
const lazy = await import("./lazy.js");
const el = document.getElementById("out");
el.textContent = greet("page") + " " + items.join("+") + " " + lazy.default;
console.log("module", el.textContent);
</script></body></html>"##,
    },
];

const MODULE_ENTRY: &str = "https://example.com/page-proof/main.js";
const MODULE_SOURCES: &[(&str, &str)] = &[
    (
        "https://example.com/page-proof/lib.js",
        "export function greet(who) { return 'hello ' + who; }\n\
         export const items = ['a', 'b', 'c'];\n",
    ),
    (
        "https://example.com/page-proof/lazy.js",
        "export default 'lazy-loaded';\n",
    ),
];

/// TestHost with a cookie jar (the plain TestHost has none,
/// so `document.cookie` would read "" on both engines and
/// prove nothing). Same delegation shape as the stage-F
/// differential's CookieHost; used for the storage page
/// only, identically on both engines.
struct CookieHost {
    inner: pluto_js::bindings::test_host::TestHost,
    jar: Vec<(String, String)>,
}

macro_rules! delegate_host {
    ($($name:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)?);* $(;)?) => {$(
        fn $name(&self, $($arg: $ty),*) $(-> $ret)? {
            self.inner.$name($($arg),*)
        }
    )*};
}
macro_rules! delegate_host_mut {
    ($($name:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)?);* $(;)?) => {$(
        fn $name(&mut self, $($arg: $ty),*) $(-> $ret)? {
            self.inner.$name($($arg),*)
        }
    )*};
}

impl pluto_js::host::DomHost for CookieHost {
    delegate_host! {
        validate(key: pluto_js::DomKey) -> bool;
        document_element() -> Option<pluto_js::DomKey>;
        body() -> Option<pluto_js::DomKey>;
        get_element_by_id(id: &str) -> Option<pluto_js::DomKey>;
        text_content(key: pluto_js::DomKey) -> Option<String>;
        get_attribute(key: pluto_js::DomKey, name: &str) -> Option<String>;
        document_node() -> Option<pluto_js::DomKey>;
        head() -> Option<pluto_js::DomKey>;
        parent(key: pluto_js::DomKey) -> Option<pluto_js::DomKey>;
        children(key: pluto_js::DomKey) -> Vec<pluto_js::DomKey>;
        tag_name(key: pluto_js::DomKey) -> Option<String>;
        node_type(key: pluto_js::DomKey) -> Option<u16>;
        node_name(key: pluto_js::DomKey) -> Option<String>;
        namespace_uri(key: pluto_js::DomKey) -> Option<String>;
        title() -> Option<String>;
        collection_items(kind: &str, scope: pluto_js::DomKey, arg: &str, arg2: &str)
            -> Vec<pluto_js::DomKey>;
        query_selector(scope: pluto_js::DomKey, selector: &str)
            -> Option<pluto_js::DomKey>;
        query_selector_all(scope: pluto_js::DomKey, selector: &str)
            -> Vec<pluto_js::DomKey>;
        inner_html(key: pluto_js::DomKey) -> Option<String>;
        document_url() -> Option<String>;
        effective_base_url() -> Option<String>;
        window_name() -> String;
        character_data(key: pluto_js::DomKey) -> Option<String>;
        has_attribute(key: pluto_js::DomKey, name: &str) -> bool;
        attribute_names(key: pluto_js::DomKey) -> Vec<String>;
        forced_flush_count() -> u64
    }
    delegate_host_mut! {
        set_text_content(key: pluto_js::DomKey, text: &str) -> bool;
        set_attribute(key: pluto_js::DomKey, name: &str, value: &str) -> bool;
        set_title(title: &str) -> bool;
        set_document_url(url: &str);
        request_navigation(url: &str, replace: bool);
        set_character_data(key: pluto_js::DomKey, data: &str) -> bool;
        remove_attribute(key: pluto_js::DomKey, name: &str) -> bool;
        create_element(tag: &str) -> Option<pluto_js::DomKey>;
        create_text_node(data: &str) -> Option<pluto_js::DomKey>;
        append_child(parent: pluto_js::DomKey, child: pluto_js::DomKey)
            -> Result<(), pluto_js::host::DomHostError>;
        set_inner_html(key: pluto_js::DomKey, html: &str) -> bool;
        request_restlye_and_layout(key: pluto_js::DomKey);
        geometry(key: pluto_js::DomKey) -> Option<pluto_js::Geometry>
    }

    fn document_cookie(&self) -> Option<String> {
        Some(
            self.jar
                .iter()
                .map(|(n, v)| format!("{n}={v}"))
                .collect::<Vec<_>>()
                .join("; "),
        )
    }

    fn set_document_cookie(&mut self, cookie: &str) -> bool {
        let pair = cookie.split(';').next().unwrap_or_default().trim();
        if let Some((name, value)) = pair.split_once('=') {
            let name = name.trim().to_string();
            let value = value.trim().to_string();
            match self.jar.iter_mut().find(|(n, _)| *n == name) {
                Some((_, v)) => *v = value,
                None => self.jar.push((name, value)),
            }
        }
        true
    }
}

fn page_host(page: &Page) -> Box<dyn pluto_js::host::DomHost + Send> {
    if page.name == "storage" {
        Box::new(CookieHost {
            inner: pluto_js::bindings::test_host::TestHost::from_html(page.html),
            jar: Vec::new(),
        })
    } else {
        Box::new(pluto_js::bindings::test_host::TestHost::from_html(
            page.html,
        ))
    }
}

/// Extract inline scripts in document order: (is_module,
/// source). Authored pages only: no `src=`, no nested
/// `</script>` in strings.
fn extract_scripts(html: &str) -> Vec<(bool, String)> {
    let mut scripts = Vec::new();
    let mut rest = html;
    while let Some(at) = rest.find("<script") {
        let after = &rest[at..];
        let tag_end = after.find('>').expect("script tag closes");
        let tag = &after[..tag_end];
        assert!(!tag.contains("src="), "page proof pages are inline-only");
        let body_start = tag_end + 1;
        let body_end = after[body_start..]
            .find("</script>")
            .expect("script element closes")
            + body_start;
        scripts.push((
            tag.contains("type=\"module\""),
            after[body_start..body_end].to_string(),
        ));
        rest = &after[body_end + "</script>".len()..];
    }
    scripts
}

struct Outcome {
    observable: String,
    errors: usize,
    idle_ok: bool,
}

fn observable(title_and_dom: &str, console: &[(String, String)], errors: usize) -> String {
    format!("{title_and_dom}\n---console---\n{console:?}\n---errors---\n{errors}")
}

const READBACK: &str = "document.title + '\\n---dom---\\n' + document.documentElement.innerHTML";

fn run_page_quick(page: &Page) -> Outcome {
    let mut tab = TabJs::new(&RealmConfig::default()).expect("quickjs tab");
    tab.set_dom_host(page_host(page));
    tab.set_fetch_backend(std::sync::Arc::new(MockFetchBackend));
    tab.set_storage_backend(std::sync::Arc::new(
        pluto_js::bindings::storage::MemoryStorageBackend::new(),
    ));
    for (url, source) in MODULE_SOURCES {
        tab.module_sources().insert(url, source.to_string());
    }
    for (is_module, source) in extract_scripts(page.html) {
        if is_module {
            let _ = tab.start_module_async(MODULE_ENTRY, &source);
        } else {
            let _ = tab.eval_script(&source, "page.html");
        }
    }
    let mut idle_ok = tab.run_until_idle().is_ok();
    match page.host {
        HostAction::None => {}
        HostAction::Observers => {
            use pluto_js::observers::ComputedIntersection;
            for _ in 0..2 {
                tab.run_resize_observers();
                let mut geometry = std::collections::HashMap::new();
                for (id, target, _root, _margin) in tab.intersection_observation_targets() {
                    // TestHost geometry: every target [0,0,100,50]
                    // inside the 1024x768 viewport.
                    geometry.insert(
                        (id, target),
                        ComputedIntersection {
                            target_rect: [0.0, 0.0, 100.0, 50.0],
                            root_bounds: [0.0, 0.0, 1024.0, 768.0],
                            intersection_rect: [0.0, 0.0, 100.0, 50.0],
                            ratio: 1.0,
                            is_intersecting: true,
                        },
                    );
                }
                tab.run_intersection_observers_with_geometry(&geometry, 0.0, (0.0, 0.0));
                tab.deliver_pending_intersection_entries();
            }
            idle_ok &= tab.run_until_idle().is_ok();
        }
        HostAction::PopstateHash => {
            tab.dispatch_popstate(Some("{\"route\":\"home\"}".to_string()));
            tab.dispatch_hashchange(
                "https://example.com/about".to_string(),
                "https://example.com/about#team".to_string(),
            );
            idle_ok &= tab.run_until_idle().is_ok();
        }
    }
    let readback = match tab.eval_value(READBACK) {
        Ok(JsValue::String(s)) => s,
        other => format!("host-readback:{other:?}"),
    };
    let console = tab.take_console_lines();
    let errors = tab.script_errors().len();
    Outcome {
        observable: observable(&readback, &console, errors),
        errors,
        idle_ok,
    }
}

fn run_page_tok(realm: &mut TokJsRealm, page: &Page) -> Outcome {
    realm.set_dom_host(page_host(page));
    realm.reset_dom_state();
    realm.set_fetch_backend(std::sync::Arc::new(MockFetchBackend));
    realm.set_storage_backend(std::sync::Arc::new(
        pluto_js::bindings::storage::MemoryStorageBackend::new(),
    ));
    realm.reset_history();
    realm.set_visible(true);
    realm.take_script_errors();
    realm.take_console_lines();
    realm.reset_observers_custom_elements_selection();
    let _ = realm.eval_expr("__plutoResetStageL()");
    let _ = realm.eval_expr("__plutoResetStageM()");
    let sources = pluto_js::ModuleSources::new();
    for (url, source) in MODULE_SOURCES {
        sources.insert(url, source.to_string());
    }
    let _ = realm.install_module_loader(sources);
    realm.set_virtual_clock(true);
    for (is_module, source) in extract_scripts(page.html) {
        if is_module {
            let _ = realm.start_module(MODULE_ENTRY, &source, 1);
        } else {
            let _ = realm.eval(EvalKind::Classic, &source, "page.html");
            let _ = realm.script_task_checkpoint();
        }
    }
    let mut idle_ok = realm.run_until_idle().is_ok();
    match page.host {
        HostAction::None => {}
        HostAction::Observers => {
            for _ in 0..2 {
                realm.run_resize_observers();
                realm.run_intersection_observers();
                realm.deliver_pending_intersection_entries();
            }
            idle_ok &= realm.run_until_idle().is_ok();
        }
        HostAction::PopstateHash => {
            let _ = realm.dispatch_popstate(Some("{\"route\":\"home\"}".to_string()));
            let _ = realm.dispatch_hashchange(
                "https://example.com/about",
                "https://example.com/about#team",
            );
            idle_ok &= realm.run_until_idle().is_ok();
        }
    }
    let readback = match realm.eval_expr(READBACK) {
        Ok(JsValue::String(s)) => s,
        other => format!("host-readback:{other:?}"),
    };
    let console = realm.take_console_lines();
    let errors = realm.take_script_errors().len();
    // Leave the shared realm clean for the next page.
    realm.set_virtual_clock(false);
    realm.reset_timers();
    realm.reset_observers_custom_elements_selection();
    let _ = realm.eval_expr("__plutoResetStageL()");
    let _ = realm.eval_expr("__plutoResetStageM()");
    realm.reset_history();
    realm.reset_storage();
    realm.clear_fetch_backend();
    realm.clear_dom_host();
    Outcome {
        observable: observable(&readback, &console, errors),
        errors,
        idle_ok,
    }
}

#[test]
fn page_proof_quickjs_vs_tok() {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut realm = TokJsRealm::new().expect("claim tok-js realm");
    let mut mismatches = Vec::new();
    println!(
        "{:<24} {:>8} {:>8} {:>8}",
        "page", "quickjs", "tok-js", "match"
    );
    for page in PAGES {
        let quick = run_page_quick(page);
        let tok = run_page_tok(&mut realm, page);
        let quick_pass = quick.errors == 0 && quick.idle_ok;
        let tok_pass = tok.errors == 0 && tok.idle_ok;
        let matched = quick.observable == tok.observable;
        println!(
            "{:<24} {:>8} {:>8} {:>8}",
            page.name,
            if quick_pass { "PASS" } else { "FAIL" },
            if tok_pass { "PASS" } else { "FAIL" },
            if matched { "yes" } else { "NO" }
        );
        if std::env::var_os("PAGE_PROOF_DUMP").is_some() {
            println!(
                "=== {} (tok-js observable) ===\n{}",
                page.name, tok.observable
            );
        }
        if !matched || !quick_pass || !tok_pass {
            mismatches.push((page.name, quick, tok));
        }
    }
    println!(
        "page proof: {}/{} pages identical",
        PAGES.len() - mismatches.len(),
        PAGES.len()
    );
    for (name, quick, tok) in &mismatches {
        println!(
            "=== mismatch: {name} ===\n--- quickjs ---\n{}\n--- tok-js ---\n{}",
            quick.observable, tok.observable
        );
    }
    assert!(
        mismatches.is_empty(),
        "{} page(s) diverged or errored (see table above)",
        mismatches.len()
    );
}
