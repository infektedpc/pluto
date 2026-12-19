//! WebAssembly round RT3 differential tests (Erin
//! 2026-12-18 Node/Deno/Bun/React/WinterTC programme):
//! the last ECMA-429 block. QuickJS has no native
//! WebAssembly (checked in the rquickjs-sys QuickJS
//! sources: no implementation, docs mentions only), so
//! one shared JS family (src/bindings/wasm_family.js,
//! byte-identical to tok-js/runtime/wasm_family.js in the
//! CLI prelude) installs in both engines: QuickJS via
//! api178.rs every realm, tok-js as prelude part 18.
//! Scripts below are byte-identical in both engines and
//! must produce identical observables; the same modules
//! run under Node/Bun in tok-js tests/runtime/wasm_*.mjs.
//! See tok-js docs/RUNTIME-COMPAT.md RT3.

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
    scripts: &[(String, String)],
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
        eprintln!("wasm {label}: {total}/{total} identical");
        return;
    }
    let mut msg = format!("{} {label} mismatches of {total}:", mismatches.len());
    for (name, quick, tok) in mismatches {
        msg.push_str(&format!("\n--- {name}\nquick: {quick}\ntok:   {tok}"));
    }
    panic!("{msg}");
}

/// Tiny hand assembler shared by the scripts (LEB128 +
/// sections), mirroring tok-js tests/runtime/
/// _wasm_helper.mjs. Prepended to every script.
const BUILDER: &str = r##"
  var WA = WebAssembly;
  function uleb(n){var v=BigInt(n),o=[];do{var b=Number(v&127n);v>>=7n;
    if(v!==0n)b|=128;o.push(b);}while(v!==0n);return o;}
  function sleb(n){var v=BigInt(n),o=[];for(;;){var b=Number(v&127n);
    v>>=7n;var s=b&64;if((v===0n&&!s)||(v===-1n&&s)){o.push(b);return o;}
    o.push(b|128);}}
  function vec(items){var o=uleb(items.length);
    items.forEach(function(x){o=o.concat(Array.isArray(x)?x:[x]);});
    return o;}
  function section(id,p){return [id].concat(uleb(p.length),p);}
  function wname(s){var b=[];for(var i=0;i<s.length;i++)
    b.push(s.charCodeAt(i));return uleb(b.length).concat(b);}
  var I32=127,I64=126,F32=125,F64=124,FUNCREF=112,EXTERNREF=111;
  function funcType(p,r){return [96].concat(vec(p),vec(r));}
  function limits(a,b){return b===undefined?[0].concat(uleb(a))
    :[1].concat(uleb(a),uleb(b));}
  function ic(n){return [65].concat(sleb(n));}
  function i64c(n){return [66].concat(sleb(n));}
  function body(locals,bytes){var p=vec(locals).concat(bytes,[11]);
    return uleb(p.length).concat(p);}
  function mod(parts){var o=[0,97,115,109,1,0,0,0];
    var order=[[1,"types"],[2,"imports"],[3,"funcs"],[4,"tables"],
      [5,"memories"],[13,"tags"],[6,"globals"],[7,"exports"],
      [8,"start"],[9,"elems"],[12,"datacount"],[10,"code"],
      [11,"datas"]];
    order.forEach(function(pair){var id=pair[0],k=pair[1];
      if(parts[k]===undefined)return;
      if(k==="start"||k==="datacount")
        o=o.concat(section(id,uleb(parts[k])));
      else o=o.concat(section(id,vec(parts[k])));});
    if(parts.custom)parts.custom.forEach(function(c){
      o=o.concat(c);});
    return new Uint8Array(o);}
  function exp(n,kind,i){return wname(n).concat([kind],uleb(i));}
  function imp(m,n,kb){return wname(m).concat(wname(n),kb);}
  function inst(bytes,imports){
    return new WA.Instance(new WA.Module(bytes),imports);}
  function fmt(v){if(typeof v==="bigint")return v.toString()+"n";
    if(typeof v==="number"){if(v!==v)return "NaN";
      if(v===0&&1/v<0)return "-0";return String(v);}
    return String(v);}
"##;

fn with_builder(scripts: &[(&str, &str)]) -> Vec<(String, String)> {
    scripts
        .iter()
        .map(|(n, s)| (n.to_string(), format!("{BUILDER}\n{s}")))
        .collect()
}

const SYNC: &[(&str, &str)] = &[
    (
        "wasm-presence-shape",
        r##"
      var out = [];
      function T(label, fn) {
        try { out.push(label + ":" + fmt(fn())); }
        catch (e) { out.push(label + ":throw:" + (e && e.name)); }
      }
      ["compile","compileStreaming","instantiate",
       "instantiateStreaming","validate"].forEach(function (n) {
        T("fn-" + n, function () {
          return typeof WA[n] + "/" + WA[n].length; });
      });
      ["Module","Instance","Memory","Table","Global","Tag",
       "Exception","CompileError","LinkError",
       "RuntimeError"].forEach(function (n) {
        T("ctor-" + n, function () {
          return typeof WA[n] + "/" + WA[n].name + "/" +
            WA[n].length; });
      });
      T("jstag", function () {
        return (WA.JSTag instanceof WA.Tag) + "/" +
          Object.prototype.toString.call(WA.JSTag); });
      T("wa-tag", function () {
        return Object.prototype.toString.call(WA); });
      var addBytes = mod({
        types: [funcType([I32, I32], [I32])],
        funcs: [[0]],
        exports: [exp("add", 0, 0)],
        code: [body([], [0x20, 0, 0x20, 1, 0x6a])]
      });
      T("validate", function () { return WA.validate(addBytes); });
      T("validate-bad", function () {
        return WA.validate(new Uint8Array([1, 2, 3])); });
      var m = new WA.Module(addBytes);
      T("module", function () {
        return Object.prototype.toString.call(m) + "/" +
          JSON.stringify(WA.Module.exports(m)) + "/" +
          JSON.stringify(WA.Module.imports(m)); });
      var i = new WA.Instance(m);
      T("add", function () {
        return i.exports.add(2, 3) + "/" +
          i.exports.add.name + "/" + i.exports.add.length +
          "/" + Object.isFrozen(i.exports); });
      var mem = new WA.Memory({ initial: 1, maximum: 2 });
      T("mem", function () {
        var old = mem.buffer;
        var r = mem.grow(1);
        return r + "/" + mem.buffer.byteLength + "/" +
          old.byteLength; });
      T("mem-grow-past", function () { return mem.grow(5); });
      var tab = new WA.Table(
        { initial: 2, maximum: 4, element: "anyfunc" });
      tab.set(0, i.exports.add);
      T("tab", function () {
        return tab.length + "/" + tab.get(0)(4, 5) + "/" +
          tab.get(1); });
      T("tab-set-jsfn", function () {
        return tab.set(1, function () {}); });
      var g = new WA.Global({ value: "i64", mutable: true }, 7n);
      g.value = 8n;
      T("glob", function () { return g.value; });
      var tag = new WA.Tag({ parameters: ["i32", "externref"] });
      var exc = new WA.Exception(tag, [5, "hi"]);
      T("exc", function () {
        return exc.is(tag) + "/" + exc.getArg(tag, 0) + "/" +
          exc.getArg(tag, 1) + "/" + typeof exc.stack; });
      return out.join("|");
    "##,
    ),
    (
        "wasm-arith-control",
        r##"
      var out = [];
      function T(label, fn) {
        try { out.push(label + ":" + fmt(fn())); }
        catch (e) { out.push(label + ":throw:" + (e && e.name)); }
      }
      // fib + sum loop + i64 + f64 + div traps + multi-value
      var i = inst(mod({
        types: [funcType([I32], [I32]),
                funcType([I64, I64], [I64]),
                funcType([F64, F64], [F64]),
                funcType([I32, I32], [I32, I32])],
        funcs: [[0], [0], [1], [2], [0], [3]],
        exports: [exp("fib", 0, 0), exp("sum", 0, 1),
                  exp("mul64", 0, 2), exp("div64", 0, 3),
                  exp("div32", 0, 4), exp("swap", 0, 5)],
        code: [
          body([], [0x20, 0].concat(ic(2), [0x48, 0x04, I32,
            0x20, 0, 0x05, 0x20, 0], ic(1),
            [0x6b, 0x10, 0, 0x20, 0], ic(2),
            [0x6b, 0x10, 0, 0x6a, 0x0b])),
          body([[1, I32]], [0x02, 0x40, 0x03, 0x40,
            0x20, 0, 0x45, 0x0d, 1,
            0x20, 1, 0x20, 0, 0x6a, 0x21, 1,
            0x20, 0].concat(ic(1), [0x6b, 0x21, 0, 0x0c, 0,
            0x0b, 0x0b, 0x20, 1])),
          body([], [0x20, 0, 0x20, 1, 0x7e]),
          body([], [0x20, 0, 0x20, 1, 0xa3]),
          body([], [0x20, 0].concat(ic(0), [0x6d])),
          body([], [0x20, 1, 0x20, 0])
        ]
      }));
      T("fib", function () { return i.exports.fib(20); });
      T("sum", function () { return i.exports.sum(1000); });
      T("mul64", function () {
        return i.exports.mul64(1n << 62n, 4n); });
      T("div64", function () {
        return Math.round(i.exports.div64(1, 3) * 1e6); });
      T("div32-trap", function () { return i.exports.div32(5); });
      T("swap", function () {
        return i.exports.swap(3, 4).join(","); });
      return out.join("|");
    "##,
    ),
    (
        "wasm-memory-bulk",
        r##"
      var out = [];
      function T(label, fn) {
        try { out.push(label + ":" + fmt(fn())); }
        catch (e) { out.push(label + ":throw:" + (e && e.name)); }
      }
      var bytes = mod({
        types: [funcType([], []), funcType([I32], [I32]),
                funcType([], [I32])],
        funcs: [[0], [1], [2]],
        memories: [limits(1, 2)],
        globals: [[I32, 1].concat(ic(7), [0x0b])],
        exports: [exp("mem", 2, 0), exp("g", 3, 0),
                  exp("run", 0, 0), exp("load8", 0, 1),
                  exp("size", 0, 2)],
        datacount: 2,
        code: [
          // memory.init 1 (passive "XYZ") dest=10; fill 20..24 'A'
          body([], ic(10).concat(ic(0), ic(3),
            [0xfc, 8, 1, 0], ic(20), ic(65), ic(4),
            [0xfc, 11, 0])),
          body([], [0x20, 0, 0x2d, 0x00, 0x00]),
          body([], [0x3f, 0x00])
        ],
        datas: [
          [0x00].concat(ic(16), [0x0b],
            vec([104, 101, 108, 108, 111])),
          [0x01].concat(vec([88, 89, 90]))
        ],
        custom: [section(0, wname("mysection").concat([1, 2, 3]))]
      });
      var i = inst(bytes);
      var u8 = function () {
        return new Uint8Array(i.exports.mem.buffer); };
      T("data", function () {
        return String.fromCharCode.apply(null,
          Array.prototype.slice.call(u8(), 16, 21)); });
      i.exports.run();
      T("init-fill", function () {
        return String.fromCharCode.apply(null,
          Array.prototype.slice.call(u8(), 10, 13)) + "/" +
          String.fromCharCode.apply(null,
            Array.prototype.slice.call(u8(), 20, 24)); });
      T("load8", function () { return i.exports.load8(16); });
      T("oob", function () { return i.exports.load8(65536); });
      T("size-grow", function () {
        var r = i.exports.mem.grow(1);
        return r + "/" + i.exports.size(); });
      T("global", function () {
        i.exports.g.value = 99;
        return i.exports.g.value; });
      T("custom", function () {
        var secs = WA.Module.customSections(
          new WA.Module(bytes), "mysection");
        return secs.length + "/" +
          Array.prototype.join.call(
            new Uint8Array(secs[0]), ","); });
      return out.join("|");
    "##,
    ),
    (
        "wasm-exceptions-tailcall",
        r##"
      var out = [];
      function T(label, fn) {
        try { out.push(label + ":" + fmt(fn())); }
        catch (e) { out.push(label + ":throw:" + (e && e.name)); }
      }
      var i = inst(mod({
        types: [funcType([I32], []), funcType([I32], [I32]),
                funcType([], [I32]),
                funcType([I32, I32], [I32])],
        funcs: [[0], [1], [2], [3]],
        tags: [[0x00, 0]],
        exports: [exp("tag", 4, 0), exp("throwIt", 0, 0),
                  exp("catchIt", 0, 1), exp("trap", 0, 2),
                  exp("count", 0, 3)],
        code: [
          body([], [0x20, 0, 0x08, 0]),
          body([], [0x02, I32,
            0x1f, 0x40].concat(vec([[0x00, 0x00, 0x00]]),
            [0x20, 0, 0x10, 0, 0x0b], ic(-1), [0x0b])),
          body([], [0x02, 0x40,
            0x1f, 0x40].concat(vec([[0x02, 0x00]]),
            [0x00, 0x0b], ic(-3), [0x0f, 0x0b], ic(66))),
          body([], [0x20, 1, 0x45, 0x04, I32, 0x20, 0, 0x05,
            0x20, 0].concat(ic(1), [0x6a, 0x20, 1], ic(1),
            [0x6b, 0x12, 3, 0x0b]))
        ]
      }));
      T("catchIt", function () { return i.exports.catchIt(42); });
      T("trap-not-caught", function () {
        return i.exports.trap(); });
      T("throw-js", function () {
        try { i.exports.throwIt(9); return "no-throw"; }
        catch (e) {
          return (e instanceof WA.Exception) + "/" +
            e.getArg(i.exports.tag, 0);
        } });
      T("return_call", function () {
        return i.exports.count(0, 50000); });
      // JSTag: imported JS function throws, wasm catches.
      var marker = { id: 7 };
      var j = inst(mod({
        types: [funcType([EXTERNREF], []), funcType([], []),
                funcType([], [EXTERNREF])],
        imports: [imp("e", "tag", [0x04, 0x00, 0]),
                  imp("e", "boom", [0x00, 1])],
        funcs: [[2]],
        exports: [exp("run", 0, 1)],
        code: [body([], [0x02, EXTERNREF,
          0x1f, 0x40].concat(vec([[0x00, 0x00, 0x00]]),
          [0x10, 0, 0x0b, 0xd0, EXTERNREF, 0x0b]))]
      }), { e: { tag: WA.JSTag,
                 boom: function () { throw marker; } } });
      T("jstag-payload", function () {
        return j.exports.run() === marker; });
      return out.join("|");
    "##,
    ),
    (
        "wasm-validate-link",
        r##"
      var out = [];
      function bad(label, bytes) {
        var v, c;
        try { v = WA.validate(bytes); } catch (e) { v = e.name; }
        try { new WA.Module(bytes); c = "ok"; }
        catch (e) { c = e.name; }
        out.push(label + ":" + v + "/" + c);
      }
      bad("empty", new Uint8Array([]));
      bad("bad-version",
        new Uint8Array([0, 97, 115, 109, 2, 0, 0, 0]));
      bad("body-type-mismatch", mod({
        types: [funcType([], [])], funcs: [[0]],
        code: [body([], [0x44, 0, 0, 0, 0, 0, 0, 0xf0, 0x3f,
                         0x6a])]
      }));
      bad("unknown-local", mod({
        types: [funcType([], [I32])], funcs: [[0]],
        code: [body([], [0x20, 5])]
      }));
      bad("duplicate-export", mod({
        types: [funcType([], [])], funcs: [[0]],
        exports: [exp("a", 0, 0), exp("a", 0, 0)],
        code: [body([], [])]
      }));
      bad("align-too-big", mod({
        types: [funcType([], [I32])], funcs: [[0]],
        memories: [limits(1)],
        code: [body([], ic(0).concat([0x28, 0x03, 0x00]))]
      }));
      out.push("empty-module:" + WA.validate(mod({})));
      try {
        inst(mod({
          imports: [imp("e", "g", [0x03, I32, 0x00])]
        }), { e: { g: new WA.Global(
          { value: "i32", mutable: true }, 1) } });
        out.push("link:ok");
      } catch (e) { out.push("link:throw:" + e.name); }
      return out.join("|");
    "##,
    ),
    (
        // tok-wasm: in tok-js these run as native code from
        // the Tok translator; in QuickJS the same family
        // interprets. Observables (incl. trap messages and
        // a silent page console) must be identical.
        "tok-wasm-native",
        r##"
      var out = [];
      function T(label, fn) {
        try { out.push(label + ":" + fmt(fn())); }
        catch (e) {
          out.push(label + ":throw:" + e.name + ":" +
            e.message);
        }
      }
      // Imports + reentrant mutation of imported memory /
      // global; multi-arg distinct values both ways.
      var mem = new WA.Memory({ initial: 1 });
      var g = new WA.Global({ value: "i32", mutable: true }, 10);
      var seen = "";
      var bytesA = mod({
        types: [funcType([I32, I32, I32, I32], [I32]),
                funcType([I32], [I32]), funcType([], [I32])],
        imports: [imp("env", "f", [0x00, 0x00]),
                  imp("env", "mem", [0x02].concat(limits(1))),
                  imp("env", "g", [0x03, I32, 0x01])],
        funcs: [[0], [1], [1], [2]],
        exports: [exp("run", 0, 2), exp("runImp", 0, 3),
                  exp("getG", 0, 4)],
        code: [
          body([], [0x20, 0].concat(ic(1000000),
            [0x6c, 0x20, 1], ic(10000),
            [0x6c, 0x6a, 0x20, 2], ic(100),
            [0x6c, 0x6a, 0x20, 3, 0x6a])),
          body([], ic(10).concat(ic(20), ic(30), ic(40),
            [0x10, 0x01])),
          body([], ic(10).concat(ic(20), ic(30), ic(40),
            [0x10, 0x00])),
          body([], [0x23, 0x00])
        ]
      });
      var instA = inst(bytesA, { env: {
        f: function (a, b, c, d) {
          seen = new Uint8Array(mem.buffer)[0] + "/" + g.value;
          new Uint8Array(mem.buffer)[0] = 99;
          g.value = 1000;
          return a * 1000000 + b * 10000 + c * 100 + d;
        },
        mem: mem, g: g
      } });
      T("defined4", function () { return instA.exports.run(); });
      T("import4", function () {
        return instA.exports.runImp(); });
      out.push("seen:" + seen);
      T("getG", function () { return instA.exports.getG(); });
      out.push("mem0:" + new Uint8Array(mem.buffer)[0]);
      // Tables + call_indirect: own, foreign, null,
      // mismatch, grow/fill visibility from JS.
      var bytesC = mod({
        types: [funcType([I32], [I32]), funcType([I64], [I64]),
                funcType([I32, I32], [I32]),
                funcType([], [I32]), funcType([I32], []),
                funcType([I32], [I32])],
        funcs: [[0], [0], [2], [3], [0], [4]],
        tables: [[FUNCREF].concat(limits(4, 10))],
        exports: [exp("callIt", 0, 2), exp("tsize", 0, 3),
                  exp("tgrow", 0, 4), exp("tfillNull", 0, 5),
                  exp("tab", 1, 0)],
        elems: [[0x00].concat(ic(0), [0x0b], vec([[0], [1]]))],
        code: [
          body([], [0x20, 0].concat(ic(2), [0x6c])),
          body([], [0x20, 0].concat(ic(1), [0x6a])),
          body([], [0x20, 1, 0x20, 0, 0x11, 0x00, 0x00]),
          body([], [0xfc, 0x10, 0x00]),
          body([], [0xd0, 0x70, 0x20, 0, 0xfc, 0x0f, 0x00]),
          body([], [0x20, 0, 0xd0, 0x70].concat(ic(1),
            [0xfc, 0x11, 0x00]))
        ]
      });
      var instC = inst(bytesC, {});
      var tab = instC.exports.tab;
      T("call0", function () {
        return instC.exports.callIt(0, 21); });
      T("callNull", function () {
        return instC.exports.callIt(2, 21); });
      T("callOob", function () {
        return instC.exports.callIt(9, 21); });
      var foreign = inst(mod({
        types: [funcType([I32], [I32]),
                funcType([I64], [I64])],
        funcs: [[0], [1]],
        exports: [exp("plus100", 0, 0), exp("id64", 0, 1)],
        code: [body([], [0x20, 0].concat(ic(100), [0x6a])),
               body([], [0x20, 0])]
      }), {});
      tab.set(2, foreign.exports.plus100);
      T("callForeign", function () {
        return instC.exports.callIt(2, 1); });
      tab.set(3, foreign.exports.id64);
      T("callMismatch", function () {
        return instC.exports.callIt(3, 1); });
      T("tgrow", function () { return instC.exports.tgrow(3); });
      T("tsize", function () { return instC.exports.tsize(); });
      out.push("tabLen:" + tab.length);
      instC.exports.tfillNull(0);
      T("callAfterFillNull", function () {
        return instC.exports.callIt(0, 21); });
      out.push("tabGet0:" + tab.get(0));
      // Exported memory sync both ways + grow detach.
      var bytesD = mod({
        types: [funcType([I32], [I32]),
                funcType([I32, I32], [])],
        funcs: [[0], [0], [1], [0]],
        memories: [limits(1, 4)],
        exports: [exp("grow", 0, 0), exp("size", 0, 1),
                  exp("store8", 0, 2), exp("load8", 0, 3),
                  exp("mem", 2, 0)],
        code: [
          body([], [0x20, 0, 0x40, 0x00]),
          body([], [0x3f, 0x00]),
          body([], [0x20, 0, 0x20, 1, 0x3a, 0x00, 0x00]),
          body([], [0x20, 0, 0x2c, 0x00, 0x00])
        ]
      });
      var instD = inst(bytesD, {});
      var oldBuf = instD.exports.mem.buffer;
      T("grow", function () { return instD.exports.grow(1); });
      out.push("oldDetached:" + oldBuf.byteLength);
      T("growTooFar", function () {
        return instD.exports.grow(99); });
      new Uint8Array(instD.exports.mem.buffer)[0] = 65;
      T("loadJsWritten", function () {
        return instD.exports.load8(0); });
      instD.exports.store8(1, 66);
      out.push("jsSeesNative:" +
        new Uint8Array(instD.exports.mem.buffer)[1]);
      // Traps: exact messages native vs interpreter.
      var bytesE = mod({
        types: [funcType([I32, I32], [I32]),
                funcType([], []),
                funcType([F64], [I64])],
        funcs: [[0], [1], [2]],
        exports: [exp("div", 0, 0), exp("unreach", 0, 1),
                  exp("truncSatU64", 0, 2)],
        code: [
          body([], [0x20, 0, 0x20, 1, 0x6d]),
          body([], [0x00]),
          body([], [0x20, 0, 0xfc, 0x07])
        ]
      });
      var instE = inst(bytesE, {});
      T("divZero", function () { return instE.exports.div(7, 0); });
      T("divOverflow", function () {
        return instE.exports.div(-2147483648, -1); });
      T("unreach", function () {
        return instE.exports.unreach(); });
      T("truncSatU64Huge", function () {
        return instE.exports.truncSatU64(1e30); });
      return out.join("|");
    "##,
    ),
    (
        // memory.grow to 1/4/16 MiB: trapped the tok path
        // at ~1 MiB before native-backed ArrayBuffers
        // (JS byte array = one packed double per byte, dv
        // pool ceiling). QuickJS interpreter vs tok-wasm
        // JIT must agree, incl. JS-side grow + detach.
        "wasm-large-memory",
        r##"
      var out = [];
      function T(label, fn) {
        try { out.push(label + ":" + fmt(fn())); }
        catch (e) { out.push(label + ":throw:" + (e && e.name)); }
      }
      var bytes = mod({
        types: [funcType([I32], [I32]), funcType([], [I32]),
                funcType([I32, I32], [])],
        funcs: [[0], [1], [2], [0]],
        memories: [limits(1)],
        exports: [exp("grow", 0, 0), exp("size", 0, 1),
                  exp("store8", 0, 2), exp("load8", 0, 3),
                  exp("mem", 2, 0)],
        code: [
          body([], [0x20, 0, 0x40, 0x00]),
          body([], [0x3f, 0x00]),
          body([], [0x20, 0, 0x20, 1, 0x3a, 0x00, 0x00]),
          body([], [0x20, 0, 0x2c, 0x00, 0x00])
        ]
      });
      var i = inst(bytes, {});
      var oldBuf = i.exports.mem.buffer;
      T("grow1MiB", function () { return i.exports.grow(15); });
      out.push("oldDetached:" + oldBuf.byteLength);
      i.exports.store8(1048575, 65);
      T("load1MiB", function () {
        return i.exports.load8(1048575); });
      T("grow4MiB", function () { return i.exports.grow(48); });
      i.exports.store8(4194303, 66);
      T("load4MiB", function () {
        return i.exports.load8(4194303); });
      T("grow16MiB", function () {
        return i.exports.grow(192); });
      T("size16MiB", function () { return i.exports.size(); });
      i.exports.store8(16777215, 67);
      T("load16MiB", function () {
        return i.exports.load8(16777215); });
      out.push("jsSees16MiB:" +
        new Uint8Array(i.exports.mem.buffer)[16777215]);
      new Uint8Array(i.exports.mem.buffer)[16777214] = 68;
      T("loadJsWritten", function () {
        return i.exports.load8(16777214); });
      T("oob16MiB", function () {
        return i.exports.load8(16777216); });
      T("jsGrow", function () {
        return i.exports.mem.grow(16); });
      i.exports.store8(272 * 65536 - 1, 69);
      T("loadAfterJsGrow", function () {
        return i.exports.load8(272 * 65536 - 1); });
      var buf = new ArrayBuffer(16777216);
      var u8 = new Uint8Array(buf);
      u8[16777215] = 2;
      out.push("buf16MiB:" + buf.byteLength + "/" +
        u8[16777215]);
      var dv = new DataView(buf);
      dv.setUint32(16777212, 0xdeadbeef, true);
      out.push("dv:" +
        dv.getUint32(16777212, true).toString(16));
      return out.join("|");
    "##,
    ),
];

const ASYNC: &[(&str, &str)] = &[
    (
        "wasm-async-compile-instantiate",
        r##"
      var addBytes = mod({
        types: [funcType([I32, I32], [I32])],
        funcs: [[0]],
        exports: [exp("add", 0, 0)],
        code: [body([], [0x20, 0, 0x20, 1, 0x6a])]
      });
      WA.compile(addBytes).then(function (m) {
        out.push("compile:" + (m instanceof WA.Module));
        return WA.instantiate(m);
      }).then(function (i) {
        out.push("instantiate-module:" + i.exports.add(2, 3));
        return WA.instantiate(addBytes);
      }).then(function (r) {
        out.push("instantiate-bytes:" +
          Object.keys(r).sort().join(",") + "/" +
          r.instance.exports.add(10, 20));
        return WA.compile(new Uint8Array([1]));
      }).then(function () {
        out.push("compile-bad:ok");
      }, function (e) {
        out.push("compile-bad:throw:" + e.name);
      });
    "##,
    ),
    (
        "wasm-async-streaming",
        r##"
      var addBytes = mod({
        types: [funcType([I32, I32], [I32])],
        funcs: [[0]],
        exports: [exp("add", 0, 0)],
        code: [body([], [0x20, 0, 0x20, 1, 0x6a])]
      });
      WA.compileStreaming(new Response(addBytes, {
        headers: { "content-type": "application/wasm" }
      })).then(function (m) {
        out.push("compileStreaming:" + (m instanceof WA.Module));
        return WA.instantiateStreaming(new Response(addBytes, {
          headers: { "content-type": "application/wasm" }
        }));
      }).then(function (r) {
        out.push("instantiateStreaming:" +
          r.instance.exports.add(1, 2));
        return WA.compileStreaming(new Response(addBytes, {
          headers: { "content-type": "text/plain" }
        }));
      }).then(function () {
        out.push("streaming-ct:ok");
      }, function (e) {
        out.push("streaming-ct:throw:" + e.name);
      });
    "##,
    ),
];

#[test]
fn wasm_sync_differential() {
    let (_guard, mut realm) = realm();
    let scripts = with_builder(SYNC);
    let mismatches = run_differential(&mut realm, &scripts, 0);
    report("sync", scripts.len(), &mismatches);
}

#[test]
fn wasm_async_differential() {
    let (_guard, mut realm) = realm();
    let scripts = with_builder(ASYNC);
    let mismatches = run_differential(&mut realm, &scripts, 1);
    report("async", scripts.len(), &mismatches);
}
