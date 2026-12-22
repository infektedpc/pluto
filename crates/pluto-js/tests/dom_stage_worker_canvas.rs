//! Worker/canvas/console round R5 differential tests
//! (Erin 2026-12-18 top-50): console, Worker, MessageEvent,
//! HTMLCanvasElement, CanvasRenderingContext2D (+ ImageData,
//! CanvasGradient, CanvasPattern, TextMetrics, Path2D,
//! MessagePort/MessageChannel/BroadcastChannel,
//! DedicatedWorkerGlobalScope/WorkerGlobalScope shape, and
//! the worker-realm shape R3/R4 skipped). One shared
//! implementation (src/bindings/worker_canvas_family.js)
//! runs verbatim in both engines. See WEB-API-TOP50.md R5.
//!
//! Deterministic observables only: console capture lines,
//! canvas pixels/dataURL from the shared test host raster,
//! worker round-trips via data: URLs. Timings (console.time,
//! performance.now) are shape-checked, never compared raw.

use std::sync::Mutex;

use pluto_js::{EvalKind, JsEngine, JsValue, RealmConfig, TabJs, TokJsRealm};

static LOCK: Mutex<()> = Mutex::new(());

fn realm() -> (std::sync::MutexGuard<'static, ()>, TokJsRealm) {
    ensure_tok_worker_exe();
    let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    (guard, TokJsRealm::new().expect("claim tok-js realm"))
}

const DIFF_DOC: &str = "<!doctype html><html><head><title>Test Page</title></head><body><canvas id=\"c\" width=\"8\" height=\"6\"></canvas><canvas id=\"c2\"></canvas></body></html>";

fn diff_host() -> pluto_js::bindings::test_host::TestHost {
    pluto_js::bindings::test_host::TestHost::from_html(DIFF_DOC)
}

/// Origin so Worker same-origin checks pass; fetch 404s.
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

fn normalize_line(line: &str) -> String {
    // Top-level Error console lines carry a stack whose
    // frames/positions differ per engine; drop the frame
    // block. (tok-js Error has no .stack at all yet —
    // probed 2026-12-22 — so only QuickJS lines carry one;
    // requiring it both sides would gate on that gap.)
    let line_owned;
    let line = if line.contains("\n") {
        let mut parts = line.splitn(2, '\n');
        let head = parts.next().unwrap_or("");
        let rest = parts.next().unwrap_or("");
        if rest.trim_start().starts_with("at ") {
            line_owned = head.to_string();
            &line_owned
        } else {
            line
        }
    } else {
        line
    };
    // console.time* lines carry a duration; shape only.
    let mut out = String::with_capacity(line.len());
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            if line[i..].starts_with(" ms") {
                out.push('T');
            } else {
                out.push_str(&line[start..i]);
            }
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    out
}

fn normalize_lines(console: Vec<(String, String)>) -> Vec<(String, String)> {
    console
        .into_iter()
        .map(|(level, line)| (level, normalize_line(&line)))
        .collect()
}

fn diff_quick(script: &str) -> String {
    let mut tab = TabJs::new(&RealmConfig::default()).expect("quickjs tab");
    tab.set_dom_host(Box::new(diff_host()));
    tab.set_fetch_backend(std::sync::Arc::new(OriginBackend));
    let value = tab
        .eval_value(&diff_wrap(script))
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    let console = normalize_lines(tab.take_console_lines());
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
    let console = normalize_lines(realm.take_console_lines());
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
    let console = tab.take_console_lines();
    let errors = tab.script_errors().len();
    format!(
        "{value:?}|{:?}|errors={errors}|idle_ok={}",
        normalize_console(normalize_lines(console)),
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
    let console = realm.take_console_lines();
    let errors = realm.take_script_errors().len();
    tok_teardown(realm);
    format!(
        "{value:?}|{:?}|errors={errors}|idle_ok={}",
        normalize_console(normalize_lines(console)),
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
        eprintln!("worker_canvas {label}: {total}/{total} identical");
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
        "worker-ctor-errors",
        r##"
  var out=[];
  function attempt(label,fn){
    try{var w=fn();out.push(label+"=ok/"+(w instanceof Worker)+
      "/"+(w instanceof EventTarget)+"/keys="+
      Object.keys(w).sort().join(","));w.terminate();}
    catch(e){out.push(label+"="+e.name+":"+e.message);}
  }
  attempt("no-new",function(){return Worker("data:,");});
  attempt("cross-origin",function(){
    return new Worker("https://evil.example/w.js");});
  attempt("bad-type",function(){
    return new Worker("data:,",{type:"weird"});});
  attempt("bad-scheme",function(){
    return new Worker("ftp://example.com/w.js");});
  attempt("blob-unknown",function(){
    return new Worker("blob:https://example.com/nope");});
  attempt("data-ok",function(){
    return new Worker("data:text/javascript,void 0");});
  var w=new Worker("data:text/javascript,void 0",
    {name:"named"});
  out.push("handlers="+w.onmessage+"/"+w.onerror+"/"+
    w.onmessageerror);
  var handler=function(){};
  w.onmessage=handler;
  out.push("handlerSet="+(w.onmessage===handler));
  w.onmessage=null;
  out.push("handlerClear="+w.onmessage);
  out.push("tag="+Object.prototype.toString.call(w));
  try{Worker.prototype.postMessage.call({},"x");
    out.push("brandPost=no-throw");}
  catch(e){out.push("brandPost="+e.name+":"+e.message);}
  try{Worker.prototype.terminate.call({});
    out.push("brandTerm=no-throw");}
  catch(e){out.push("brandTerm="+e.name+":"+e.message);}
  try{w.postMessage(function(){});out.push("clone=no-throw");}
  catch(e){out.push("clone="+e.name+":"+e.message);}
  w.terminate();w.terminate();
  w.postMessage("after terminate");
  out.push("terminated=ok");
  class SubWorker extends Worker {}
  var sw=new SubWorker("data:text/javascript,void 0");
  out.push("sub="+(sw instanceof SubWorker)+"/"+
    (sw instanceof Worker));
  sw.terminate();
  return out.join("\n");
 "##,
    ),
    (
        "ctor-shape",
        r##"
  var out=[];
  ["Worker","MessageEvent","ErrorEvent","HTMLCanvasElement",
   "CanvasRenderingContext2D","ImageData","CanvasGradient",
   "CanvasPattern","TextMetrics","Path2D","MessagePort",
   "MessageChannel","BroadcastChannel"].forEach(function(n){
    var C=globalThis[n];
    var d=Object.getOwnPropertyDescriptor(globalThis,n);
    var pd=C&&Object.getOwnPropertyDescriptor(C,"prototype");
    var parent=C&&C.prototype&&Object.getPrototypeOf(C.prototype);
    var sup=C&&Object.getPrototypeOf(C);
    out.push(n+"="+typeof C+"/"+(C&&C.name)+"/"+(C&&C.length)+
      "/tag="+(C&&C.prototype&&C.prototype[Symbol.toStringTag])+
      "/ctor="+(C&&C.prototype&&C.prototype.constructor===C)+
      "/g="+(d&&[d.writable,d.enumerable,d.configurable].join(""))+
      "/pd="+(pd&&[pd.writable,pd.enumerable,pd.configurable].join(""))+
      "/parent="+(parent&&parent[Symbol.toStringTag])+
      "/super="+(sup===Function.prototype?"Function":(sup&&sup.name)));
  });
  out.push("pageWorkerScopes="+typeof DedicatedWorkerGlobalScope+
    "/"+typeof WorkerGlobalScope+"/"+typeof OffscreenCanvas);
  function md(C,m){var d=Object.getOwnPropertyDescriptor(C.prototype,m);
    if(!d)return m+"=none";
    return m+"="+(d.get?"get"+(d.set?"+set":""):"val")+"/"+
      [d.writable,d.enumerable,d.configurable].join("")+
      "/len="+((d.value||d.get||{}).length)+
      "/name="+((d.value||d.get||{}).name);}
  out.push(md(Worker,"postMessage"),md(Worker,"terminate"),
    md(Worker,"onmessage"),md(MessagePort,"postMessage"),
    md(MessagePort,"start"),md(MessageChannel,"port1"),
    md(BroadcastChannel,"name"),md(BroadcastChannel,"close"),
    md(HTMLCanvasElement,"getContext"),
    md(HTMLCanvasElement,"width"),
    md(HTMLCanvasElement,"toDataURL"),
    md(HTMLCanvasElement,"toBlob"),
    md(CanvasRenderingContext2D,"fillRect"),
    md(CanvasRenderingContext2D,"canvas"),
    md(CanvasRenderingContext2D,"fillStyle"),
    md(CanvasRenderingContext2D,"globalAlpha"),
    md(CanvasRenderingContext2D,"globalCompositeOperation"),
    md(CanvasRenderingContext2D,"shadowColor"),
    md(CanvasRenderingContext2D,"filter"),
    md(CanvasRenderingContext2D,"imageSmoothingEnabled"),
    md(CanvasRenderingContext2D,"createConicGradient"),
    md(CanvasRenderingContext2D,"createPattern"),
    md(CanvasRenderingContext2D,"setLineDash"),
    md(CanvasRenderingContext2D,"getLineDash"),
    md(ImageData,"width"),md(CanvasGradient,"addColorStop"),
    md(CanvasPattern,"setTransform"),md(TextMetrics,"width"),
    md(Path2D,"moveTo"),md(MessageEvent,"data"));
  ["CanvasRenderingContext2D","CanvasGradient","CanvasPattern",
   "TextMetrics","MessagePort"].forEach(function(n){
    try{new globalThis[n]();out.push(n+"=no-throw");}
    catch(e){out.push(n+"="+e.name+":"+e.message);}
  });
  return out.join("\n");
 "##,
    ),
    (
        "console-shape",
        r##"
  var out=[];
  out.push("tag="+console[Symbol.toStringTag]+"/"+
    Object.prototype.toString.call(console));
  out.push("keys="+Object.keys(console).sort().join(","));
  ["log","info","warn","error","debug","trace","assert",
   "count","countReset","time","timeLog","timeEnd","dir",
   "dirxml","table","group","groupCollapsed","groupEnd",
   "clear","profile","profileEnd","timeStamp"].forEach(
   function(n){
    var d=Object.getOwnPropertyDescriptor(console,n);
    out.push(n+"="+typeof console[n]+"/"+console[n].name+"/"+
      console[n].length+"/"+
      (d&&[d.writable,d.enumerable,d.configurable].join("")));
   });
  out.push("protoKeys="+
    Object.getOwnPropertyNames(Object.getPrototypeOf(console))
      .join(","));
  return out.join("\n");
 "##,
    ),
    (
        "console-format",
        r##"
  console.log("hello",42,true,null,undefined);
  console.info("obj",{a:1,b:"x",c:[1,2]});
  console.warn([1,"two",{three:3}]);
  console.error(new TypeError("boom"));
  console.debug("fmt %s %d %i %f %%","str",3.9,3.9,1.5);
  console.log("%o %O",{x:1},[9]);
  console.log("%cstyled","color:red","after");
  console.log("neg",-0,NaN,Infinity);
  console.log("nested",{a:{b:{c:{d:{e:1}}}}});
  var circ={a:1};circ.self=circ;console.log("circ",circ);
  console.log(new Map([["k",1]]),new Set([1,2]));
  console.log(function namedFn(){},function(){});
  console.log(Symbol("sym"),10n);
  console.log(new Date(0),/ab+c/gi);
  console.log(new Uint8ClampedArray([1,2,300]));
  console.log();
  return "done";
 "##,
    ),
    (
        "console-methods",
        r##"
  console.count();console.count();console.count("a");
  console.countReset("a");console.count("a");
  console.countReset();
  console.time("t");console.time("t");
  console.timeLog("t","extra");console.timeEnd("t");
  console.timeEnd("nope");console.timeLog("nope");
  console.assert(true,"never");
  console.assert(false,"must hold");
  console.assert(false);
  console.assert(0,"zero %s","arg");
  console.trace("tmsg");console.trace();
  console.dir({a:1,b:[2]});
  console.dir("plain");
  console.table([{a:1,b:2},{a:3,b:4}]);
  console.table([10,20]);
  console.table({x:1,y:2});
  console.table([{a:1,b:2}],["b"]);
  console.group("g");console.log("inner");
  console.groupCollapsed("c");console.log("deep");
  console.groupEnd();console.groupEnd();console.groupEnd();
  console.log("outer");
  console.clear();console.profile("p");console.profileEnd();
  console.timeStamp("ts");console.dirxml({z:9});
  return "done";
 "##,
    ),
    (
        "message-event",
        r##"
  var out=[];
  var ev=new MessageEvent("message",
    {data:{a:1},origin:"https://x.example",
     lastEventId:"42",source:null,ports:[1,2],
     bubbles:true,cancelable:true});
  out.push([ev.type,JSON.stringify(ev.data),ev.origin,
    ev.lastEventId,ev.source,ev.ports.join(","),
    Object.isFrozen(ev.ports),ev.bubbles,ev.cancelable,
    ev instanceof MessageEvent,ev instanceof Event,
    Object.keys(ev).join(","),ev.target,ev.currentTarget,
    ev.eventPhase,ev.defaultPrevented].join("|"));
  var bare=new MessageEvent("ping");
  out.push([bare.data,bare.origin,bare.lastEventId,
    bare.source,bare.ports.length].join("|"));
  ev.initMessageEvent("other",false,true,"d2",
    "https://y","7",null,[]);
  out.push([ev.type,ev.data,ev.origin,ev.lastEventId,
    ev.bubbles,ev.cancelable].join("|"));
  try{MessageEvent("x");out.push("no-throw");}
  catch(e){out.push(e.name+":"+e.message);}
  try{out.push(MessageEvent.prototype.data);}
  catch(e){out.push(e.name+":"+e.message);}
  class Sub extends MessageEvent {}
  var sub=new Sub("s",{data:5});
  out.push("sub="+(sub instanceof Sub)+"/"+
    (sub instanceof MessageEvent)+"/"+sub.data+"/"+
    Object.keys(sub).length);
  var ee=new ErrorEvent("error",
    {message:"m",filename:"f.js",lineno:3,colno:4,
     error:new Error("inner")});
  out.push([ee.message,ee.filename,ee.lineno,ee.colno,
    ee.error.message,ee instanceof ErrorEvent,
    ee instanceof Event,Object.keys(ee).length].join("|"));
  var bareEe=new ErrorEvent("error");
  out.push([bareEe.message,bareEe.filename,bareEe.lineno,
    bareEe.colno,bareEe.error].join("|"));
  return out.join("\n");
 "##,
    ),
    (
        "message-channel-shape",
        r##"
  var out=[];
  var ch=new MessageChannel();
  out.push("chan="+(ch instanceof MessageChannel)+"/keys="+
    Object.keys(ch).join(",")+"/tag="+
    Object.prototype.toString.call(ch));
  out.push("ports="+(ch.port1 instanceof MessagePort)+"/"+
    (ch.port1 instanceof EventTarget)+"/"+
    (ch.port1!==ch.port2)+"/keys="+
    Object.keys(ch.port1).join(",")+"/tag="+
    Object.prototype.toString.call(ch.port1));
  out.push("handlers="+ch.port1.onmessage+"/"+
    ch.port1.onmessageerror);
  try{MessageChannel();out.push("no-new=no-throw");}
  catch(e){out.push("no-new="+e.name+":"+e.message);}
  try{ch.port1.postMessage(function(){});
    out.push("clone=no-throw");}
  catch(e){out.push("clone="+e.name+":"+e.message);}
  try{MessagePort.prototype.start.call({});
    out.push("brand=no-throw");}
  catch(e){out.push("brand="+e.name+":"+e.message);}
  try{out.push(MessageChannel.prototype.port1);}
  catch(e){out.push("brandGet="+e.name+":"+e.message);}
  class SubChannel extends MessageChannel {}
  var sc=new SubChannel();
  out.push("sub="+(sc instanceof SubChannel)+"/"+
    (sc.port1 instanceof MessagePort));
  ch.port1.close();ch.port2.close();
  ch.port1.postMessage("closed");
  out.push("closed=ok");
  return out.join("\n");
 "##,
    ),
    (
        "broadcast-shape",
        r##"
  var out=[];
  var bc=new BroadcastChannel("shape-room");
  out.push("bc="+(bc instanceof BroadcastChannel)+"/"+
    (bc instanceof EventTarget)+"/name="+bc.name+"/keys="+
    Object.keys(bc).join(",")+"/tag="+
    Object.prototype.toString.call(bc)+"/handlers="+
    bc.onmessage+"/"+bc.onmessageerror);
  try{BroadcastChannel("x");out.push("no-new=no-throw");}
  catch(e){out.push("no-new="+e.name+":"+e.message);}
  try{new BroadcastChannel();out.push("no-arg=no-throw");}
  catch(e){out.push("no-arg="+e.name+":"+e.message);}
  try{bc.postMessage(function(){});out.push("clone=no-throw");}
  catch(e){out.push("clone="+e.name+":"+e.message);}
  bc.close();
  try{bc.postMessage("x");out.push("closed=no-throw");}
  catch(e){out.push("closed="+e.name+":"+e.message);}
  bc.close();
  class SubBc extends BroadcastChannel {}
  var sb=new SubBc("shape-room-2");
  out.push("sub="+(sb instanceof SubBc)+"/"+sb.name);
  sb.close();
  return out.join("\n");
 "##,
    ),
    (
        "canvas-element",
        r##"
  var out=[];
  var c=document.getElementById("c");
  var c2=document.getElementById("c2");
  out.push("size="+c.width+"x"+c.height+"/"+c2.width+"x"+
    c2.height);
  out.push("inst="+(c instanceof HTMLCanvasElement)+"/"+
    (c instanceof HTMLElement)+"/"+(c instanceof Element)+
    "/tag="+Object.prototype.toString.call(c));
  c.width=10;c.height=4;
  out.push("set="+c.width+"x"+c.height+"/attr="+
    c.getAttribute("width")+"x"+c.getAttribute("height"));
  c.width=10.9;c.height="6";
  out.push("coerce="+c.width+"x"+c.height);
  c.setAttribute("width","7.9");
  out.push("attrGet="+c.width);
  c.width=8;c.height=6;
  var x=c.getContext("2d");
  out.push("ctx="+(x===c.getContext("2d"))+"/"+
    (x!==c2.getContext("2d"))+"/attrs="+
    JSON.stringify(x.getContextAttributes()));
  var x3=document.createElement("canvas")
    .getContext("2d",{alpha:false,willReadFrequently:true});
  out.push("attrs2="+JSON.stringify(x3.getContextAttributes()));
  out.push("kinds="+c.getContext("webgl")+"/"+
    c.getContext("webgl2")+"/"+c.getContext("bogus")+"/"+
    c.getContext("2D")+"/"+c.getContext()+"/"+
    c.getContext(123));
  out.push("afterWebgl="+(c.getContext("2d")===x));
  x.fillStyle="#ff0000";x.fillRect(0,0,8,6);
  var url1=c.toDataURL();var url2=c.toDataURL("image/png");
  out.push("dataUrl="+url1.slice(0,22)+"/same="+
    (url1===url2)+"/len>30="+(url1.length>30));
  out.push("dataUrlJpeg="+
    c.toDataURL("image/jpeg").slice(0,22));
  try{new HTMLCanvasElement();out.push("ctor=no-throw");}
  catch(e){out.push("ctor="+e.name+":"+e.message);}
  try{c.toBlob("nope");out.push("toBlob=no-throw");}
  catch(e){out.push("toBlob="+e.name+":"+e.message);}
  return out.join("\n");
 "##,
    ),
    (
        "canvas-ctx-shape",
        r##"
  var out=[];
  var c=document.getElementById("c");
  var x=c.getContext("2d");
  out.push("inst="+(x instanceof CanvasRenderingContext2D)+
    "/tag="+Object.prototype.toString.call(x)+
    "/ownKeys="+Object.keys(x).join(",")+
    "/ownNames="+Object.getOwnPropertyNames(x).join(",")+
    "/canvas="+(x.canvas===c));
  var proto=Object.getPrototypeOf(x);
  out.push("proto="+(proto===CanvasRenderingContext2D.prototype)+
    "/members="+Object.getOwnPropertyNames(proto).sort()
      .join(","));
  out.push("defaults="+[x.fillStyle,x.strokeStyle,x.lineWidth,
    x.lineCap,x.lineJoin,x.miterLimit,x.font,x.textAlign,
    x.textBaseline,x.globalAlpha,x.globalCompositeOperation,
    x.shadowColor,x.shadowBlur,x.shadowOffsetX,
    x.shadowOffsetY,x.lineDashOffset,x.getLineDash().length,
    x.imageSmoothingEnabled,x.imageSmoothingQuality,
    ("filter" in x),x.filter,x.direction,
    x.isContextLost()].join(","));
  var m=x.getTransform();
  out.push("transform="+[m.a,m.b,m.c,m.d,m.e,m.f].join(",")+
    "/matrix="+(m instanceof DOMMatrix)+"/is2D="+m.is2D+
    "/isIdentity="+m.isIdentity);
  try{x.fillRect.call({},0,0,1,1);out.push("brand=no-throw");}
  catch(e){out.push("brand="+e.name+":"+e.message);}
  try{out.push(CanvasRenderingContext2D.prototype.canvas);}
  catch(e){out.push("brandGet="+e.name+":"+e.message);}
  return out.join("\n");
 "##,
    ),
    (
        "canvas-paint-state",
        r##"
  var out=[];
  var x=document.getElementById("c").getContext("2d");
  x.fillStyle="red";out.push("red="+x.fillStyle);
  x.fillStyle="#00FF00";out.push("hex="+x.fillStyle);
  x.fillStyle="rgb(1, 2, 3)";out.push("rgb="+x.fillStyle);
  x.fillStyle="rgba(1, 2, 3, 0.5)";
  out.push("rgba="+x.fillStyle);
  x.fillStyle="not-a-colour";out.push("invalid="+x.fillStyle);
  x.fillStyle=12345;out.push("number="+x.fillStyle);
  x.strokeStyle="blue";out.push("stroke="+x.strokeStyle);
  var g=x.createLinearGradient(0,0,8,0);
  g.addColorStop(0,"#ff0000");g.addColorStop(1,"#0000ff");
  x.fillStyle=g;
  out.push("gradFill="+(x.fillStyle===g));
  x.fillStyle="#123456";
  out.push("backToColor="+x.fillStyle);
  x.lineWidth=3;out.push("lw="+x.lineWidth);
  x.lineWidth=0;x.lineWidth=-2;x.lineWidth=NaN;
  out.push("lwInvalid="+x.lineWidth);
  x.lineCap="round";x.lineCap="bogus";
  x.lineJoin="bevel";x.lineJoin="bogus";
  out.push("capJoin="+x.lineCap+"/"+x.lineJoin);
  x.textAlign="center";x.textAlign="bogus";
  x.textBaseline="middle";x.textBaseline="bogus";
  out.push("text="+x.textAlign+"/"+x.textBaseline);
  x.font="20px serif";out.push("font="+x.font);
  x.font="bogus";out.push("fontInvalid="+x.font);
  x.globalAlpha=0.5;out.push("alpha="+x.globalAlpha);
  x.globalAlpha=2;x.globalAlpha=-1;x.globalAlpha=NaN;
  out.push("alphaInvalid="+x.globalAlpha);
  x.globalCompositeOperation="multiply";
  x.globalCompositeOperation="bogus";
  out.push("gco="+x.globalCompositeOperation);
  x.shadowColor="red";x.shadowColor="bogus";
  x.shadowBlur=4;x.shadowBlur=-1;
  x.shadowOffsetX=2;x.shadowOffsetY=-3;
  out.push("shadow="+[x.shadowColor,x.shadowBlur,
    x.shadowOffsetX,x.shadowOffsetY].join(","));
  x.miterLimit=5;x.miterLimit=0;
  x.setLineDash([4,2]);out.push("dash="+x.getLineDash()
    .join(","));
  x.setLineDash([3]);out.push("dashOdd="+x.getLineDash()
    .join(","));
  try{x.setLineDash([-1]);out.push("dashNeg=no-throw");}
  catch(e){out.push("dashNeg="+e.name+":"+e.message);}
  x.lineDashOffset=1.5;
  x.imageSmoothingEnabled=false;
  x.imageSmoothingQuality="high";
  x.imageSmoothingQuality="bogus";
  x.direction="rtl";x.direction="bogus";
  // Stage 5a2: filter + createConicGradient are exposed
  // and forward to the raster (pixel probes below);
  // values the raster rejects keep the previous filter.
  x.filter="invert(1)";
  out.push("filter="+(("filter" in x))+"/"+x.filter);
  x.filter="url(#f)";x.filter="drop-shadow(1px 1px 1px red)";
  x.filter="bogus";
  out.push("filterInvalid="+x.filter);
  x.filter="none";
  out.push("misc="+[x.miterLimit,x.lineDashOffset,
    x.imageSmoothingEnabled,x.imageSmoothingQuality,
    ("filter" in x),typeof x.createConicGradient,
    x.filter,x.direction].join(","));
  x.save();
  x.fillStyle="#0000ff";x.lineWidth=9;x.globalAlpha=0.25;
  x.setLineDash([1,1]);
  x.globalCompositeOperation="multiply";
  x.filter="grayscale(1)";x.shadowBlur=9;
  x.imageSmoothingEnabled=true;
  out.push("saved="+[x.fillStyle,x.lineWidth,x.globalAlpha,
    x.getLineDash().join("-"),x.globalCompositeOperation,
    x.filter,x.shadowBlur,x.imageSmoothingEnabled]
    .join(","));
  x.restore();
  out.push("restored="+[x.fillStyle,x.lineWidth,x.globalAlpha,
    x.getLineDash().join("-"),x.globalCompositeOperation,
    x.filter,x.shadowBlur,x.imageSmoothingEnabled]
    .join(","));
  x.restore();
  out.push("restoreEmpty="+x.lineWidth);
  return out.join("\n");
 "##,
    ),
    (
        "canvas-pixels",
        r##"
  var out=[];
  var c=document.getElementById("c");
  var x=c.getContext("2d");
  function px(pxX,pxY){
    var d=x.getImageData(pxX,pxY,1,1).data;
    return [d[0],d[1],d[2],d[3]].join(",");
  }
  x.fillStyle="#ff0000";x.fillRect(0,0,4,3);
  out.push("fill="+px(0,0)+"/"+px(3,2)+"/"+px(4,0));
  x.clearRect(1,1,2,1);
  out.push("clear="+px(1,1)+"/"+px(0,1));
  x.strokeStyle="#00ff00";x.lineWidth=1;
  x.strokeRect(5,1,2,2);
  out.push("strokeRect="+px(5,1)+"/"+px(6,2));
  x.fillStyle="#0000ff";
  x.beginPath();x.moveTo(0,4);x.lineTo(3,4);x.lineTo(3,6);
  x.closePath();x.fill();
  out.push("path="+px(2,5)+"/"+px(0,5));
  x.beginPath();x.rect(5,4,2,2);x.fill();
  out.push("rect="+px(5,4)+"/"+px(6,5));
  x.fillStyle="#ffff00";
  x.beginPath();x.arc(1,1,1,0,Math.PI*2);x.fill();
  out.push("arc="+px(1,1));
  x.save();x.translate(6,0);x.fillStyle="#ff00ff";
  x.fillRect(0,0,1,1);x.restore();
  out.push("translate="+px(6,0));
  x.save();x.scale(2,1);x.fillRect(0,5,1,1);x.restore();
  out.push("scale="+px(0,5)+"/"+px(1,5));
  x.setTransform(1,0,0,1,7,5);
  var m=x.getTransform();
  out.push("setTransform="+[m.a,m.b,m.c,m.d,m.e,m.f]
    .join(","));
  x.fillRect(0,0,1,1);
  out.push("transformed="+px(7,5));
  x.resetTransform();
  m=x.getTransform();
  out.push("resetTransform="+[m.a,m.e,m.f].join(","));
  x.transform(1,0,0,1,2,3);
  m=x.getTransform();
  out.push("transform="+[m.e,m.f].join(","));
  x.setTransform();
  m=x.getTransform();
  out.push("setTransformEmpty="+[m.a,m.e,m.f].join(","));
  x.save();x.rotate(0);x.restore();
  var g=x.createLinearGradient(0,0,8,0);
  g.addColorStop(0,"#ff0000");g.addColorStop(1,"#0000ff");
  x.fillStyle=g;x.fillRect(0,0,8,1);
  var left=x.getImageData(0,0,1,1).data;
  var right=x.getImageData(7,0,1,1).data;
  out.push("gradient="+(left[0]>left[2])+"/"+(right[2]>right[0]));
  var src=document.createElement("canvas");
  src.width=2;src.height=2;
  var sx=src.getContext("2d");
  sx.fillStyle="#00ffff";sx.fillRect(0,0,2,2);
  var dst=document.createElement("canvas");
  dst.width=6;dst.height=6;
  var dx=dst.getContext("2d");
  function dpx(pxX,pxY){
    var d=dx.getImageData(pxX,pxY,1,1).data;
    return [d[0],d[1],d[2],d[3]].join(",");
  }
  out.push("drawRet="+dx.drawImage(src,1,1));
  out.push("draw="+dpx(1,1)+"/"+dpx(0,0));
  dx.drawImage(src,0,0,1,1,4,4,2,2);
  out.push("drawCrop="+dpx(4,4)+"/"+dpx(5,5));
  var img=dx.getImageData(0,0,2,2);
  img.data[0]=200;
  dx.putImageData(img,0,0);
  out.push("put="+dpx(0,0));
  return out.join("\n");
 "##,
    ),
    (
        "canvas-image-data",
        r##"
  var out=[];
  var x=document.getElementById("c").getContext("2d");
  var a=new ImageData(2,3);
  out.push("ctor="+a.width+"x"+a.height+"/"+a.data.length+
    "/"+(a.data instanceof Uint8ClampedArray)+"/"+
    a.colorSpace+"/"+(a instanceof ImageData)+"/keys="+
    Object.keys(a).join(",")+"/tag="+
    Object.prototype.toString.call(a));
  var data=new Uint8ClampedArray([255,0,0,255,0,255,0,255]);
  var b=new ImageData(data,2,1);
  out.push("ctorData="+b.width+"x"+b.height+"/"+
    (b.data===data)+"/"+b.data[0]);
  var b2=new ImageData(data,2);
  out.push("ctorDataH="+b2.height);
  var b3=new ImageData(1,1,{colorSpace:"display-p3"});
  out.push("ctorCs="+b3.colorSpace);
  function attempt(label,fn){
    try{fn();out.push(label+"=no-throw");}
    catch(e){out.push(label+"="+e.name+":"+e.message);}
  }
  attempt("zero",function(){return new ImageData(0,1);});
  attempt("mismatch",function(){
    return new ImageData(new Uint8ClampedArray(8),3,1);});
  attempt("badCs",function(){
    return new ImageData(1,1,{colorSpace:"bogus"});});
  attempt("noNew",function(){return ImageData(1,1);});
  var created=x.createImageData(3,2);
  out.push("create="+created.width+"x"+created.height+"/"+
    created.data.length+"/"+(created instanceof ImageData));
  var created2=x.createImageData(created);
  out.push("createFrom="+created2.width+"x"+created2.height);
  attempt("createZero",function(){
    return x.createImageData(0,2);});
  x.fillStyle="#102030";x.fillRect(0,0,2,2);
  var got=x.getImageData(0,0,2,2);
  out.push("get="+got.width+"x"+got.height+"/"+
    [got.data[0],got.data[1],got.data[2],got.data[3]]
      .join(",")+"/"+(got instanceof ImageData)+"/"+
    (got.data instanceof Uint8ClampedArray));
  var flipped=x.getImageData(2,2,-2,-2);
  out.push("flip="+flipped.width+"x"+flipped.height+"/"+
    flipped.data[0]);
  attempt("getZero",function(){
    return x.getImageData(0,0,0,2);});
  x.putImageData(new ImageData(
    new Uint8ClampedArray([9,8,7,255]),1,1),3,3);
  var d=x.getImageData(3,3,1,1).data;
  out.push("put="+[d[0],d[1],d[2],d[3]].join(","));
  var big=new ImageData(new Uint8ClampedArray([
    1,0,0,255,2,0,0,255,3,0,0,255,4,0,0,255]),2,2);
  x.putImageData(big,0,0,1,1,1,1);
  out.push("putDirty="+x.getImageData(1,1,1,1).data[0]+"/"+
    x.getImageData(0,0,1,1).data[0]);
  attempt("putNull",function(){
    return x.putImageData(null,0,0);});
  class SubImageData extends ImageData {}
  var sub=new SubImageData(1,1);
  out.push("sub="+(sub instanceof SubImageData)+"/"+
    (sub instanceof ImageData)+"/"+sub.width);
  try{out.push(ImageData.prototype.width);}
  catch(e){out.push("brand="+e.name+":"+e.message);}
  return out.join("\n");
 "##,
    ),
    (
        "canvas-gradient-pattern-path",
        r##"
  var out=[];
  var c=document.getElementById("c");
  var x=c.getContext("2d");
  var g=x.createLinearGradient(0,0,4,0);
  out.push("grad="+(g instanceof CanvasGradient)+"/keys="+
    Object.keys(g).join(",")+"/tag="+
    Object.prototype.toString.call(g));
  function attempt(label,fn){
    try{fn();out.push(label+"=no-throw");}
    catch(e){out.push(label+"="+e.name+":"+e.message);}
  }
  attempt("stopRange",function(){g.addColorStop(2,"red");});
  attempt("stopColor",function(){
    g.addColorStop(0.5,"not-a-colour");});
  var rg=x.createRadialGradient(2,2,0,2,2,3);
  rg.addColorStop(0,"#00ff00");rg.addColorStop(1,"#000000");
  x.fillStyle=rg;
  out.push("radial="+(x.fillStyle===rg));
  attempt("radialNeg",function(){
    return x.createRadialGradient(0,0,-1,0,0,1);});
  // Stage 5a2: conic gradient is a real paint.
  var conic=x.createConicGradient(0,4,3);
  conic.addColorStop(0,"#ff0000");
  conic.addColorStop(0.5,"#0000ff");
  conic.addColorStop(1,"#ff0000");
  x.fillStyle=conic;
  out.push("conic="+typeof x.createConicGradient+"/"+
    (conic instanceof CanvasGradient)+"/"+
    (x.fillStyle===conic));
  x.fillStyle="#123456";
  var pat=x.createPattern(c,"repeat");
  out.push("pattern="+(pat instanceof CanvasPattern)+"/tag="+
    Object.prototype.toString.call(pat)+"/keys="+
    Object.keys(pat).join(","));
  x.fillStyle=pat;
  out.push("patternFill="+(x.fillStyle===pat));
  pat.setTransform();
  attempt("patternRep",function(){
    return x.createPattern(c,"bogus");});
  attempt("patternSrc",function(){
    return x.createPattern(document.body,"repeat");});
  var metrics=x.measureText("hello");
  out.push("metrics="+(metrics instanceof TextMetrics)+
    "/w>0="+(metrics.width>0)+"/keys="+
    Object.keys(metrics).join(",")+"/tag="+
    Object.prototype.toString.call(metrics));
  out.push("metricsFields="+[metrics.actualBoundingBoxLeft,
    metrics.actualBoundingBoxRight===metrics.width,
    metrics.actualBoundingBoxAscent,
    metrics.actualBoundingBoxDescent,
    metrics.alphabeticBaseline].join(","));
  out.push("metricsEmpty="+x.measureText("").width);
  var path=new Path2D();
  path.rect(0,0,3,3);
  out.push("path="+(path instanceof Path2D)+"/keys="+
    Object.keys(path).join(",")+"/tag="+
    Object.prototype.toString.call(path));
  out.push("inPath="+x.isPointInPath(path,1,1)+"/"+
    x.isPointInPath(path,5,5)+"/"+
    x.isPointInStroke(path,0,1)+"/"+
    x.isPointInStroke(path,1,1));
  x.fillStyle="#ff0000";x.fill(path);
  out.push("fillPath="+x.getImageData(1,1,1,1).data[0]);
  var copy=new Path2D(path);
  var svg=new Path2D("M0 0 L4 0 L4 4 Z");
  out.push("svgIn="+x.isPointInPath(svg,3,1)+"/"+
    x.isPointInPath(svg,1,3));
  var combined=new Path2D();
  combined.addPath(copy);
  out.push("addPath="+x.isPointInPath(combined,1,1));
  attempt("pathBad",function(){return new Path2D(123);});
  attempt("pathNoNew",function(){return Path2D();});
  x.beginPath();x.moveTo(5,0);x.lineTo(8,0);x.lineTo(8,3);
  x.closePath();
  out.push("currentIn="+x.isPointInPath(7,1)+"/"+
    x.isPointInPath(5,2));
  x.beginPath();x.ellipse(4,3,2,1,0,0,Math.PI*2);
  x.fillStyle="#00ff00";x.fill();
  out.push("ellipse="+x.getImageData(4,3,1,1).data[1]);
  x.beginPath();x.roundRect(0,4,3,2,1);
  x.fillStyle="#0000ff";x.fill();
  out.push("roundRect="+x.getImageData(1,5,1,1).data[2]);
  x.beginPath();x.moveTo(5,4);x.arcTo(8,4,8,6,1);
  x.lineTo(8,6);x.closePath();
  x.fillStyle="#ffff00";x.fill();
  out.push("arcTo="+x.getImageData(7,5,1,1).data[0]);
  return out.join("\n");
 "##,
    ),
    (
        "canvas-state-pixels",
        r##"
  // Stage 5a2: every formerly state-only surface must move
  // pixels, identically in both engines. Expectations are
  // encoded as booleans/exact pixels so a state-only
  // regression (identical in both engines) still fails.
  var out=[];
  function mk(w,h){
    var c=document.createElement("canvas");
    c.width=w;c.height=h;
    return c.getContext("2d");
  }
  function px(x,pxX,pxY){
    var d=x.getImageData(pxX,pxY,1,1).data;
    return [d[0],d[1],d[2],d[3]].join(",");
  }
  // globalAlpha over transparent + over white.
  var a=mk(10,10);
  a.globalAlpha=0.5;a.fillStyle="#ff0000";
  a.fillRect(0,0,10,10);
  out.push("alpha="+px(a,5,5));
  var a2=mk(10,10);
  a2.fillStyle="#ffffff";a2.fillRect(0,0,10,10);
  a2.globalAlpha=0.5;a2.fillStyle="#ff0000";
  a2.fillRect(0,0,10,10);
  out.push("alphaOver="+px(a2,5,5));
  // Composite ops: destination-out erases, multiply
  // darkens, copy erases outside the shape, xor erases
  // the overlap.
  var co=mk(10,10);
  co.fillStyle="#0000ff";co.fillRect(0,0,10,10);
  co.globalCompositeOperation="destination-out";
  co.fillStyle="#ff0000";co.fillRect(0,0,5,10);
  out.push("destOut="+px(co,2,5)+"/"+px(co,7,5));
  var mu=mk(4,4);
  mu.fillStyle="rgb(128,128,128)";mu.fillRect(0,0,4,4);
  mu.globalCompositeOperation="multiply";
  mu.fillStyle="#ff0000";mu.fillRect(0,0,4,4);
  out.push("multiply="+px(mu,2,2));
  var cp=mk(10,10);
  cp.fillStyle="#0000ff";cp.fillRect(0,0,10,10);
  cp.globalCompositeOperation="copy";
  cp.fillStyle="#ff0000";cp.fillRect(0,0,5,10);
  out.push("copy="+px(cp,2,5)+"/"+px(cp,7,5));
  var xr=mk(10,10);
  xr.fillStyle="#0000ff";xr.fillRect(0,0,10,10);
  xr.globalCompositeOperation="xor";
  xr.fillStyle="#ff0000";xr.fillRect(0,0,5,10);
  out.push("xor="+px(xr,2,5)+"/"+px(xr,7,5));
  // Line dash + offset.
  var da=mk(40,20);
  da.strokeStyle="#ff0000";da.lineWidth=4;
  da.setLineDash([10,10]);
  da.beginPath();da.moveTo(0,10);da.lineTo(40,10);
  da.stroke();
  out.push("dash="+px(da,5,10)+"/"+px(da,15,10)+"/"+
    px(da,25,10)+"/"+px(da,35,10));
  var db=mk(40,20);
  db.strokeStyle="#ff0000";db.lineWidth=4;
  db.setLineDash([10,10]);db.lineDashOffset=10;
  db.beginPath();db.moveTo(0,10);db.lineTo(40,10);
  db.stroke();
  out.push("dashOffset="+px(db,5,10)+"/"+px(db,15,10));
  // Shadow offset + blur halo.
  var sh=mk(40,30);
  sh.shadowColor="#000000";sh.shadowOffsetX=10;
  sh.fillStyle="#ff0000";sh.fillRect(5,10,10,10);
  out.push("shadow="+px(sh,10,15)+"/"+px(sh,20,15)+"/"+
    px(sh,2,15));
  var sb=mk(40,30);
  sb.shadowColor="black";sb.shadowBlur=6;
  sb.fillStyle="#ff0000";sb.fillRect(15,10,10,10);
  var halo=sb.getImageData(12,15,1,1).data;
  out.push("shadowBlur="+(halo[3]>0&&halo[3]<255)+"/"+
    px(sb,20,15));
  // Pattern: repeat tiles, no-repeat leaves the rest
  // empty, setTransform shifts the tile, identity holds.
  var tile=document.createElement("canvas");
  tile.width=2;tile.height=2;
  var tx=tile.getContext("2d");
  tx.fillStyle="#ff0000";tx.fillRect(0,0,1,1);
  tx.fillStyle="#00ff00";tx.fillRect(1,0,1,1);
  tx.fillStyle="#0000ff";tx.fillRect(0,1,1,1);
  tx.fillStyle="#ffffff";tx.fillRect(1,1,1,1);
  var pa=mk(8,8);
  var pat=pa.createPattern(tile,"repeat");
  pa.fillStyle=pat;
  out.push("patternId="+(pat instanceof CanvasPattern)+
    "/"+(pa.fillStyle===pat));
  pa.fillRect(0,0,8,8);
  out.push("pattern="+px(pa,0,0)+"/"+px(pa,1,0)+"/"+
    px(pa,4,4)+"/"+px(pa,5,5));
  var pn=mk(8,8);
  pn.fillStyle=pn.createPattern(tile,"no-repeat");
  pn.fillRect(0,0,8,8);
  out.push("patternNoRepeat="+px(pn,1,1)+"/"+px(pn,4,4));
  var pt=mk(8,8);
  var patT=pt.createPattern(tile,"repeat");
  patT.setTransform({a:1,b:0,c:0,d:1,e:1,f:0});
  pt.fillStyle=patT;pt.fillRect(0,0,8,8);
  out.push("patternTransform="+px(pt,1,0)+"/"+px(pt,2,0));
  patT.setTransform();
  pt.fillRect(0,0,8,8);
  out.push("patternTransformReset="+px(pt,0,0));
  // Conic gradient quadrants (0 = east, sweeping
  // clockwise in y-down space).
  var cg=mk(21,21);
  var conic=cg.createConicGradient(0,10,10);
  conic.addColorStop(0,"#ff0000");
  conic.addColorStop(0.25,"#00ff00");
  conic.addColorStop(0.5,"#0000ff");
  conic.addColorStop(0.75,"#ffffff");
  conic.addColorStop(1,"#ff0000");
  cg.fillStyle=conic;cg.fillRect(0,0,21,21);
  var east=cg.getImageData(19,10,1,1).data;
  var south=cg.getImageData(10,19,1,1).data;
  var west=cg.getImageData(1,10,1,1).data;
  var north=cg.getImageData(10,1,1,1).data;
  out.push("conic="+(east[0]>200&&east[1]<80)+"/"+
    (south[1]>200&&south[0]<80)+"/"+
    (west[2]>200&&west[0]<80)+"/"+
    (north[0]>200&&north[1]>200&&north[2]>200));
  // Filter: invert/brightness/opacity move pixels,
  // invalid values keep the previous filter, none clears.
  var fi=mk(10,10);
  fi.filter="invert(1)";fi.fillStyle="#ff0000";
  fi.fillRect(0,0,10,10);
  out.push("filterInvert="+px(fi,5,5)+"/"+fi.filter);
  fi.filter="url(#f)";
  fi.fillRect(0,0,10,10);
  out.push("filterKept="+px(fi,5,5)+"/"+fi.filter);
  fi.filter="none";
  fi.fillRect(0,0,10,10);
  out.push("filterNone="+px(fi,5,5)+"/"+fi.filter);
  var fb=mk(10,10);
  fb.filter="brightness(0.5) opacity(0.5)";
  fb.fillStyle="#ff0000";fb.fillRect(0,0,10,10);
  out.push("filterChain="+px(fb,5,5));
  // Image smoothing: blended seam when enabled, hard
  // edge when disabled.
  var src=document.createElement("canvas");
  src.width=2;src.height=1;
  var sx=src.getContext("2d");
  sx.fillStyle="#000000";sx.fillRect(0,0,1,1);
  sx.fillStyle="#ffffff";sx.fillRect(1,0,1,1);
  var sm=mk(8,1);
  sm.drawImage(src,0,0,8,1);
  var seam=sm.getImageData(3,0,1,1).data;
  out.push("smoothing="+(seam[0]>0&&seam[0]<255)+"/"+
    sm.imageSmoothingEnabled);
  var sn=mk(8,1);
  sn.imageSmoothingEnabled=false;
  sn.drawImage(src,0,0,8,1);
  out.push("noSmoothing="+px(sn,3,0)+"/"+px(sn,4,0)+
    "/"+sn.imageSmoothingEnabled);
  return out.join("\n");
 "##,
    ),
    (
        "canvas-errors",
        r##"
  var out=[];
  var c=document.getElementById("c");
  var x=c.getContext("2d");
  function attempt(label,fn){
    try{var r=fn();out.push(label+"=ok/"+r);}
    catch(e){out.push(label+"="+e.name+":"+e.message);}
  }
  attempt("fillRectArgs",function(){x.fillRect(0,0,1);});
  attempt("moveToArgs",function(){x.moveTo(0);});
  attempt("arcArgs",function(){x.arc(0,0,1,0);});
  attempt("arcNeg",function(){x.arc(0,0,-1,0,1);});
  attempt("ellipseNeg",function(){
    x.ellipse(0,0,-1,1,0,0,1);});
  attempt("measureArgs",function(){x.measureText();});
  attempt("gradientArgs",function(){
    x.createLinearGradient(0,0,1);});
  attempt("drawArgs",function(){x.drawImage(c,0);});
  attempt("drawArgs4",function(){x.drawImage(c,0,0,1,1,2);});
  attempt("drawSrc",function(){
    x.drawImage(document.body,0,0);});
  attempt("fillRule",function(){
    x.beginPath();x.fill("bogus");});
  x.fillStyle="#ff0000";
  x.fillRect(0,0,NaN,2);x.fillRect(0,0,Infinity,2);
  x.fillRect("0","0","2","2");
  out.push("nonFinite="+x.getImageData(0,0,1,1).data[0]+"/"+
    x.getImageData(2,0,1,1).data[3]);
  x.beginPath();x.rect(4,0,2,2);x.fill("evenodd");
  out.push("evenodd="+x.getImageData(4,0,1,1).data[0]);
  var img=document.createElement("img");
  attempt("drawImg",function(){x.drawImage(img,0,0);});
  x.reset();
  out.push("reset="+[x.fillStyle,x.lineWidth,
    x.getImageData(0,0,1,1).data[3],c.width].join(","));
  return out.join("\n");
 "##,
    ),
];

const ASYNC: &[(&str, &str)] = &[
    (
        "message-port-delivery",
        r##"
  var ch=new MessageChannel();
  ch.port1.postMessage({n:1});
  ch.port1.postMessage("second");
  var seen=[];
  ch.port2.onmessage=function(e){
    seen.push("msg:"+JSON.stringify(e.data)+":"+
      (e instanceof MessageEvent)+":"+(e.target===ch.port2)+
      ":"+e.origin+":"+e.ports.length);
    if(seen.length===2){
      out.push(seen.join(","));
      var ch2=new MessageChannel();
      ch2.port2.addEventListener("message",function(e2){
        out.push("listener:"+e2.data);
      });
      ch2.port1.postMessage("via-listener");
      ch2.port2.start();
      var buf=new ArrayBuffer(4);
      new Uint8Array(buf)[0]=7;
      var ch3=new MessageChannel();
      ch3.port2.onmessage=function(e3){
        out.push("transfer:"+e3.data.byteLength+":"+
          new Uint8Array(e3.data)[0]+":sender="+buf.byteLength);
      };
      ch3.port1.postMessage(buf,[buf]);
    }
  };
  out.push("queued");
 "##,
    ),
    (
        "broadcast-delivery",
        r##"
  var a=new BroadcastChannel("async-room");
  var b=new BroadcastChannel("async-room");
  var other=new BroadcastChannel("async-other");
  a.onmessage=function(e){out.push("a:"+e.data);};
  b.addEventListener("message",function(e){
    out.push("b:"+e.data+":"+e.origin+":"+
      (e instanceof MessageEvent)+":"+(e.target===b));
  });
  other.onmessage=function(e){out.push("other:"+e.data);};
  a.postMessage("hello");
  queueMicrotask(function(){out.push("microtask");});
  setTimeout(function(){
    b.close();
    a.postMessage("again");
    setTimeout(function(){
      out.push("done");
      a.close();other.close();
    },0);
  },0);
 "##,
    ),
    (
        "canvas-to-blob",
        r##"
  var c=document.getElementById("c");
  var x=c.getContext("2d");
  x.fillStyle="#ff0000";x.fillRect(0,0,8,6);
  c.toBlob(function(blob){
    out.push("blob:"+(blob instanceof Blob)+":"+blob.type+
      ":size>0="+(blob.size>0));
    blob.arrayBuffer().then(function(buf){
      var bytes=new Uint8Array(buf);
      out.push("png:"+bytes[0]+","+bytes[1]+","+bytes[2]+
        ","+bytes[3]);
    });
  });
  c.toBlob(function(blob){
    out.push("blobJpeg:"+blob.type);
  },"image/jpeg",0.5);
 "##,
    ),
    (
        "worker-page-message",
        r##"
  var src="onmessage=function(e){postMessage({echo:e.data,"+
    "origin:e.origin,source:e.source===self,"+
    "isMsg:e instanceof MessageEvent,"+
    "targetSelf:e.target===self});};";
  var w=new Worker("data:text/javascript,"+
    encodeURIComponent(src),{name:"echo"});
  w.onmessage=function(e){
    out.push("reply:"+JSON.stringify(e.data)+":"+
      e.origin+":"+(e.source===w)+":"+
      (e instanceof MessageEvent)+":"+(e.target===w));
    w.terminate();
  };
  w.onerror=function(e){out.push("error:"+e.message);};
  w.postMessage({hello:"worker"});
  out.push("posted");
 "##,
    ),
];

#[test]
fn worker_canvas_sync_differential() {
    let (_g, mut realm) = realm();
    let mismatches = run_differential(&mut realm, SYNC, 0);
    report("sync", SYNC.len(), &mismatches);
}

#[test]
fn worker_canvas_async_differential() {
    let (_g, mut realm) = realm();
    let mismatches = run_differential(&mut realm, ASYNC, 1);
    report("async", ASYNC.len(), &mismatches);
}

/// Reset restores shape: console counts/groups and the
/// broadcast registry clear, interfaces stay installed.
#[test]
fn worker_canvas_reset_restores_shape() {
    let (_g, mut realm) = realm();
    tok_setup(&mut realm);
    realm.set_virtual_clock(false);
    let before = realm
        .eval_expr(
            "(function () { console.count('x'); \
             console.group('g'); \
             var bc = new BroadcastChannel('reset-room'); \
             bc.close(); \
             return typeof Worker + ',' + \
               typeof CanvasRenderingContext2D + ',' + \
               (document.createElement('canvas') \
                 .getContext('2d') instanceof \
                 CanvasRenderingContext2D); })()",
        )
        .expect("before reset");
    let _ = realm.take_console_lines();
    let _ = realm.eval_expr("__plutoResetStageL()");
    let after = realm
        .eval_expr(
            "(function () { console.count('x'); \
             console.log('after'); \
             return typeof Worker + ',' + \
               Object.keys(console).length; })()",
        )
        .expect("after reset");
    let lines = realm.take_console_lines();
    tok_teardown(&mut realm);
    assert_eq!(format!("{before:?}"), "String(\"function,function,true\")");
    assert_eq!(format!("{after:?}"), "String(\"function,22\")");
    assert_eq!(
        lines,
        vec![
            ("log".to_string(), "x: 1".to_string()),
            ("log".to_string(), "after".to_string()),
        ],
        "reset must clear counts and group indent"
    );
}

// ------------------------------------------------------------
// Worker-realm shape: the same dedicated-worker script in
// both engines (QuickJS worker thread, tok-js child
// process via the tok_worker_host example), reporting its
// realm shape back over postMessage.

const WORKER_SCRIPT: &str = r#"
function shape() {
  var out = [];
  out.push("self=" + (self === globalThis));
  out.push("absent=" + [typeof window, typeof document,
    typeof Worker, typeof HTMLCanvasElement,
    typeof CanvasRenderingContext2D, typeof TextMetrics,
    typeof OffscreenCanvas].join(","));
  out.push("scopes=" + typeof DedicatedWorkerGlobalScope +
    "/" + DedicatedWorkerGlobalScope.name + "/" +
    DedicatedWorkerGlobalScope.length + "/" +
    typeof WorkerGlobalScope + "/" +
    WorkerGlobalScope.name);
  out.push("instanceof=" +
    (self instanceof DedicatedWorkerGlobalScope) + "/" +
    (self instanceof WorkerGlobalScope) + "/" +
    (self instanceof EventTarget));
  try { new DedicatedWorkerGlobalScope(); out.push("illegal=no"); }
  catch (e) { out.push("illegal=" + e.name + ":" + e.message); }
  out.push("name=" + name);
  out.push("location=" + location.protocol + "/" +
    location.origin + "/" +
    (location instanceof WorkerLocation) + "/" +
    Object.prototype.toString.call(location) + "/keys=" +
    Object.keys(location).join(",") + "/hrefData=" +
    (location.href.indexOf("data:") === 0) + "/" +
    (String(location) === location.href));
  out.push("navigator=" + (typeof navigator.userAgent) + "/" +
    (navigator.userAgent.length > 0) + "/" +
    navigator.language + "/" +
    (navigator.hardwareConcurrency > 0) + "/" +
    navigator.onLine + "/" +
    (navigator instanceof WorkerNavigator) + "/" +
    Object.prototype.toString.call(navigator));
  out.push("console=" + Object.keys(console).sort().join(",") +
    "/" + Object.prototype.toString.call(console));
  console.log("worker log", { a: 1 });
  console.count("wc"); console.table([{ a: 1 }]);
  console.group("g"); console.warn("inner"); console.groupEnd();
  var ev = new MessageEvent("message",
    { data: 5, origin: "https://x.example" });
  out.push("messageEvent=" + ev.data + "/" + ev.origin + "/" +
    (ev instanceof MessageEvent) + "/" +
    (ev instanceof Event) + "/keys=" +
    Object.keys(ev).length + "/" + ev.ports.length);
  out.push("performance=" +
    (performance instanceof Performance) + "/" +
    Object.prototype.toString.call(performance) + "/" +
    (typeof performance.now()) + "/" +
    (performance.timeOrigin > 0));
  var t1 = performance.now();
  var mark = performance.mark("m1");
  out.push("mark=" + (mark instanceof PerformanceMark) + "/" +
    (mark instanceof PerformanceEntry) + "/" + mark.name +
    "/" + mark.entryType + "/keys=" +
    Object.keys(mark).length + "/" +
    performance.getEntriesByType("mark").length);
  performance.clearMarks();
  out.push("clearMarks=" +
    performance.getEntriesByType("mark").length + "/" +
    (performance.now() >= t1));
  out.push("observer=" + typeof PerformanceObserver + "/" +
    PerformanceObserver.supportedEntryTypes.join(",") +
    "/frozen=" +
    Object.isFrozen(PerformanceObserver.supportedEntryTypes));
  out.push("present=" + [typeof fetch, typeof URL,
    typeof Blob, typeof File, typeof URLSearchParams,
    typeof Headers, typeof Request, typeof Response,
    typeof MessageChannel, typeof MessagePort,
    typeof BroadcastChannel, typeof ImageData,
    typeof Path2D, typeof CanvasGradient,
    typeof CanvasPattern, typeof importScripts,
    typeof postMessage, typeof close,
    typeof addEventListener, typeof removeEventListener,
    typeof dispatchEvent, typeof setTimeout,
    typeof structuredClone, typeof crypto,
    typeof TextEncoder].join(","));
  out.push("handlers=" + typeof onmessage + "/" + onerror);
  return out.join("\n");
}
onmessage = function (e) {
  if (e.data === "shape") {
    postMessage(shape());
  } else {
    postMessage("echo:" + JSON.stringify(e.data) + ":" +
      e.origin + ":" + e.source + ":" +
      (e instanceof MessageEvent) + ":" +
      (e.target === self) + ":" +
      (e.currentTarget === self));
  }
};
"#;

fn worker_page_script() -> String {
    format!(
        "globalThis.__out = []; \
         var src = {WORKER_SCRIPT:?}; \
         var w = new Worker('data:text/javascript,' + \
           encodeURIComponent(src), {{ name: 'probe' }}); \
         globalThis.__w = w; \
         w.onmessage = function (e) {{ \
           __out.push(String(e.data)); \
           if (__out.length === 1) w.postMessage({{ n: 42 }}); \
         }}; \
         w.onerror = function (e) {{ \
           __out.push('error:' + e.message); }}; \
         w.postMessage('shape');"
    )
}

fn ensure_tok_worker_exe() {
    if std::env::var_os("PLUTO_TOK_WORKER_EXE").is_some() {
        return;
    }
    let exe = std::env::current_exe().expect("current exe");
    // Walk up from the test binary (deps/ or build/.../out/)
    // to the profile dir holding examples/tok_worker_host.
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

#[test]
fn worker_realm_shape_differential() {
    ensure_tok_worker_exe();
    let (_g, mut realm) = realm();
    let script = worker_page_script();
    let deadline = std::time::Duration::from_secs(25);

    // QuickJS worker thread.
    let mut tab = TabJs::new(&RealmConfig::default()).expect("quickjs tab");
    tab.set_dom_host(Box::new(diff_host()));
    tab.set_fetch_backend(std::sync::Arc::new(OriginBackend));
    tab.eval_script(&script, "worker-shape.js")
        .expect("quick worker script");
    let start = std::time::Instant::now();
    let quick = loop {
        let _ = tab.run_turn();
        let value = tab
            .eval_value("__out.length")
            .unwrap_or(JsValue::Number(0.0));
        if value == JsValue::Number(2.0) {
            break tab
                .eval_value("__out.join('\\n==\\n')")
                .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
        }
        assert!(
            start.elapsed() < deadline,
            "quick worker shape timed out: {:?}",
            tab.eval_value("__out.join('|')")
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    let _ = tab.eval_script("__w.terminate()", "term.js");

    // tok-js child-process worker.
    tok_setup(&mut realm);
    realm.set_virtual_clock(false);
    realm
        .eval(EvalKind::Classic, &script, "worker-shape.js")
        .expect("tok worker script");
    let start = std::time::Instant::now();
    let tok = loop {
        let _ = realm.run_turn();
        let value = realm
            .eval_expr("__out.length")
            .unwrap_or(JsValue::Number(0.0));
        if value == JsValue::Number(2.0) {
            break realm
                .eval_expr("__out.join('\\n==\\n')")
                .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
        }
        assert!(
            start.elapsed() < deadline,
            "tok worker shape timed out: {:?}",
            realm.eval_expr("__out.join('|')")
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    let _ = realm.eval_expr("__w.terminate()");
    tok_teardown(&mut realm);

    eprintln!("worker realm shape:\n{quick:?}");
    assert_eq!(format!("{quick:?}"), format!("{tok:?}"));
    let text = format!("{quick:?}");
    assert!(text.contains("instanceof=true/true/true"), "{text}");
    assert!(text.contains("echo:"), "{text}");
}

/// Worker error event + terminate shape, both engines.
#[test]
fn worker_error_and_terminate_differential() {
    ensure_tok_worker_exe();
    let (_g, mut realm) = realm();
    let script = "\
        globalThis.__out = []; \
        var boom = new Worker('data:text/javascript,' + \
          encodeURIComponent('throw new Error(\"kaboom\")')); \
        boom.onerror = function (e) { \
          __out.push('error:' + (e instanceof ErrorEvent) + \
            ':' + (e.message.indexOf('kaboom') >= 0) + ':' + \
            (e.target === boom)); }; \
        var slow = new Worker('data:text/javascript,' + \
          encodeURIComponent( \
            'onmessage=function(){postMessage(\"late\");};')); \
        slow.onmessage = function (e) { \
          __out.push('slow:' + e.data); }; \
        slow.terminate(); \
        slow.postMessage('go'); \
        __out.push('setup');";
    let deadline = std::time::Duration::from_secs(25);

    let mut tab = TabJs::new(&RealmConfig::default()).expect("quickjs tab");
    tab.set_dom_host(Box::new(diff_host()));
    tab.set_fetch_backend(std::sync::Arc::new(OriginBackend));
    tab.eval_script(script, "worker-error.js")
        .expect("quick worker error script");
    let start = std::time::Instant::now();
    let quick = loop {
        let _ = tab.run_turn();
        let value = tab
            .eval_value("__out.length")
            .unwrap_or(JsValue::Number(0.0));
        if value == JsValue::Number(2.0) {
            // Give a terminated worker a chance to wrongly
            // deliver, then read the final state.
            for _ in 0..20 {
                let _ = tab.run_turn();
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            break tab
                .eval_value("__out.join('|')")
                .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
        }
        assert!(
            start.elapsed() < deadline,
            "quick worker error timed out: {:?}",
            tab.eval_value("__out.join('|')")
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    };

    tok_setup(&mut realm);
    realm.set_virtual_clock(false);
    realm
        .eval(EvalKind::Classic, script, "worker-error.js")
        .expect("tok worker error script");
    let start = std::time::Instant::now();
    let tok = loop {
        let _ = realm.run_turn();
        let value = realm
            .eval_expr("__out.length")
            .unwrap_or(JsValue::Number(0.0));
        if value == JsValue::Number(2.0) {
            for _ in 0..20 {
                let _ = realm.run_turn();
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            break realm
                .eval_expr("__out.join('|')")
                .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
        }
        assert!(
            start.elapsed() < deadline,
            "tok worker error timed out: {:?}",
            realm.eval_expr("__out.join('|')")
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    tok_teardown(&mut realm);

    assert_eq!(format!("{quick:?}"), format!("{tok:?}"));
    assert!(
        format!("{quick:?}").contains("error:true:true:true"),
        "{quick:?}"
    );
}
