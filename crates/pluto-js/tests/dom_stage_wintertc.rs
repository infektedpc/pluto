//! WinterTC tail round RT2 differential tests (Erin
//! 2026-12-18 Node/Deno/Bun/React/WinterTC programme):
//! URLPattern, CompressionStream/DecompressionStream, BYOB
//! trio, onunhandledrejection/onrejectionhandled +
//! PromiseRejectionEvent firing, DOMException instanceof
//! Error, reportError/onerror semantics. One shared
//! implementation (src/bindings/wintertc_family.js) runs
//! verbatim in both engines (QuickJS via api178.rs, tok-js
//! as prelude part 17); RT1's CLI prelude implementations
//! (tok-js/runtime/prelude.js) are the port source, Node 24
//! / Bun 1.4.4 the shape oracle where QuickJS had no API.
//! See tok-js docs/RUNTIME-COMPAT.md RT2.
//!
//! Deterministic observables only: compressed bytes are
//! compared by round-trip + known-vector decode, never raw
//! (encoder chunking/level is implementation-defined);
//! rejection events are dumped after settling (QuickJS's
//! tracker fires synchronously, tok-js at the microtask
//! checkpoint — the family normalises the observable
//! outcome, exact intra-task ordering is a stated partial).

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
        eprintln!("wintertc {label}: {total}/{total} identical");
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
        "wintertc-presence",
        r##"
      var ifaces = ["AbortController","AbortSignal","Event",
        "EventTarget","CustomEvent","ErrorEvent",
        "MessageChannel","MessageEvent","MessagePort",
        "PromiseRejectionEvent","DOMException","Headers",
        "Request","Response","FormData","Blob","File",
        "CompressionStream","DecompressionStream",
        "ByteLengthQueuingStrategy",
        "CountQueuingStrategy",
        "ReadableByteStreamController","ReadableStream",
        "ReadableStreamBYOBReader",
        "ReadableStreamBYOBRequest",
        "ReadableStreamDefaultController",
        "ReadableStreamDefaultReader","TransformStream",
        "TransformStreamDefaultController","WritableStream",
        "WritableStreamDefaultController",
        "WritableStreamDefaultWriter","TextDecoder",
        "TextDecoderStream","TextEncoder","TextEncoderStream",
        "URL","URLSearchParams","URLPattern","Crypto",
        "CryptoKey","SubtleCrypto","Performance"];
      var missing = ifaces.filter(function (n) {
        return typeof globalThis[n] !== "function";
      });
      var globals = ["globalThis","atob","btoa",
        "clearTimeout","clearInterval","onerror",
        "onunhandledrejection","onrejectionhandled",
        "queueMicrotask","reportError","self","setTimeout",
        "setInterval","structuredClone","fetch","console",
        "crypto","performance"];
      var missingG = globals.filter(function (n) {
        return !(n in globalThis);
      });
      return "ifaces=" + (ifaces.length - missing.length) +
        "/" + ifaces.length + " missing=" + missing.join(",") +
        " globals=" + (globals.length - missingG.length) +
        "/" + globals.length + " missingG=" +
        missingG.join(",") + " ua=" +
        (navigator.userAgent.indexOf("Pluto/") === 0);
    "##,
    ),
    (
        "domexception-shape",
        r##"
      var out = [];
      var e = new DOMException("m", "AbortError");
      out.push([e instanceof DOMException, e instanceof Error,
        e.name, e.message, e.code,
        e.constructor === DOMException, String(e),
        Object.prototype.toString.call(e),
        Object.keys(e).join(",")].join("/"));
      var d = new DOMException();
      out.push([d.name, JSON.stringify(d.message), d.code,
        String(d)].join("/"));
      out.push("quota=" +
        new DOMException("q", "QuotaExceededError").code);
      out.push("unknown=" +
        new DOMException("u", "NopeError").code);
      out.push("chain=" +
        (Object.getPrototypeOf(DOMException.prototype) ===
          Error.prototype));
      out.push("len=" + DOMException.length +
        " name=" + DOMException.name);
      out.push("consts=" + [DOMException.ABORT_ERR,
        DOMException.prototype.ABORT_ERR,
        DOMException.QUOTA_EXCEEDED_ERR,
        DOMException.DOMSTRING_SIZE_ERR,
        DOMException.DATA_CLONE_ERR].join(","));
      out.push("proto=" + [DOMException.prototype.name,
        JSON.stringify(DOMException.prototype.message),
        DOMException.prototype.code].join("/"));
      try { DOMException("m"); out.push("no-new=ok"); }
      catch (err) { out.push("no-new=" + err.name); }
      class Sub extends DOMException {}
      var sub = new Sub("s", "NotFoundError");
      out.push("sub=" + [sub instanceof Sub,
        sub instanceof DOMException, sub instanceof Error,
        sub.code, String(sub)].join("/"));
      try { throw new DOMException("t", "InvalidStateError"); }
      catch (err) {
        out.push("caught=" + (err instanceof Error) + "/" +
          err.name + "/" + err.code);
      }
      return out.join("|");
    "##,
    ),
    (
        "promise-rejection-event-shape",
        r##"
      var out = [];
      var p = Promise.resolve(1);
      var pre = new PromiseRejectionEvent("unhandledrejection",
        { promise: p, reason: "r", cancelable: true });
      out.push([pre instanceof PromiseRejectionEvent,
        pre instanceof Event, pre.type, pre.reason,
        pre.promise === p, pre.cancelable,
        Object.prototype.toString.call(pre),
        Object.keys(pre).join(",")].join("/"));
      out.push("len=" + PromiseRejectionEvent.length);
      out.push("chain=" +
        (Object.getPrototypeOf(
          PromiseRejectionEvent.prototype) ===
          Event.prototype));
      var bare = new PromiseRejectionEvent("rejectionhandled");
      out.push("bare=" + [bare.promise, bare.reason,
        bare.cancelable].join("/"));
      try {
        PromiseRejectionEvent.prototype.reason;
        out.push("brand=ok");
      } catch (e) { out.push("brand=" + e.name); }
      try { PromiseRejectionEvent("x"); out.push("no-new=ok"); }
      catch (e) { out.push("no-new=" + e.name); }
      class Sub extends PromiseRejectionEvent {}
      var sub = new Sub("unhandledrejection",
        { promise: p, reason: 7 });
      out.push("sub=" + [sub instanceof Sub,
        sub instanceof PromiseRejectionEvent, sub.reason]
        .join("/"));
      return out.join("|");
    "##,
    ),
    (
        "handler-props-shape",
        r##"
      var out = [];
      ["onerror","onunhandledrejection",
       "onrejectionhandled"].forEach(function (prop) {
        var desc = Object.getOwnPropertyDescriptor(
          globalThis, prop);
        out.push(prop + "=" + [prop in globalThis,
          globalThis[prop], typeof desc.get,
          typeof desc.set, desc.enumerable,
          desc.configurable].join("/"));
      });
      var fn = function () {};
      globalThis.onunhandledrejection = fn;
      out.push("set=" +
        (globalThis.onunhandledrejection === fn));
      globalThis.onunhandledrejection = "nope";
      out.push("nonfn=" + globalThis.onunhandledrejection);
      globalThis.onrejectionhandled = fn;
      out.push("set2=" +
        (globalThis.onrejectionhandled === fn));
      globalThis.onrejectionhandled = null;
      out.push("clear=" + globalThis.onrejectionhandled);
      return out.join("|");
    "##,
    ),
    (
        "report-error",
        r##"
      var out = [];
      window.addEventListener("error", function (e) {
        out.push("listener:" + e.type + ":" + e.message +
          ":" + (e.error && e.error.message) + ":" +
          e.cancelable);
      });
      window.onerror = function () {
        out.push("onerror:" + arguments.length + ":" +
          arguments[0] + ":" +
          (arguments[4] && arguments[4].message));
        return true;
      };
      reportError(new Error("reported"));
      out.push("after-cancel");
      window.onerror = function () {
        out.push("onerror-nocancel");
        return false;
      };
      reportError("string-error");
      out.push("after-nocancel");
      window.onerror = null;
      return out.join("|");
    "##,
    ),
    (
        "urlpattern-shape",
        r##"
      var out = [];
      var u = new URLPattern({ pathname: "/books/:id" });
      out.push([u.protocol, u.username, u.password,
        u.hostname, u.port, u.pathname, u.search, u.hash]
        .join("|"));
      out.push("tag=" + Object.prototype.toString.call(u) +
        " inst=" + (u instanceof URLPattern) +
        " len=" + URLPattern.length +
        " testLen=" + URLPattern.prototype.test.length);
      var e = u.exec(
        "https://user:pw@example.com:8080/books/42?x=1#h");
      out.push("exec=" + JSON.stringify(e.pathname) + " " +
        JSON.stringify(e.protocol) + " " +
        JSON.stringify(e.hostname) + " " +
        JSON.stringify(e.inputs));
      out.push("test=" + [u.test("https://e.com/books/42"),
        u.test("https://e.com/books"),
        u.test("not a url"), u.exec("not a url"),
        u.test()].join(","));
      var bare = new URLPattern();
      out.push("bare=" + [bare.protocol, bare.pathname,
        bare.test("https://e.com/x")].join("|"));
      try {
        URLPattern.prototype.test.call({}, "https://e.com/");
        out.push("brand=ok");
      } catch (err) { out.push("brand=" + err.name); }
      try { URLPattern({ pathname: "/x" });
        out.push("no-new=ok"); }
      catch (err) { out.push("no-new=" + err.name); }
      class Sub extends URLPattern {}
      var sub = new Sub({ pathname: "/x" });
      out.push("sub=" + [sub instanceof Sub,
        sub instanceof URLPattern,
        sub.test("https://e.com/x")].join("/"));
      return out.join("|");
    "##,
    ),
    (
        "urlpattern-string-base",
        r##"
      var out = [];
      var u = new URLPattern(
        "https://*.example.com/books/:id");
      out.push([u.protocol, u.hostname, u.pathname,
        u.test("https://a.example.com/books/1"),
        u.test("https://example.com/books/1"),
        u.test("https://a.b.example.com/books/1")]
        .join("|"));
      var b = new URLPattern("/books/:id",
        "https://example.com");
      out.push([b.protocol, b.hostname, b.pathname]
        .join("|"));
      var rel = new URLPattern("books/:id",
        "https://e.com/x/");
      out.push([rel.pathname,
        rel.test("https://e.com/x/books/1")].join("|"));
      var obj = new URLPattern({ pathname: "books/:id",
        baseURL: "https://e.com/x/" });
      out.push([obj.pathname, obj.protocol, obj.hostname]
        .join("|"));
      var joints = new URLPattern({ protocol: "https:",
        search: "?q=:v", hash: "#s=:w",
        hostname: "EXAMPLE.com" });
      out.push([joints.protocol, joints.search, joints.hash,
        joints.hostname,
        joints.test("https://example.com/?q=1#s=2")]
        .join("|"));
      var user = new URLPattern("https://:user@e.com/");
      out.push([user.username,
        user.test("https://bob@e.com/")].join("|"));
      var empty = new URLPattern({ pathname: "" });
      out.push("empty=" + JSON.stringify(empty.pathname) +
        "/" + empty.test("https://e.com/"));
      return out.join("|");
    "##,
    ),
    (
        "urlpattern-groups",
        r##"
      var out = [];
      function show(label, pattern, url) {
        var u = new URLPattern(pattern);
        var e = u.exec(url);
        out.push(label + "=" + (e
          ? JSON.stringify(e.pathname.groups) : "null") +
          "/" + u.test(url));
      }
      show("opt", { pathname: "/books/:id?" },
        "https://e.com/books");
      show("opt2", { pathname: "/books/:id?" },
        "https://e.com/books/3");
      show("plus", { pathname: "/files/:path+" },
        "https://e.com/files/a/b");
      show("plus-empty", { pathname: "/files/:path+" },
        "https://e.com/files");
      show("star-named", { pathname: "/files/:path*" },
        "https://e.com/files");
      show("star", { pathname: "/files/*" },
        "https://e.com/files/a/b");
      show("regex", { pathname: "/books/:id(\\d+)" },
        "https://e.com/books/42");
      show("regex-no", { pathname: "/books/:id(\\d+)" },
        "https://e.com/books/ab");
      show("anon", { pathname: "/books/(\\d+)" },
        "https://e.com/books/42");
      show("group-opt", { pathname: "/books{/:id}?" },
        "https://e.com/books");
      show("group-opt2", { pathname: "/books{/:id}?" },
        "https://e.com/books/3");
      show("escaped", { pathname: "/a\\:b/:id" },
        "https://e.com/a:b/1");
      var search = new URLPattern({ search: "q=:v" });
      out.push("search=" + JSON.stringify(
        search.exec("https://e.com/?q=hi").search));
      var port = new URLPattern(
        { hostname: "e.com", port: ":p" });
      out.push("port=" + JSON.stringify(
        port.exec("https://e.com:8080/").port));
      return out.join("|");
    "##,
    ),
    (
        "urlpattern-invalid",
        r##"
      var out = [];
      function attempt(label, fn) {
        try { fn(); out.push(label + "=ok"); }
        catch (e) { out.push(label + "=" + e.name); }
      }
      attempt("obj+base", function () {
        return new URLPattern({ pathname: "/x" },
          "https://e.com");
      });
      attempt("bad-base", function () {
        return new URLPattern("/x", "not a url");
      });
      attempt("number", function () {
        return new URLPattern(42);
      });
      attempt("bad-regex", function () {
        return new URLPattern({ pathname: "/:id(\\d+" });
      });
      attempt("empty-name", function () {
        return new URLPattern({ pathname: "/:" });
      });
      attempt("dup-name", function () {
        return new URLPattern({ pathname: "/:id/:id" });
      });
      attempt("unbalanced-group", function () {
        return new URLPattern({ pathname: "/books{/:id" });
      });
      var u = new URLPattern({ pathname: "/books/:id" });
      out.push("exec-obj=" + JSON.stringify(
        u.exec({ pathname: "/books/9" }).pathname));
      out.push("exec-obj-rel=" +
        u.exec({ pathname: "books/9",
          baseURL: "https://e.com/x/" }));
      out.push("exec-rel-base=" +
        u.test("/books/1", "https://e.com"));
      return out.join("|");
    "##,
    ),
    (
        "compression-shape",
        r##"
      var out = [];
      ["CompressionStream","DecompressionStream"]
        .forEach(function (name) {
          var C = globalThis[name];
          var inst = new C("gzip");
          out.push(name + "=" + [typeof C, C.length,
            inst instanceof C,
            inst instanceof TransformStream,
            inst.readable instanceof ReadableStream,
            inst.writable instanceof WritableStream,
            Object.prototype.toString.call(inst),
            Object.keys(inst).join(",")].join("/"));
          try { new C("zip"); out.push(name + "-bad=ok"); }
          catch (e) {
            out.push(name + "-bad=" + e.name);
          }
          try { C("gzip"); out.push(name + "-no-new=ok"); }
          catch (e) {
            out.push(name + "-no-new=" + e.name);
          }
          try {
            Object.getOwnPropertyDescriptor(
              C.prototype, "readable").get.call({});
            out.push(name + "-brand=ok");
          } catch (e) {
            out.push(name + "-brand=" + e.name);
          }
        });
      class Sub extends CompressionStream {}
      var sub = new Sub("deflate");
      out.push("sub=" + [sub instanceof Sub,
        sub instanceof CompressionStream,
        sub.readable instanceof ReadableStream].join("/"));
      return out.join("|");
    "##,
    ),
    (
        "byob-shape",
        r##"
      var out = [];
      ["ReadableByteStreamController",
       "ReadableStreamBYOBReader",
       "ReadableStreamBYOBRequest"].forEach(function (name) {
        var C = globalThis[name];
        var protoNames = Object.getOwnPropertyNames(
          C.prototype).sort().join(",");
        var attempt;
        try { new C(); attempt = "ok"; }
        catch (e) { attempt = e.name + ":" + e.message; }
        out.push(name + "=" + [typeof C, C.length,
          C.prototype[Symbol.toStringTag], protoNames,
          attempt].join("/"));
      });
      try {
        new ReadableStreamBYOBReader(new ReadableStream());
        out.push("reader-nonbyte=ok");
      } catch (e) {
        out.push("reader-nonbyte=" + e.name);
      }
      try {
        new ReadableStream().getReader({ mode: "byob" });
        out.push("getreader-default=ok");
      } catch (e) {
        out.push("getreader-default=" + e.name + ":" +
          e.message);
      }
      try {
        new ReadableStream({ type: "weird" });
        out.push("bad-type=ok");
      } catch (e) { out.push("bad-type=" + e.name); }
      var rs = new ReadableStream({ type: "bytes" });
      out.push("byte=" + [rs instanceof ReadableStream,
        rs.locked,
        Object.prototype.toString.call(rs)].join("/"));
      var reader = rs.getReader({ mode: "byob" });
      out.push("locked=" + rs.locked + " reader=" +
        (reader instanceof ReadableStreamBYOBReader));
      reader.releaseLock();
      out.push("unlocked=" + rs.locked);
      return out.join("|");
    "##,
    ),
];

const ASYNC: &[(&str, &str)] = &[
    (
        "rejection-unhandled-prevented",
        r##"
      var log = [];
      globalThis.onunhandledrejection = function (e) {
        log.push("prop:" + e.type + ":" + e.reason + ":" +
          (e.promise instanceof Promise) + ":" +
          e.cancelable);
      };
      window.addEventListener("unhandledrejection",
        function (e) {
          log.push("listener:" + e.reason);
          e.preventDefault();
        });
      Promise.reject("nope");
      setTimeout(function () {
        out.push("log=" + log.join(","));
        globalThis.onunhandledrejection = null;
      }, 20);
    "##,
    ),
    (
        "rejection-unhandled-reported",
        r##"
      var log = [];
      globalThis.onunhandledrejection = function (e) {
        log.push("prop:" + e.reason.name + ":" + e.reason.message + ":dp=" + e.defaultPrevented + ":can=" + e.cancelable);
      };
      setTimeout(function () {
        Promise.reject(new Error("boom"));
      }, 5);
      setTimeout(function () {
        out.push("log=" + log.join(","));
        globalThis.onunhandledrejection = null;
      }, 30);
    "##,
    ),
    (
        "rejection-no-handler",
        r##"
      setTimeout(function () {
        Promise.reject("silent");
      }, 5);
      setTimeout(function () {
        out.push("settled");
      }, 30);
    "##,
    ),
    (
        "rejection-handled-late",
        r##"
      var log = [];
      globalThis.onunhandledrejection = function (e) {
        log.push("unhandled:" + e.reason);
        e.preventDefault();
      };
      globalThis.onrejectionhandled = function (e) {
        log.push("handled:" + e.type + ":" + e.reason);
      };
      var p = Promise.reject("late");
      setTimeout(function () {
        p.catch(function () { log.push("caught"); });
        setTimeout(function () {
          out.push("log=" + log.join(","));
          globalThis.onunhandledrejection = null;
          globalThis.onrejectionhandled = null;
        }, 20);
      }, 20);
    "##,
    ),
    (
        "rejection-handled-same-task",
        r##"
      var log = [];
      globalThis.onunhandledrejection = function (e) {
        log.push("unhandled");
      };
      globalThis.onrejectionhandled = function (e) {
        log.push("handled");
      };
      Promise.reject("x").catch(function () {
        log.push("caught");
      });
      setTimeout(function () {
        out.push("log=" + log.join(","));
        globalThis.onunhandledrejection = null;
        globalThis.onrejectionhandled = null;
      }, 20);
    "##,
    ),
    (
        "rejection-handled-microtask",
        r##"
      var log = [];
      globalThis.onunhandledrejection = function (e) {
        log.push("unhandled");
      };
      globalThis.onrejectionhandled = function (e) {
        log.push("handled");
      };
      var p = Promise.reject("y");
      queueMicrotask(function () {
        p.catch(function () { log.push("caught"); });
      });
      setTimeout(function () {
        out.push("log=" + log.join(","));
        globalThis.onunhandledrejection = null;
        globalThis.onrejectionhandled = null;
      }, 20);
    "##,
    ),
    (
        "compression-pipe-through",
        r##"
      var text = "pipe through wintertc ".repeat(20);
      var stream = new Blob([text]).stream()
        .pipeThrough(new CompressionStream("gzip"))
        .pipeThrough(new DecompressionStream("gzip"));
      new Response(stream).text().then(function (back) {
        out.push("pipe=" + (back === text));
      }).catch(function (e) {
        out.push("throw:" + e.name + ":" + e.message);
      });
    "##,
    ),
    (
        "compression-roundtrip",
        r##"
      function collect(stream) {
        var reader = stream.getReader();
        var chunks = [];
        function step() {
          return reader.read().then(function (r) {
            if (r.done) {
              var all = [];
              chunks.forEach(function (c) {
                for (var i = 0; i < c.length; i++) {
                  all.push(c[i]);
                }
              });
              return all;
            }
            chunks.push(r.value);
            return step();
          });
        }
        return step();
      }
      function through(stream, bytes) {
        var writer = stream.writable.getWriter();
        var mid = Math.floor(bytes.length / 2);
        writer.write(new Uint8Array(bytes.slice(0, mid)));
        writer.write(new Uint8Array(bytes.slice(mid)));
        writer.close();
        return collect(stream.readable);
      }
      var text = "hello hello hello world ".repeat(40);
      var data = Array.prototype.slice.call(
        new TextEncoder().encode(text));
      var formats = ["gzip", "deflate", "deflate-raw"];
      var chain = Promise.resolve();
      formats.forEach(function (format) {
        chain = chain.then(function () {
          return through(new CompressionStream(format), data)
            .then(function (compressed) {
              out.push(format + "-smaller=" +
                (compressed.length < data.length));
              return through(
                new DecompressionStream(format), compressed);
            })
            .then(function (back) {
              out.push(format + "-roundtrip=" +
                (back.length === data.length &&
                 back.every(function (b, i) {
                   return b === data[i];
                 })));
            });
        });
      });
      chain.then(function () {
        // Empty + all-byte-values payloads.
        return through(new CompressionStream("gzip"), [])
          .then(function (compressed) {
            return through(new DecompressionStream("gzip"),
              compressed);
          })
          .then(function (back) {
            out.push("empty=" + back.length);
            var all = [];
            for (var i = 0; i < 256; i++) all.push(i);
            return through(
              new CompressionStream("deflate-raw"), all)
              .then(function (compressed) {
                return through(
                  new DecompressionStream("deflate-raw"),
                  compressed);
              })
              .then(function (back2) {
                out.push("allbytes=" +
                  (back2.length === 256 &&
                   back2.every(function (b, i) {
                     return b === i;
                   })));
              });
          });
      }).catch(function (e) {
        out.push("chain-throw:" + e.name + ":" + e.message);
      });
    "##,
    ),
    (
        "compression-known-vectors",
        r##"
      // Node 24 zlib bytes for "WinterTC tail RT2 " x30.
      var vectors = {
        "gzip": [31,139,8,0,0,0,0,0,0,3,11,207,204,43,73,
          45,10,113,86,40,73,204,204,81,8,10,49,82,8,31,
          21,25,21,1,139,0,0,216,122,128,37,28,2,0,0],
        "deflate": [120,156,11,207,204,43,73,45,10,113,86,
          40,73,204,204,81,8,10,49,82,8,31,21,25,21,1,
          139,0,0,42,189,178,93],
        "deflate-raw": [11,207,204,43,73,45,10,113,86,40,
          73,204,204,81,8,10,49,82,8,31,21,25,21,1,139,
          0,0]
      };
      function collect(stream) {
        var reader = stream.getReader();
        var chunks = [];
        function step() {
          return reader.read().then(function (r) {
            if (r.done) {
              var all = [];
              chunks.forEach(function (c) {
                for (var i = 0; i < c.length; i++) {
                  all.push(c[i]);
                }
              });
              return all;
            }
            chunks.push(r.value);
            return step();
          });
        }
        return step();
      }
      var chain = Promise.resolve();
      Object.keys(vectors).forEach(function (format) {
        chain = chain.then(function () {
          var stream = new DecompressionStream(format);
          var writer = stream.writable.getWriter();
          writer.write(new Uint8Array(vectors[format]));
          writer.close();
          return collect(stream.readable).then(
            function (back) {
              var text = new TextDecoder().decode(
                new Uint8Array(back));
              out.push(format + "-vector=" +
                (text === "WinterTC tail RT2 ".repeat(30)));
            });
        });
      });
      chain.then(function () {
        var stream = new DecompressionStream("gzip");
        var writer = stream.writable.getWriter();
        writer.write(new Uint8Array([1, 2, 3]));
        var closed = writer.close().then(
          function () { return "close-ok"; },
          function (e) { return "close:" + e.name; });
        return collect(stream.readable).then(
          function () { out.push("garbage=read-ok"); },
          function (e) {
            out.push("garbage=" + e.name);
          }).then(function () { return closed; })
          .then(function (r) { out.push(r); });
      }).catch(function (e) {
        out.push("chain-throw:" + e.name + ":" + e.message);
      });
    "##,
    ),
    (
        "byob-read-queue",
        r##"
      var rs = new ReadableStream({
        type: "bytes",
        start: function (c) {
          out.push("ctrl=" + [
            c instanceof ReadableByteStreamController,
            c.byobRequest, c.desiredSize].join("/"));
          c.enqueue(new Uint8Array([1, 2, 3, 4, 5]));
          c.close();
        }
      });
      var reader = rs.getReader({ mode: "byob" });
      reader.read(new Uint8Array(2)).then(function (r) {
        out.push("read1=" + Array.from(r.value).join(",") +
          "/" + r.done);
        return reader.read(new Uint8Array(10));
      }).then(function (r) {
        out.push("read2=" + Array.from(r.value).join(",") +
          "/" + r.done);
        return reader.read(new Uint8Array(10));
      }).then(function (r) {
        out.push("read3=" + r.value.byteLength + "/" +
          r.done);
        return reader.closed;
      }).then(function () {
        out.push("closed=resolved");
      }).catch(function (e) {
        out.push("throw:" + e.name + ":" + e.message);
      });
    "##,
    ),
    (
        "byob-pull-respond",
        r##"
      var pulls = 0;
      var rs = new ReadableStream({
        type: "bytes",
        pull: function (c) {
          pulls++;
          var req = c.byobRequest;
          out.push("pull" + pulls + "=" + [
            req instanceof ReadableStreamBYOBRequest,
            req.view.byteLength].join("/"));
          if (pulls === 1) {
            req.view[0] = 9;
            req.view[1] = 8;
            req.respond(2);
          } else {
            req.respondWithNewView(new Uint8Array([7]));
            c.close();
          }
        }
      });
      var reader = rs.getReader({ mode: "byob" });
      reader.read(new Uint8Array(4)).then(function (r) {
        out.push("read1=" + Array.from(r.value).join(",") +
          "/" + r.done);
        return reader.read(new Uint8Array(4));
      }).then(function (r) {
        out.push("read2=" + Array.from(r.value).join(",") +
          "/" + r.done);
        return reader.read(new Uint8Array(4));
      }).then(function (r) {
        out.push("read3=" + r.value.byteLength + "/" +
          r.done);
      }).catch(function (e) {
        out.push("throw:" + e.name + ":" + e.message);
      });
    "##,
    ),
    (
        "byob-enqueue-fill-waiter",
        r##"
      var ctrl = null;
      var rs = new ReadableStream({
        type: "bytes",
        pull: function (c) { ctrl = c; }
      });
      var reader = rs.getReader({ mode: "byob" });
      var pending = reader.read(new Uint8Array(3));
      setTimeout(function () {
        ctrl.enqueue(new Uint8Array([5, 6, 7, 8]));
        pending.then(function (r) {
          out.push("filled=" +
            Array.from(r.value).join(",") + "/" + r.done);
          return reader.read(new Uint8Array(3));
        }).then(function (r) {
          out.push("leftover=" +
            Array.from(r.value).join(",") + "/" + r.done);
          ctrl.close();
          return reader.read(new Uint8Array(3));
        }).then(function (r) {
          out.push("done=" + r.value.byteLength + "/" +
            r.done);
        });
      }, 10);
    "##,
    ),
    (
        "byob-default-reader-cancel",
        r##"
      var cancelled = null;
      var rs = new ReadableStream({
        type: "bytes",
        start: function (c) {
          c.enqueue(new Uint8Array([1, 2]));
          c.enqueue(new Uint8Array([3]));
        },
        cancel: function (reason) { cancelled = reason; }
      });
      var reader = rs.getReader();
      out.push("reader=" + [
        reader instanceof ReadableStreamDefaultReader,
        rs.locked].join("/"));
      reader.read().then(function (r) {
        out.push("read1=" + Array.from(r.value).join(","));
        return reader.read();
      }).then(function (r) {
        out.push("read2=" + Array.from(r.value).join(","));
        reader.releaseLock();
        out.push("unlocked=" + rs.locked);
        return rs.cancel("bye");
      }).then(function () {
        out.push("cancelled=" + cancelled);
      }).catch(function (e) {
        out.push("throw:" + e.name + ":" + e.message);
      });
    "##,
    ),
    (
        "onerror-timer-throw-suppressed",
        r##"
      window.onerror = function (msg) {
        out.push("onerror:" + (msg.indexOf("timer-boom") >= 0));
        return true;
      };
      setTimeout(function () {
        throw new Error("timer-boom");
      }, 5);
      setTimeout(function () {
        out.push("after");
        window.onerror = null;
      }, 20);
    "##,
    ),
    (
        "onerror-timer-throw-reported",
        r##"
      window.onerror = function (msg) {
        out.push("onerror:" + (msg.indexOf("timer-boom") >= 0));
        return false;
      };
      setTimeout(function () {
        throw new Error("timer-boom");
      }, 5);
      setTimeout(function () {
        out.push("after");
        window.onerror = null;
      }, 20);
    "##,
    ),
];

#[test]
fn wintertc_sync_differential() {
    let (_guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, SYNC, 0);
    report("sync", SYNC.len(), &mismatches);
}

#[test]
fn wintertc_async_differential() {
    let (_guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, ASYNC, 1);
    report("async", ASYNC.len(), &mismatches);
}

/// Error-count pins: differential equality alone would also
/// pass if both engines silently dropped the report.
#[test]
fn wintertc_error_count_pins() {
    let (_guard, mut realm) = realm();
    let by_name = |name: &str| {
        ASYNC
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, s)| *s)
            .expect("script exists")
    };
    for (name, errors) in [
        ("rejection-unhandled-prevented", 0),
        ("rejection-unhandled-reported", 1),
        ("rejection-no-handler", 1),
        ("rejection-handled-same-task", 0),
        ("rejection-handled-microtask", 0),
        ("onerror-timer-throw-suppressed", 0),
        ("onerror-timer-throw-reported", 1),
    ] {
        let script = by_name(name);
        let quick = diff_async_quick(script);
        let tok = diff_async_tok(&mut realm, script);
        assert!(
            quick.contains(&format!("errors={errors}|")),
            "{name} quick errors pin: {quick}"
        );
        assert!(
            tok.contains(&format!("errors={errors}|")),
            "{name} tok errors pin: {tok}"
        );
    }
}

fn ensure_tok_worker_exe() {
    if std::env::var_os("PLUTO_TOK_WORKER_EXE").is_some() {
        return;
    }
    let exe = std::env::current_exe().expect("current exe");
    let mut dir = exe.parent().expect("exe dir");
    let worker_exe = loop {
        let candidate = dir.join("examples").join("tok_worker_host");
        if candidate.exists() {
            break candidate;
        }
        match dir.parent() {
            Some(parent) => dir = parent,
            None => break candidate,
        }
    };
    assert!(
        worker_exe.exists(),
        "tok_worker_host example not built at {}; run: \
         cargo build -p pluto-js --features tok-js \
         --example tok_worker_host",
        worker_exe.display()
    );
    unsafe { std::env::set_var("PLUTO_TOK_WORKER_EXE", &worker_exe) };
}

/// Worker realm: the family installs in QuickJS worker
/// realms via api178.rs and re-applies over the tok worker
/// overlay (__plutoWintertcApply).
#[test]
fn wintertc_worker_realm_differential() {
    ensure_tok_worker_exe();
    let (_guard, mut realm) = realm();
    let worker_src = r#"
      onmessage = function () {
        var out = [];
        out.push("URLPattern=" + typeof URLPattern + "/" +
          new URLPattern({ pathname: "/b/:id" })
            .test("https://e.com/b/1"));
        out.push("CompressionStream=" +
          typeof CompressionStream);
        out.push("BYOB=" + typeof ReadableStreamBYOBReader);
        out.push("handlers=" + [
          "onunhandledrejection" in globalThis,
          globalThis.onunhandledrejection,
          "onrejectionhandled" in globalThis,
          typeof reportError].join("/"));
        var de = new DOMException("m", "AbortError");
        out.push("de=" + (de instanceof Error) + "/" +
          de.code);
        globalThis.onunhandledrejection = function (e) {
          out.push("unhandled:" + e.reason);
          e.preventDefault();
          postMessage(out.join("|"));
        };
        Promise.reject("worker-nope");
      };
    "#;
    let page_script = format!(
        "globalThis.__out = []; \
         var w = new Worker('data:text/javascript,' + \
           encodeURIComponent({worker_src:?})); \
         globalThis.__w = w; \
         w.onmessage = function (e) {{ \
           __out.push(String(e.data)); w.terminate(); }}; \
         w.onerror = function (e) {{ \
           __out.push('error:' + e.message); }}; \
         w.postMessage('go');"
    );
    let deadline = std::time::Duration::from_secs(25);

    let mut tab = TabJs::new(&RealmConfig::default()).expect("quickjs tab");
    tab.set_dom_host(Box::new(diff_host()));
    tab.set_fetch_backend(std::sync::Arc::new(OriginBackend));
    tab.eval_script(&page_script, "wintertc-worker.js")
        .expect("quick worker script");
    let start = std::time::Instant::now();
    let quick = loop {
        let _ = tab.run_turn();
        let value = tab
            .eval_value("__out.length")
            .unwrap_or(JsValue::Number(0.0));
        if value == JsValue::Number(1.0) {
            break tab
                .eval_value("__out.join('|')")
                .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
        }
        assert!(
            start.elapsed() < deadline,
            "quick worker wintertc timed out"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    };

    tok_setup(&mut realm);
    realm.set_virtual_clock(false);
    let _ = realm.eval(EvalKind::Classic, &page_script, "wintertc-worker.js");
    let start = std::time::Instant::now();
    let tok = loop {
        let _ = realm.run_turn();
        let value = realm
            .eval_expr("__out.length")
            .unwrap_or(JsValue::Number(0.0));
        if value == JsValue::Number(1.0) {
            break realm
                .eval_expr("__out.join('|')")
                .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
        }
        assert!(start.elapsed() < deadline, "tok worker wintertc timed out");
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    tok_teardown(&mut realm);
    eprintln!("wintertc worker: quick={quick:?} tok={tok:?}");
    assert_eq!(quick, tok, "worker realm wintertc mismatch");
    let text = format!("{quick:?}");
    assert!(text.contains("unhandled:worker-nope"), "{text}");
}
