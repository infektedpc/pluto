//! Popover/dialog depth + FileSystemObserver +
//! SAB/Atomics round R21 differential tests (Erin
//! 2026-12-18 "continue to do rounds and rounds of
//! js api's"; beyond-100 list in
//! tok-js/docs/WEB-API-NEXT.md). One shared family
//! file (src/bindings/popover_fsobs_family.js,
//! QuickJS via api178.rs, tok-js prelude parts
//! 41/42/43/44/45). Popover stack/light-dismiss/Esc,
//! modal dialog stack/closedBy/backdrop, invoker
//! commands, view-transition pseudo styles,
//! same-realm OPFS observation records, shared
//! SharedArrayBuffer/Atomics (crossOriginIsolated
//! false, not shared across realms), structuredClone
//! depth, DevicePosture/Ink/handwriting honest
//! shape. Wasm SIMD/GC/atomics validate false in
//! both engines (probe asserted).

use std::sync::Mutex;

use pluto_js::{EvalKind, JsEngine, JsValue, RealmConfig, TabJs, TokJsRealm};

static LOCK: Mutex<()> = Mutex::new(());

fn realm() -> (std::sync::MutexGuard<'static, ()>, TokJsRealm) {
    let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    (guard, TokJsRealm::new().expect("claim tok-js realm"))
}

const DIFF_DOC: &str = "<!doctype html><html><head><title>Test Page</title></head><body><div id=a>hello</div></body></html>";

fn diff_host() -> pluto_js::bindings::test_host::TestHost {
    pluto_js::bindings::test_host::TestHost::from_html(DIFF_DOC)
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
        if request.url.ends_with("/w.js") {
            let _ = done.send(pluto_js::bindings::fetch::FetchCompletion {
                id: request.id,
                result: Ok(pluto_js::bindings::fetch::FetchResponse {
                    status: 200,
                    status_text: "OK".into(),
                    headers: vec![("content-type".into(), "text/javascript".into())],
                    body: WORKER_SCRIPT.as_bytes().to_vec(),
                    response_type: pluto_js::bindings::fetch::ResponseType::Basic,
                }),
            });
            return;
        }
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
    realm.reset_permissions_devices();
    realm.reset_popover_fsobs();
    realm.reset_file_payment();
    realm.reset_tail();
    realm.reset_webcodecs();
    realm.reset_devices();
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
        if let Ok(only) = std::env::var("DIFF_ONLY") {
            if only != *name {
                continue;
            }
        }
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
        eprintln!("popover_fsobs {label}: {total}/{total} identical");
        return;
    }
    let mut msg = format!("{} {label} mismatches of {total}:", mismatches.len());
    for (name, quick, tok) in mismatches {
        msg.push_str(&format!("\n--- {name}\nquick: {quick}\ntok:   {tok}"));
    }
    panic!("{msg}");
}
const DIFF_SCRIPTS: &[(&str, &str)] = &[
    (
        "presence-shape",
        r##"
 var names=["FileSystemObserver","FileSystemChangeRecord","ToggleEvent","CommandEvent","DevicePosture","Ink","InkPresenter","HandwritingRecognizer","HandwritingDrawing","HandwritingStroke","HandwritingRecognizerQueryResult","SharedArrayBuffer","ViewTransition"];
 var out=[];
 for(var i=0;i<names.length;i++){var c=globalThis[names[i]];out.push(names[i]+":"+(typeof c)+"/"+(c&&c.name)+"/"+(c&&c.length));}
 out.push("atomics:"+typeof Atomics+"/"+Object.prototype.toString.call(Atomics)+"/"+Object.getOwnPropertyNames(Atomics).sort().join(","));
 out.push("crossOriginIsolated:"+crossOriginIsolated);
 function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
 out.push("fsObsKeys:"+keys(FileSystemObserver.prototype));
 out.push("recordKeys:"+keys(FileSystemChangeRecord.prototype));
 out.push("sabKeys:"+keys(SharedArrayBuffer.prototype));
 out.push("vtKeys:"+keys(ViewTransition.prototype));
 out.push("postureKeys:"+keys(DevicePosture.prototype));
 out.push("inkKeys:"+keys(Ink.prototype)+"/"+keys(InkPresenter.prototype));
 out.push("hwKeys:"+keys(HandwritingStroke.prototype)+"/"+keys(HandwritingRecognizer.prototype));
 out.push("chains:"+(Object.getPrototypeOf(ToggleEvent.prototype)===Event.prototype)+"/"+(Object.getPrototypeOf(CommandEvent.prototype)===Event.prototype)+"/"+(Object.getPrototypeOf(DevicePosture.prototype)===EventTarget.prototype)+"/"+(Object.getPrototypeOf(SharedArrayBuffer.prototype)===Object.prototype));
 out.push("nav:"+(navigator.devicePosture instanceof DevicePosture)+"/"+navigator.devicePosture.type+"/"+navigator.devicePosture.onchange+"/"+(navigator.devicePosture===navigator.devicePosture)+"/"+(navigator.ink instanceof Ink)+"/"+(navigator.ink===navigator.ink)+"/"+typeof navigator.queryHandwritingRecognizer+"/"+typeof navigator.createHandwritingRecognizer);
 out.push("navOwn:"+navigator.hasOwnProperty("devicePosture")+"/"+navigator.hasOwnProperty("ink"));
 var gd=Object.getOwnPropertyDescriptor(globalThis,"FileSystemObserver");
 out.push("globalDesc:"+gd.enumerable+"/"+gd.writable+"/"+gd.configurable);
 var d=Object.getOwnPropertyDescriptor(HTMLElement.prototype,"showPopover");
 out.push("methodDesc:"+typeof d.value+"/"+d.enumerable+"/"+d.configurable+"/"+d.value.length+"/"+d.value.name);
 out.push("compression:"+typeof CompressionStream+"/"+typeof DecompressionStream+"/"+typeof URLPattern);
 return out.join(";");
"##,
    ),
    (
        "illegal-legal-ctors",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 var illegal=["FileSystemChangeRecord","DevicePosture","Ink","InkPresenter","HandwritingRecognizer","HandwritingDrawing","HandwritingRecognizerQueryResult","ViewTransition"];
 for(var i=0;i<illegal.length;i++){out.push(illegal[i]+":"+t(function(){return new globalThis[illegal[i]]();}));}
 out.push("fsObsNoCb:"+t(function(){return new FileSystemObserver();})+"|"+t(function(){return new FileSystemObserver(5);})+"|"+t(function(){return FileSystemObserver(function(){});}));
 var obs=new FileSystemObserver(function(){});
 out.push("fsObs:"+(obs instanceof FileSystemObserver)+"/"+Object.prototype.toString.call(obs));
 out.push("fsObsValidate:"+t(function(){return obs.observe({});})+"|"+t(function(){obs.unobserve({});})+"|"+t(function(){return obs.disconnect();return "ok";}));
 var te=new ToggleEvent("toggle",{oldState:"closed",newState:"open"});
 out.push("toggleEvent:"+[te.type,te.oldState,te.newState,te.source,te instanceof ToggleEvent,te instanceof Event,te.cancelable].join("/"));
 var src=document.createElement("button");
 var ce=new CommandEvent("command",{command:"--foo",source:src,cancelable:true});
 out.push("commandEvent:"+[ce.command,ce.source===src,ce.cancelable,ce instanceof CommandEvent].join("/"));
 out.push("eventValidate:"+t(function(){return new ToggleEvent("toggle",{source:{}});})+"|"+t(function(){return new CommandEvent("command",{source:5});}));
 return out.join(";");
"##,
    ),
    (
        "popover-basic",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 var d=document.createElement("div");document.body.appendChild(d);
 out.push("reflect0:"+d.popover);
 d.popover="manual";out.push("reflect1:"+d.popover+"/"+d.getAttribute("popover"));
 d.popover="bogus";out.push("reflect2:"+d.popover+"/"+d.getAttribute("popover"));
 d.popover=null;out.push("reflect3:"+d.popover+"/"+d.getAttribute("popover"));
 d.setAttribute("popover","");out.push("reflect4:"+d.popover);
 out.push("noAttr:"+t(function(){var e=document.createElement("div");document.body.appendChild(e);e.showPopover();return "ok";}));
 out.push("detached:"+t(function(){var e=document.createElement("div");e.setAttribute("popover","auto");e.showPopover();return "ok";}));
 var evs=[];
 d.addEventListener("beforetoggle",function(e){evs.push("before:"+e.oldState+"->"+e.newState+":"+e.cancelable+":"+(e instanceof ToggleEvent));});
 d.showPopover();
 out.push("open:"+d.matches(":popover-open")+"/"+d.matches("div:popover-open")+"/"+(document.querySelector(":popover-open")===d)+"/"+document.querySelectorAll(":popover-open").length+"/"+d.style.display);
 out.push("again:"+t(function(){d.showPopover();return "ok";}));
 out.push("toggleForceTrue:"+d.togglePopover(true)+"/"+d.matches(":popover-open"));
 out.push("hide:"+t(function(){d.hidePopover();return d.matches(":popover-open")+"/"+d.style.display;}));
 out.push("hideAgain:"+t(function(){d.hidePopover();return "ok";}));
 out.push("toggle:"+d.togglePopover()+"/"+d.matches(":popover-open")+"/"+d.togglePopover({force:false})+"/"+d.matches(":popover-open"));
 out.push("evs:"+evs.join(","));
 var c=document.createElement("div");c.setAttribute("popover","auto");document.body.appendChild(c);
 c.addEventListener("beforetoggle",function(e){if(e.newState==="open")e.preventDefault();});
 c.showPopover();
 out.push("canceled:"+c.matches(":popover-open"));
 out.push("sourceValidate:"+t(function(){d.showPopover({source:{}});return "ok";})+"|"+t(function(){d.showPopover(5);return "ok";}));
 return out.join(";");
"##,
    ),
    (
        "popover-stack-dismiss",
        r##"
 var out=[];
 function mk(mode){var e=document.createElement("div");e.setAttribute("popover",mode);document.body.appendChild(e);return e;}
 var a=mk("auto"),b=mk("auto"),m=mk("manual"),h=mk("hint");
 a.showPopover();out.push("a:"+a.matches(":popover-open"));
 b.showPopover();out.push("bClosesA:"+a.matches(":popover-open")+"/"+b.matches(":popover-open"));
 m.showPopover();out.push("manualKeeps:"+b.matches(":popover-open")+"/"+m.matches(":popover-open"));
 h.showPopover();out.push("hintKeepsAuto:"+b.matches(":popover-open")+"/"+h.matches(":popover-open"));
 var a2=mk("auto");a2.showPopover();
 out.push("autoClosesHintAndAuto:"+h.matches(":popover-open")+"/"+b.matches(":popover-open")+"/"+a2.matches(":popover-open")+"/"+m.matches(":popover-open"));
 document.body.dispatchEvent(new Event("click",{bubbles:true}));
 out.push("lightDismiss:"+a2.matches(":popover-open")+"/"+m.matches(":popover-open"));
 a.showPopover();
 document.dispatchEvent(new KeyboardEvent("keydown",{key:"Escape",bubbles:true}));
 out.push("esc:"+a.matches(":popover-open")+"/"+m.matches(":popover-open"));
 m.hidePopover();
 // Nested: source inside an open auto popover keeps it.
 var outer=mk("auto");var btn=document.createElement("button");outer.appendChild(btn);
 var inner=mk("auto");
 outer.showPopover();inner.showPopover({source:btn});
 out.push("nested:"+outer.matches(":popover-open")+"/"+inner.matches(":popover-open"));
 inner.hidePopover();outer.hidePopover();
 return out.join(";");
"##,
    ),
    (
        "dialog-basic",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 var dlg=document.createElement("dialog");document.body.appendChild(dlg);
 out.push("init:"+dlg.open+"/"+dlg.returnValue+"/"+dlg.closedBy);
 dlg.closedBy="any";out.push("closedBy:"+dlg.closedBy+"/"+dlg.getAttribute("closedby"));
 dlg.closedBy="bogus";out.push("closedByBogus:"+dlg.closedBy);
 dlg.removeAttribute("closedby");
 out.push("show:"+t(function(){dlg.show();return dlg.open+"/"+dlg.matches(":open")+"/"+dlg.matches(":modal");}));
 out.push("showAgain:"+t(function(){dlg.showModal();return "ok";}));
 dlg.close("rv1");out.push("close:"+dlg.open+"/"+dlg.returnValue);
 out.push("detached:"+t(function(){var x=document.createElement("dialog");x.showModal();return "ok";}));
 dlg.showModal();
 out.push("modal:"+dlg.open+"/"+dlg.matches(":modal")+"/"+dlg.matches(":open")+"/"+getComputedStyle(dlg,"::backdrop").display+"/"+getComputedStyle(dlg,"::backdrop").backgroundColor);
 var evs=[];dlg.addEventListener("cancel",function(e){evs.push("cancel:"+e.cancelable);});
 document.dispatchEvent(new KeyboardEvent("keydown",{key:"Escape",bubbles:true}));
 out.push("esc:"+dlg.open+"/"+evs.join(","));
 dlg.showModal();dlg.setAttribute("closedby","none");
 document.dispatchEvent(new KeyboardEvent("keydown",{key:"Escape",bubbles:true}));
 out.push("escNone:"+dlg.open);
 dlg.removeAttribute("closedby");
 out.push("requestClose:"+t(function(){dlg.requestClose("rv2");return dlg.open+"/"+dlg.returnValue;}));
 dlg.showModal();
 dlg.addEventListener("cancel",function(e){e.preventDefault();},{once:true});
 dlg.requestClose("rv3");
 out.push("cancelPrevented:"+dlg.open+"/"+dlg.returnValue);
 dlg.close();
 dlg.setAttribute("closedby","any");dlg.showModal();
 document.body.dispatchEvent(new Event("click",{bubbles:true}));
 out.push("backdropAny:"+dlg.open);
 return out.join(";");
"##,
    ),
    (
        "invoker-commands",
        r##"
 var out=[];
 var dlg=document.createElement("dialog");dlg.id="r21dlg";document.body.appendChild(dlg);
 var btn=document.createElement("button");btn.setAttribute("commandfor","r21dlg");btn.setAttribute("command","show-modal");document.body.appendChild(btn);
 out.push("reflect:"+btn.command+"/"+(btn.commandForElement===dlg));
 btn.dispatchEvent(new Event("click",{bubbles:true}));
 out.push("showModalCmd:"+dlg.open+"/"+dlg.matches(":modal"));
 var closeBtn=document.createElement("button");closeBtn.setAttribute("commandfor","r21dlg");closeBtn.setAttribute("command","close");closeBtn.value="done";dlg.appendChild(closeBtn);
 closeBtn.dispatchEvent(new Event("click",{bubbles:true}));
 out.push("closeCmd:"+dlg.open+"/"+dlg.returnValue);
 var pop=document.createElement("div");pop.id="r21pop";pop.setAttribute("popover","auto");document.body.appendChild(pop);
 var popBtn=document.createElement("button");popBtn.setAttribute("popovertarget","r21pop");document.body.appendChild(popBtn);
 out.push("popReflect:"+(popBtn.popoverTargetElement===pop)+"/"+popBtn.popoverTargetAction);
 popBtn.dispatchEvent(new Event("click",{bubbles:true}));
 out.push("popToggle:"+pop.matches(":popover-open"));
 popBtn.dispatchEvent(new Event("click",{bubbles:true}));
 out.push("popToggle2:"+pop.matches(":popover-open"));
 popBtn.setAttribute("popovertargetaction","show");
 popBtn.dispatchEvent(new Event("click",{bubbles:true}));
 popBtn.dispatchEvent(new Event("click",{bubbles:true}));
 out.push("popShow:"+pop.matches(":popover-open")+"/"+popBtn.popoverTargetAction);
 pop.hidePopover();
 var cmdBtn=document.createElement("button");cmdBtn.setAttribute("command","--custom");document.body.appendChild(cmdBtn);
 var seen=[];
 pop.addEventListener("command",function(e){seen.push(e.command+":"+(e.source===cmdBtn)+":"+(e instanceof CommandEvent));});
 cmdBtn.commandForElement=pop;
 out.push("setterReflect:"+cmdBtn.getAttribute("commandfor")+"/"+(cmdBtn.commandForElement===pop));
 cmdBtn.dispatchEvent(new Event("click",{bubbles:true}));
 out.push("customCmd:"+seen.join(",")+"/"+pop.matches(":popover-open"));
 pop.addEventListener("command",function(e){e.preventDefault();},{once:true});
 var togBtn=document.createElement("button");togBtn.setAttribute("command","toggle-popover");togBtn.commandForElement=pop;document.body.appendChild(togBtn);
 togBtn.dispatchEvent(new Event("click",{bubbles:true}));
 out.push("cmdCanceled:"+pop.matches(":popover-open"));
 // form method=dialog
 var dlg2=document.createElement("dialog");document.body.appendChild(dlg2);
 dlg2.innerHTML="<form method='dialog'><button value='yes'>OK</button></form>";
 dlg2.showModal();
 var submit=dlg2.querySelector("button");
 submit.dispatchEvent(new Event("click",{bubbles:true}));
 out.push("formDialog:"+dlg2.open+"/"+dlg2.returnValue);
 var interestBtn=document.createElement("button");interestBtn.setAttribute("interestfor","r21pop");document.body.appendChild(interestBtn);
 out.push("interestReflect:"+(interestBtn.interestForElement===pop));
 return out.join(";");
"##,
    ),
    (
        "sab-atomics",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 var s=new SharedArrayBuffer(8);
 out.push("sab:"+s.byteLength+"/"+s.maxByteLength+"/"+s.growable+"/"+(s instanceof SharedArrayBuffer)+"/"+(s instanceof ArrayBuffer)+"/"+Object.prototype.toString.call(s));
 var v=new Int32Array(s);v[0]=7;
 out.push("view:"+v.length+"/"+v[0]+"/"+(v.buffer===s));
 var g=new SharedArrayBuffer(8,{maxByteLength:16});
 var gv=new Int32Array(g);gv[1]=9;g.grow(16);
 out.push("grow:"+g.byteLength+"/"+g.maxByteLength+"/"+g.growable+"/"+gv[1]);
 out.push("growBad:"+t(function(){g.grow(4);return "ok";})+"|"+t(function(){s.grow(16);return "ok";})+"|"+t(function(){return new SharedArrayBuffer(-1);})+"|"+t(function(){return SharedArrayBuffer(8);}));
 var sl=s.slice(0,4);out.push("slice:"+sl.byteLength+"/"+new Int32Array(sl)[0]+"/"+(sl instanceof SharedArrayBuffer));
 var a=new Int32Array(new SharedArrayBuffer(8));
 out.push("ops:"+[Atomics.store(a,0,3),Atomics.add(a,0,2),Atomics.sub(a,0,1),Atomics.and(a,0,6),Atomics.or(a,0,8),Atomics.xor(a,0,3),Atomics.load(a,0),Atomics.exchange(a,0,20),Atomics.compareExchange(a,0,20,21),Atomics.compareExchange(a,0,20,22),Atomics.load(a,0)].join(","));
 out.push("lockFree:"+Atomics.isLockFree(1)+"/"+Atomics.isLockFree(2)+"/"+Atomics.isLockFree(4)+"/"+Atomics.isLockFree(8)+"/"+Atomics.isLockFree(3));
 out.push("validate:"+t(function(){return Atomics.add(new Float64Array(1),0,1);})+"|"+t(function(){return Atomics.add(a,5,1);})+"|"+t(function(){return Atomics.add(a,0,1n);})+"|"+t(function(){return Atomics.wait(new Int16Array(1),0,0);}));
 out.push("waitMain:"+t(function(){return Atomics.wait(a,0,21,0);}));
 var wa=Atomics.waitAsync(a,0,999,0);
 out.push("waitAsyncNotEqual:"+wa.async+"/"+wa.value);
 var big=new BigInt64Array(new SharedArrayBuffer(8));
 out.push("bigint:"+Atomics.store(big,0,5n)+"/"+Atomics.add(big,0,2n)+"/"+Atomics.load(big,0));
 out.push("notifyNone:"+Atomics.notify(a,0));
 return out.join(";");
"##,
    ),
    (
        "structured-clone-depth",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 var o={a:1};o.self=o;var m=new Map([[o,2]]);
 var c=structuredClone({o:o,m:m,d:new Date(5),r:/x/gi,e:new Error("hi",{cause:42}),b:10n,u:new Uint8Array([1,2]),s:new Set([3])});
 out.push("basic:"+(c.o.self===c.o)+"/"+c.m.get(c.o)+"/"+c.d.getTime()+"/"+c.r.source+"/"+c.e.message+"/"+c.e.cause+"/"+c.b+"/"+c.u[1]+"/"+c.s.has(3));
 var buf=new ArrayBuffer(4);new Uint8Array(buf)[0]=9;
 var view=new Uint8Array(buf,1,2);
 var cv=structuredClone({buf:buf,view:view});
 out.push("viewSharing:"+(cv.view.buffer===cv.buf)+"/"+cv.view.byteOffset+"/"+cv.view.length+"/"+new Uint8Array(cv.buf)[0]);
 var tbuf=new ArrayBuffer(4);
 var tc=structuredClone(tbuf,{transfer:[tbuf]});
 out.push("transfer:"+tc.byteLength+"/"+tbuf.byteLength+"/"+tbuf.detached);
 out.push("transferBad:"+t(function(){return structuredClone({}, {transfer:[{}]});})+"|"+t(function(){var b=new ArrayBuffer(1);return structuredClone(b,{transfer:[b,b]});}));
 var blob=structuredClone(new Blob(["hi"],{type:"text/plain"}));
 out.push("blob:"+(blob instanceof Blob)+"/"+blob.size+"/"+blob.type);
 var file=structuredClone(new File(["hi"],"a.txt",{type:"text/plain",lastModified:5}));
 out.push("file:"+(file instanceof File)+"/"+file.name+"/"+file.size+"/"+file.lastModified);
 var id=new ImageData(2,1);id.data[0]=9;
 var cid=structuredClone(id);
 out.push("imageData:"+(cid instanceof ImageData)+"/"+cid.width+"/"+cid.data[0]+"/"+(cid.data!==id.data));
 out.push("boxed:"+typeof structuredClone(new Number(5))+"/"+structuredClone(new Number(5)).valueOf()+"/"+structuredClone(new String("x")).valueOf()+"/"+structuredClone(new Boolean(true)).valueOf());
 var sab=new SharedArrayBuffer(4);new Int32Array(sab)[0]=42;
 var csab=structuredClone(sab);
 out.push("sabClone:"+(csab instanceof SharedArrayBuffer)+"/"+new Int32Array(csab)[0]);
 new Int32Array(csab)[0]=43;
 out.push("sabShared:"+new Int32Array(sab)[0]);
 out.push("errors:"+t(function(){return structuredClone(function(){});})+"|"+t(function(){return structuredClone(document.body);})+"|"+t(function(){return structuredClone(Symbol("x"));})+"|"+t(function(){return structuredClone(new WeakMap());}));
 var sparse=[1,,3];var cs=structuredClone(sparse);
 out.push("sparse:"+cs.length+"/"+(1 in cs)+"/"+cs[1]);
 out.push("domExc:"+structuredClone(new DOMException("m","AbortError")).name);
 return out.join(";");
"##,
    ),
    (
        "posture-ink-handwriting",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("posture:"+navigator.devicePosture.type+"/"+(navigator.devicePosture instanceof EventTarget)+"/"+Object.prototype.toString.call(navigator.devicePosture));
 out.push("matchMedia:"+matchMedia("(device-posture: continuous)").matches+"/"+matchMedia("(device-posture: folded)").matches+"/"+matchMedia("(device-posture: continuous)").media);
 out.push("ink:"+(navigator.ink instanceof Ink)+"/"+Object.prototype.toString.call(navigator.ink));
 var stroke=new HandwritingStroke();
 stroke.addPoint({x:1,y:2,t:3});stroke.addPoint({x:4,y:5});
 out.push("stroke:"+JSON.stringify(stroke.getPoints()));
 stroke.clear();out.push("strokeClear:"+stroke.getPoints().length);
 out.push("strokeValidate:"+t(function(){stroke.addPoint({x:"a",y:1});})+"|"+t(function(){stroke.addPoint(5);}));
 out.push("hwValidate:"+t(function(){return navigator.queryHandwritingRecognizer();})+"|"+t(function(){return navigator.queryHandwritingRecognizer({languages:"en"});})+"|"+t(function(){return navigator.createHandwritingRecognizer(5);}));
 return out.join(";");
"##,
    ),
    (
        "vt-pseudo-sync",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("inactive:"+getComputedStyle(document.documentElement,"::view-transition").display+"/"+getComputedStyle(document.documentElement,"::view-transition-old(root)").display+"/"+document.activeViewTransition);
 out.push("validate:"+t(function(){return document.startViewTransition({update:5});})+"|"+t(function(){return document.startViewTransition({types:"x"});}));
 out.push("wasmProbe:"+WebAssembly.validate(new Uint8Array([0,97,115,109,1,0,0,0,1,5,1,96,0,1,123,3,2,1,0,10,9,1,7,0,253,12,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,11]))+"/"+WebAssembly.validate(new Uint8Array([0,97,115,109,1,0,0,0,1,4,1,95,0,0]))+"/"+t(function(){return new WebAssembly.Memory({initial:1,maximum:2,shared:true});}));
 return out.join(";");
"##,
    ),


];

const DIFF_ASYNC_SCRIPTS: &[(&str, &str)] = &[
    (
        "popover-dialog-events",
        r##"
 var d=document.createElement("div");d.setAttribute("popover","auto");document.body.appendChild(d);
 var evs=[];
 d.addEventListener("beforetoggle",function(e){evs.push("before:"+e.oldState+"->"+e.newState);});
 d.addEventListener("toggle",function(e){evs.push("toggle:"+e.oldState+"->"+e.newState);});
 d.showPopover();
 out.push("sync:"+evs.join(","));
 setTimeout(function(){
   out.push("afterShow:"+evs.join(","));
   d.hidePopover();
   setTimeout(function(){out.push("afterHide:"+evs.join(","));},10);
 },10);
 var dlg=document.createElement("dialog");document.body.appendChild(dlg);
 dlg.addEventListener("close",function(){out.push("closeEvent:rv="+dlg.returnValue);});
 dlg.showModal();dlg.close("x");
 out.push("closeSync:open="+dlg.open);
"##,
    ),
    (
        "fsobserver-records",
        r##"
 function fmt(records){return records.map(function(r){return r.type+":"+r.relativePathComponents.join("/")+(r.relativePathMovedFrom?("<-"+r.relativePathMovedFrom.join("/")):"")+":"+(r.changedHandle?r.changedHandle.kind+"/"+r.changedHandle.name:"null");}).join(",");}
 navigator.storage.getDirectory().then(function(root){
   var seen=[];
   var obs=new FileSystemObserver(function(records,observer){
     seen.push(fmt(records)+":sameObs="+(observer===obs));
   });
   return obs.observe(root,{recursive:true}).then(function(){
     out.push("observing");
     return root.getDirectoryHandle("r21dir",{create:true});
   }).then(function(dir){
     return dir.getFileHandle("a.txt",{create:true});
   }).then(function(file){
     return file.createWritable().then(function(w){
       return w.write("hello").then(function(){return w.close();});
     }).then(function(){return file;});
   }).then(function(file){
     return file.move("b.txt");
   }).then(function(){
     return root.removeEntry("r21dir",{recursive:true});
   }).then(function(){
     return new Promise(function(res){setTimeout(res,60);});
   }).then(function(){
     obs.disconnect();
     out.push("records:"+seen.join(" | "));
   });
 }).then(function(){out.push("done");},function(e){out.push("reject:"+e.name+":"+e.message);});
"##,
    ),
    (
        "fsobserver-scope",
        r##"
 function fmt(records){return records.map(function(r){return r.type+":"+r.relativePathComponents.join("/");}).join(",");}
 navigator.storage.getDirectory().then(function(root){
   return root.getDirectoryHandle("r21scope",{create:true}).then(function(dir){
     var seen=[];
     var obs=new FileSystemObserver(function(records){seen.push(fmt(records));});
     return obs.observe(dir).then(function(){
       return dir.getDirectoryHandle("sub",{create:true});
     }).then(function(sub){
       return sub.getFileHandle("deep.txt",{create:true});
     }).then(function(){
       return dir.getFileHandle("top.txt",{create:true});
     }).then(function(){
       return new Promise(function(res){setTimeout(res,60);});
     }).then(function(){
       out.push("nonRecursive:"+seen.join(" | "));
       obs.unobserve(dir);
       return dir.getFileHandle("after.txt",{create:true});
     }).then(function(){
       return new Promise(function(res){setTimeout(res,60);});
     }).then(function(){
       out.push("afterUnobserve:"+seen.join(" | "));
       obs.disconnect();
       return root.removeEntry("r21scope",{recursive:true});
     });
   });
 }).then(function(){out.push("done");},function(e){out.push("reject:"+e.name+":"+e.message);});
"##,
    ),
    (
        "fsobserver-errored-validate",
        r##"
 function fmt(records){return records.map(function(r){return r.type+":"+r.relativePathComponents.join("/");}).join(",");}
 navigator.storage.getDirectory().then(function(root){
   return root.getDirectoryHandle("r21gone",{create:true}).then(function(dir){
     var seen=[];
     var obs=new FileSystemObserver(function(records){seen.push(fmt(records));});
     return obs.observe(dir,{recursive:true}).then(function(){
       return root.removeEntry("r21gone",{recursive:true});
     }).then(function(){
       return new Promise(function(res){setTimeout(res,60);});
     }).then(function(){
       out.push("errored:"+seen.join(" | "));
       obs.disconnect();
     });
   }).then(function(){
     return root.getFileHandle("r21file.txt",{create:true});
   }).then(function(file){
     var obs2=new FileSystemObserver(function(){});
     return obs2.observe(file,{recursive:true}).then(function(){
       out.push("recursiveFile:resolve");
     },function(e){out.push("recursiveFile:reject:"+e.name);}).then(function(){
       return obs2.observe(file);
     }).then(function(){
       out.push("observeFile:resolve");
       obs2.disconnect();
       return root.removeEntry("r21file.txt");
     });
   });
 }).then(function(){out.push("done");},function(e){out.push("reject:"+e.name+":"+e.message);});
"##,
    ),
    (
        "view-transition-async",
        r##"
 var order=[];
 var vt=document.startViewTransition(function(){order.push("update");});
 out.push("active:"+(document.activeViewTransition===vt)+"/"+(vt instanceof ViewTransition)+"/"+vt.types.size);
 vt.types.add("slide");
 out.push("types:"+vt.types.has("slide")+"/"+vt.types.size);
 vt.updateCallbackDone.then(function(){order.push("updateDone");});
 vt.ready.then(function(){
   order.push("ready");
   out.push("pseudoDuring:"+getComputedStyle(document.documentElement,"::view-transition").display+"/"+getComputedStyle(document.documentElement,"::view-transition-old(root)").animationName+"/"+getComputedStyle(document.documentElement,"::view-transition-new(root)").animationName+"/"+getComputedStyle(document.documentElement,"::view-transition-group(root)").display);
 },function(e){order.push("readyReject:"+e.name);});
 vt.finished.then(function(){
   order.push("finished");
   out.push("order:"+order.join(","));
   out.push("activeAfter:"+document.activeViewTransition);
   out.push("pseudoAfter:"+getComputedStyle(document.documentElement,"::view-transition").display);
   var vt2=document.startViewTransition(function(){out.push("vt2update");});
   vt2.skipTransition();
   vt2.ready.then(function(){out.push("vt2ready:resolve");},function(e){out.push("vt2ready:reject:"+e.name);});
   vt2.finished.then(function(){out.push("vt2finished:resolve");},function(e){out.push("vt2finished:reject:"+e.name);});
   vt2.updateCallbackDone.then(function(){out.push("vt2updateDone:resolve");});
 });
"##,
    ),
    (
        "atomics-ink-handwriting-async",
        r##"
 var a=new Int32Array(new SharedArrayBuffer(8));
 var wa=Atomics.waitAsync(a,0,0,1000);
 out.push("waitAsync:"+wa.async+"/"+typeof wa.value.then);
 wa.value.then(function(r){out.push("waitAsyncResult:"+r);});
 setTimeout(function(){out.push("notify:"+Atomics.notify(a,0,1));},10);
 var b=new Int32Array(new SharedArrayBuffer(8));
 var wb=Atomics.waitAsync(b,0,0,20);
 wb.value.then(function(r){out.push("waitAsyncTimeout:"+r);});
 navigator.ink.requestPresenter({presentationArea:document.body}).then(function(){out.push("ink:resolve");},function(e){out.push("ink:reject:"+e.name);});
 navigator.ink.requestPresenter({presentationArea:{}}).then(function(){out.push("inkBad:resolve");},function(e){out.push("inkBad:reject:"+e.name);});
 navigator.queryHandwritingRecognizer({languages:["en"]}).then(function(r){out.push("hwQuery:"+r);},function(e){out.push("hwQuery:reject:"+e.name);});
 navigator.createHandwritingRecognizer({languages:["en"]}).then(function(){out.push("hwCreate:resolve");},function(e){out.push("hwCreate:reject:"+e.name);});
"##,
    ),
    (
        "clone-crypto-handle",
        r##"
 crypto.subtle.generateKey({name:"HMAC",hash:"SHA-256"},true,["sign","verify"]).then(function(k){
   var c=structuredClone(k);
   out.push("keyClone:"+(c instanceof CryptoKey)+"/"+(c!==k)+"/"+c.type+"/"+c.algorithm.name+"/"+c.usages.join(","));
   return crypto.subtle.sign("HMAC",c,new TextEncoder().encode("hi"));
 }).then(function(sig){
   out.push("keyCloneSign:"+sig.byteLength);
 },function(e){out.push("key:reject:"+e.name+":"+e.message);});
 navigator.storage.getDirectory().then(function(root){
   return root.getFileHandle("r21clone.txt",{create:true}).then(function(file){
     var c=structuredClone(file);
     out.push("handleClone:"+(c instanceof FileSystemFileHandle)+"/"+(c!==file)+"/"+c.name+"/"+c.kind);
     return c.isSameEntry(file).then(function(same){
       out.push("handleSame:"+same);
       return root.removeEntry("r21clone.txt");
     });
   });
 }).then(function(){out.push("done");},function(e){out.push("reject:"+e.name+":"+e.message);});
"##,
    ),

    (
        "interest-invoker",
        r##"
 var pop=document.createElement("div");pop.id="r21interest";pop.setAttribute("popover","hint");document.body.appendChild(pop);
 var btn=document.createElement("button");btn.setAttribute("interestfor","r21interest");document.body.appendChild(btn);
 btn.dispatchEvent(new Event("mouseover",{bubbles:true}));
 out.push("immediate:"+pop.matches(":popover-open"));
 setTimeout(function(){
   out.push("afterDelay:"+pop.matches(":popover-open"));
   btn.dispatchEvent(new Event("mouseout",{bubbles:true}));
   setTimeout(function(){
     out.push("afterLose:"+pop.matches(":popover-open"));
   },700);
 },700);
"##,
    ),
];

const WORKER_SCRIPT: &str = r##"
onmessage = function (e) {
  var out = [];
  var names = ["ToggleEvent","CommandEvent","ViewTransition","DevicePosture","Ink","InkPresenter","HandwritingRecognizer","HandwritingStroke","FileSystemObserver","FileSystemChangeRecord","SharedArrayBuffer"];
  for (var i = 0; i < names.length; i++) {
    out.push(names[i] + "=" + typeof globalThis[names[i]]);
  }
  out.push("atomics=" + typeof Atomics);
  out.push("crossOriginIsolated=" + crossOriginIsolated);
  out.push("navPosture=" + typeof navigator.devicePosture);
  out.push("navInk=" + typeof navigator.ink);
  var a = new Int32Array(new SharedArrayBuffer(8));
  out.push("atomicsOps=" + Atomics.add(a, 0, 5) + "/" + Atomics.load(a, 0));
  out.push("clone=" + structuredClone({x: [1, 2]}).x[1]);
  navigator.storage.getDirectory().then(function (root) {
    var seen = [];
    var obs = new FileSystemObserver(function (records) {
      seen.push(records.map(function (r) {
        return r.type + ":" + r.relativePathComponents.join("/");
      }).join(","));
    });
    return obs.observe(root, {recursive: true}).then(function () {
      return root.getFileHandle("r21worker.txt", {create: true});
    }).then(function () {
      return new Promise(function (res) { setTimeout(res, 60); });
    }).then(function () {
      obs.disconnect();
      out.push("fsObs=" + seen.join(" | "));
      return root.removeEntry("r21worker.txt");
    });
  }).then(function () {
    postMessage(out.join("\n"));
  }, function (err) {
    out.push("fsObsReject=" + err.name + ":" + err.message);
    postMessage(out.join("\n"));
  });
};
"##;

const WORKER_PAGE_SCRIPT: &str = r##"
globalThis.__r = 'pending'; globalThis.__err = '';
var w = new Worker('/w.js');
w.onmessage = function (e) {
  globalThis.__r = String(e.data);
  w.terminate();
};
w.onerror = function (e) {
  globalThis.__err = 'worker-error:' + e.message;
  globalThis.__r = 'error:' + e.message;
};
w.postMessage('go');
"##;

fn worker_exe() {
    if std::env::var_os("PLUTO_TOK_WORKER_EXE").is_some() {
        return;
    }
    let current = std::env::current_exe().expect("current exe");
    let exe = current
        .ancestors()
        .find(|dir| {
            dir.file_name()
                .is_some_and(|name| name == "debug" || name == "release")
        })
        .map(|profile| profile.join("examples").join("tok_worker_host"))
        .expect("example path");
    assert!(
        exe.exists(),
        "tok_worker_host example not built at {}; run: \
         cargo build -p pluto-js --features tok-js --example tok_worker_host",
        exe.display()
    );
    // SAFETY: single-threaded test setup before any spawn.
    unsafe { std::env::set_var("PLUTO_TOK_WORKER_EXE", &exe) };
}

#[test]
fn popover_fsobs_differential() {
    let (_guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, DIFF_SCRIPTS, 0);
    report("sync", DIFF_SCRIPTS.len(), &mismatches);
}

#[test]
fn popover_fsobs_async_differential() {
    let (_guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, DIFF_ASYNC_SCRIPTS, 1);
    report("async", DIFF_ASYNC_SCRIPTS.len(), &mismatches);
}

#[test]
fn popover_fsobs_worker_differential() {
    worker_exe();
    let (_guard, mut realm) = realm();
    let quick = {
        let mut tab = TabJs::new(&RealmConfig::default()).expect("quickjs tab");
        tab.set_dom_host(Box::new(diff_host()));
        tab.set_fetch_backend(std::sync::Arc::new(OriginBackend));
        let _ = tab.eval_script(WORKER_PAGE_SCRIPT, "diff.js");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(25);
        loop {
            let value = tab
                .eval_value("String(globalThis.__r)")
                .unwrap_or_else(|e| JsValue::String(format!("{e}")));
            if let JsValue::String(text) = &value {
                if text != "pending" {
                    break text.clone();
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "quick worker timed out"
            );
            let _ = tab.run_turn();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    };
    tok_setup(&mut realm);
    realm.set_virtual_clock(false);
    let _ = realm.eval(EvalKind::Classic, WORKER_PAGE_SCRIPT, "diff.js");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(25);
    let tok = loop {
        let value = realm
            .eval_expr("String(globalThis.__r)")
            .unwrap_or_else(|e| JsValue::String(format!("{e}")));
        if let JsValue::String(text) = &value {
            if text != "pending" {
                break text.clone();
            }
        }
        assert!(std::time::Instant::now() < deadline, "tok worker timed out");
        let _ = realm.run_turn();
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    tok_teardown(&mut realm);
    assert_eq!(quick, tok, "worker differential mismatch");
    eprintln!("popover_fsobs worker: 1/1 identical");
}

#[test]
fn popover_fsobs_reset_restores_shape() {
    let (_guard, mut realm) = realm();
    let script = r##"
 var out=[];
 var d=document.createElement("div");d.setAttribute("popover","auto");document.body.appendChild(d);
 d.showPopover();
 var obs=new FileSystemObserver(function(){});
 out.push(d.matches(":popover-open")+"/"+typeof SharedArrayBuffer+"/"+(obs instanceof FileSystemObserver)+"/"+navigator.devicePosture.type);
 return out.join(";");
"##;
    let quick = diff_quick(script);
    let tok = diff_tok(&mut realm, script);
    assert_eq!(quick, tok);
    let tok2 = diff_tok(&mut realm, script);
    assert_eq!(quick, tok2);
    eprintln!("popover_fsobs reset: 1/1 identical");
}
