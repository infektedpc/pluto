//! Long-tail round R17 differential tests (Erin
//! 2026-12-18 "continue to do rounds and rounds of
//! js api's"; ranking + audit in tok-js/docs/
//! WEB-API-NEXT.md rows 88-100). One shared family
//! file (src/bindings/tail_family.js, QuickJS via
//! api178.rs, tok-js prelude parts 29/30/31 split
//! for bytecode budget). No QUIC/OTP host exists, so
//! those assert honest rejection; Stage 1C hides
//! IdleDetector/EyeDropper/DocumentPictureInPicture/
//! WebGPU entirely (presence was a dead-end trap).
//! Intl moved to intl_family.js (2026-12-29, tok-js
//! runtime/intl.js verbatim + __tokUsing* disposal
//! helpers; QuickJS via api178.rs last, tok-js prelude
//! parts 49/50/51/52): scheduler, locks, trusted
//! types, sanitizer, FileReaderSync and Intl assert
//! real behaviour identical in both engines, and a
//! tok-only test pins `using`/`await using` syntax
//! (QuickJS cannot parse it yet).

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
    realm.reset_file_payment();
    realm.reset_tail();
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
        eprintln!("tail {label}: {total}/{total} identical");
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
 var names=["TrustedTypePolicyFactory","TrustedTypePolicy","TrustedHTML","TrustedScript","TrustedScriptURL","Sanitizer","ReportingObserver","Report","ReportBody","DeprecationReportBody","InterventionReportBody","CrashReportBody","WebTransport","WebTransportError","WebTransportDatagramDuplexStream","WebTransportBidirectionalStream","WebTransportReceiveStream","WebTransportSendStream","Scheduler","TaskController","TaskSignal","TaskPriorityChangeEvent","LockManager","Lock","Scheduling","IdleDetector","EyeDropper","CloseEvent","ProgressEvent","SubmitEvent","FormDataEvent","BeforeUnloadEvent","HashChangeEvent","PopStateEvent","PageTransitionEvent","StorageEvent","SecurityPolicyViolationEvent","OTPCredential","DigitalCredential","IdentityCredential","GPU","GPUAdapter","GPUDevice","GPUBuffer","GPUCanvasContext","GPUUncapturedErrorEvent","DocumentPictureInPicture","ViewTransition","PerformancePaintTiming","LargestContentfulPaint","LayoutShift","PerformanceEventTiming","PerformanceLongTaskTiming","TaskAttributionTiming","PerformanceElementTiming","PerformanceServerTiming","PerformanceTiming","PerformanceNavigation","PerformanceMemory"];
 var out=[];
 for(var i=0;i<names.length;i++){var c=globalThis[names[i]];out.push(names[i]+":"+typeof c+"/"+(c&&c.name)+"/"+(c&&c.length));}
 out.push("absent:"+typeof FileReaderSync);
 out.push("singletons:"+Object.prototype.toString.call(trustedTypes)+"/"+(trustedTypes instanceof TrustedTypePolicyFactory)+"/"+Object.prototype.toString.call(scheduler)+"/"+(scheduler instanceof Scheduler)+"/"+Object.prototype.toString.call(navigator.locks)+"/"+(navigator.locks instanceof LockManager)+"/"+Object.prototype.toString.call(navigator.scheduling)+"/"+(navigator.scheduling instanceof Scheduling));
 // Stage 1C: hidden dead ends (names list above pins
 // IdleDetector/EyeDropper/GPU*/DocumentPictureInPicture
 // as undefined).
 out.push("hidden:"+typeof navigator.gpu+"/"+("gpu" in navigator)+"/"+typeof documentPictureInPicture+"/"+("documentPictureInPicture" in globalThis));
 out.push("ownKeys:"+Object.keys(scheduler).length+"/"+Object.keys(navigator.locks).length+"/"+Object.keys(navigator).indexOf("locks"));
 var gd=Object.getOwnPropertyDescriptor(globalThis,"Sanitizer");
 out.push("globalDesc:"+gd.enumerable+"/"+gd.writable+"/"+gd.configurable);
 out.push("methods:"+typeof Element.prototype.setHTML+"/"+typeof Element.prototype.setHTMLUnsafe+"/"+typeof Document.parseHTML+"/"+typeof Document.parseHTMLUnsafe+"/"+typeof document.startViewTransition+"/"+document.activeViewTransition);
 out.push("supported:"+PerformanceObserver.supportedEntryTypes.join(","));
 out.push("perfLegacy:"+Object.prototype.toString.call(performance.timing)+"/"+(performance.timing instanceof PerformanceTiming)+"/"+(performance.timing.navigationStart>0)+"/"+performance.timing.loadEventEnd+"/"+Object.prototype.toString.call(performance.navigation)+"/"+performance.navigation.type+"/"+performance.navigation.redirectCount+"/"+typeof performance.memory);
 return out.join(";");
"##,
    ),
    (
        "trusted-types",
        r##"
 function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("proto:"+keys(TrustedTypePolicyFactory.prototype)+"/"+keys(TrustedTypePolicy.prototype)+"/"+keys(TrustedHTML.prototype));
 var p=trustedTypes.createPolicy("mypolicy",{createHTML:function(s){return "<b>"+s+"</b>";},createScriptURL:function(s){return s;}});
 out.push("policy:"+p.name+"/"+(p instanceof TrustedTypePolicy)+"/"+Object.prototype.toString.call(p));
 var h=p.createHTML("hi");
 out.push("html:"+(h instanceof TrustedHTML)+"/"+String(h)+"/"+h.toJSON()+"/"+trustedTypes.isHTML(h)+"/"+trustedTypes.isScript(h)+"/"+trustedTypes.isHTML("<b>hi</b>"));
 var u=p.createScriptURL("https://example.com/x.js");
 out.push("url:"+(u instanceof TrustedScriptURL)+"/"+String(u)+"/"+trustedTypes.isScriptURL(u));
 out.push("missingRule:"+t(function(){return p.createScript("x");}));
 out.push("duplicate:"+t(function(){return trustedTypes.createPolicy("mypolicy",{});}));
 out.push("emptyName:"+t(function(){return trustedTypes.createPolicy("",{});}));
 out.push("badRule:"+t(function(){return trustedTypes.createPolicy("other",{createHTML:3});}));
 var nullPolicy=trustedTypes.createPolicy("nuller",{createHTML:function(){return null;}});
 out.push("nullRule:"+t(function(){return nullPolicy.createHTML("x");}));
 out.push("default:"+trustedTypes.defaultPolicy);
 var def=trustedTypes.createPolicy("default",{createHTML:function(s){return s;}});
 out.push("defaultAfter:"+(trustedTypes.defaultPolicy===def));
 out.push("empty:"+String(trustedTypes.emptyHTML)+"/"+(trustedTypes.emptyHTML instanceof TrustedHTML)+"/"+(trustedTypes.emptyHTML===trustedTypes.emptyHTML)+"/"+String(trustedTypes.emptyScript));
 out.push("attrType:"+trustedTypes.getAttributeType("iframe","srcdoc")+"/"+trustedTypes.getAttributeType("script","src")+"/"+trustedTypes.getAttributeType("a","href")+"/"+trustedTypes.getAttributeType("div","id"));
 out.push("propType:"+trustedTypes.getPropertyType("div","innerHTML")+"/"+trustedTypes.getPropertyType("script","src")+"/"+trustedTypes.getPropertyType("div","textContent"));
 out.push("illegal:"+t(function(){return new TrustedHTML();})+"|"+t(function(){return new TrustedTypePolicy();})+"|"+t(function(){return new TrustedTypePolicyFactory();}));
 out.push("brand:"+t(function(){return TrustedTypePolicy.prototype.createHTML.call({},"x");})+"|"+t(function(){return TrustedTypePolicyFactory.prototype.createPolicy.call({},"z",{});}));
 return out.join(";");
"##,
    ),
    (
        "sanitizer",
        r##"
 function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("proto:"+keys(Sanitizer.prototype));
 var s=new Sanitizer();
 var el=s.sanitizeFor("div","<p onclick=\"evil()\">hi</p><script>alert(1)</"+"script><a href=\"javascript:evil()\">link</a><b>bold</b>");
 out.push("sanitizeFor:"+el.tagName+"/"+el.innerHTML);
 var frag=s.sanitize(parseFragmentForTest());
 function parseFragmentForTest(){var d=document.createElement("div");d.innerHTML="<i onmouseover=\"x()\">ok</i><iframe src=\"https://example.com\"></iframe>";var f=document.createDocumentFragment();while(d.firstChild)f.appendChild(d.firstChild);return f;}
 var holder=document.createElement("div");holder.appendChild(frag);
 out.push("sanitize:"+holder.innerHTML);
 var custom=new Sanitizer({elements:["p","b"],removeAttributes:["class"]});
 out.push("config:"+JSON.stringify(custom.getConfiguration()));
 var el2=custom.sanitizeFor("div","<p class=\"x\">keep</p><span>drop</span><b>bold</b>");
 out.push("custom:"+el2.innerHTML);
 var host=document.createElement("div");
 host.setHTML("<p onclick=\"x()\">a</p><script>bad</"+"script>");
 out.push("setHTML:"+host.innerHTML);
 host.setHTMLUnsafe("<p onclick=\"x()\">a</p>");
 out.push("setHTMLUnsafe:"+host.innerHTML);
 var doc=Document.parseHTML("<p onclick=\"x()\">a</p><script>bad</"+"script>");
 out.push("parseHTML:"+doc.body.innerHTML);
 var doc2=Document.parseHTMLUnsafe("<html><head><title>T</title></head><body><p>hi</p></body></html>");
 out.push("parseHTMLUnsafe:"+doc2.title+"/"+doc2.body.innerHTML);
 out.push("validate:"+t(function(){return new Sanitizer(3);})+"|"+t(function(){return s.sanitize("<p>x</p>");})+"|"+t(function(){return Sanitizer.prototype.sanitizeFor.call({},"div","x");}));
 class MySan extends Sanitizer {}
 var sub=new MySan();
 out.push("subclass:"+(sub instanceof MySan)+"/"+sub.sanitizeFor("div","<b>x</b>").innerHTML);
 return out.join(";");
"##,
    ),
    (
        "reporting-perf-tail",
        r##"
 function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("proto:"+keys(ReportingObserver.prototype)+"/"+keys(Report.prototype)+"/"+keys(DeprecationReportBody.prototype));
 out.push("chains:"+(Object.getPrototypeOf(DeprecationReportBody.prototype)===ReportBody.prototype)+"/"+(Object.getPrototypeOf(LargestContentfulPaint.prototype)===PerformanceEntry.prototype)+"/"+(Object.getPrototypeOf(LayoutShift.prototype)===PerformanceEntry.prototype)+"/"+(Object.getPrototypeOf(PerformanceEventTiming.prototype)===PerformanceEntry.prototype));
 var calls=0;
 var ro=new ReportingObserver(function(){calls++;},{types:["deprecation","bogus"],buffered:true});
 ro.observe();
 out.push("observer:"+ro.takeRecords().length+"/"+calls);
 ro.disconnect();
 out.push("afterDisconnect:"+ro.takeRecords().length);
 out.push("validate:"+t(function(){return new ReportingObserver();})+"|"+t(function(){return new ReportingObserver(3);})+"|"+t(function(){return ReportingObserver.prototype.observe.call({});}));
 out.push("illegal:"+t(function(){return new Report();})+"|"+t(function(){return new ReportBody();})+"|"+t(function(){return new LargestContentfulPaint();})+"|"+t(function(){return new LayoutShift();})+"|"+t(function(){return new PerformanceTiming();}));
 out.push("entryProto:"+keys(LargestContentfulPaint.prototype)+"/"+keys(LayoutShift.prototype)+"/"+keys(PerformanceEventTiming.prototype));
 out.push("navConsts:"+PerformanceNavigation.TYPE_NAVIGATE+"/"+PerformanceNavigation.TYPE_RELOAD+"/"+PerformanceNavigation.TYPE_BACK_FORWARD);
 return out.join(";");
"##,
    ),
    (
        "webtransport-shape",
        r##"
 function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("proto:"+keys(WebTransport.prototype)+"/"+keys(WebTransportDatagramDuplexStream.prototype)+"/"+keys(WebTransportError.prototype));
 var wt=new WebTransport("https://example.com:4433/wt");
 out.push("wt:"+(wt instanceof WebTransport)+"/"+Object.prototype.toString.call(wt)+"/"+wt.congestionControl+"/"+wt.reliability+"/"+wt.supportsReliableOnly);
 out.push("datagrams:"+(wt.datagrams instanceof WebTransportDatagramDuplexStream)+"/"+(wt.datagrams.readable instanceof ReadableStream)+"/"+(wt.datagrams.writable instanceof WritableStream)+"/"+wt.datagrams.maxDatagramSize+"/"+wt.datagrams.incomingMaxAge);
 out.push("incoming:"+(wt.incomingBidirectionalStreams instanceof ReadableStream)+"/"+(wt.incomingUnidirectionalStreams instanceof ReadableStream));
 out.push("promises:"+(wt.ready instanceof Promise)+"/"+(wt.closed instanceof Promise));
 out.push("validate:"+t(function(){return new WebTransport();})+"|"+t(function(){return new WebTransport("not a url");})+"|"+t(function(){return new WebTransport("http://example.com/");})+"|"+t(function(){return WebTransport("https://example.com/");})+"|"+t(function(){return new WebTransport("https://example.com/",{congestionControl:"fast"});}));
 var err=new WebTransportError({source:"stream",streamErrorCode:7,message:"boom"});
 out.push("error:"+err.name+"/"+err.message+"/"+err.source+"/"+err.streamErrorCode+"/"+(err instanceof WebTransportError));
 out.push("illegal:"+t(function(){return new WebTransportDatagramDuplexStream();})+"|"+t(function(){return new WebTransportBidirectionalStream();})+"|"+t(function(){return new WebTransportReceiveStream();}));
 out.push("brand:"+t(function(){return WebTransport.prototype.close.call({});}));
 wt.close();
 out.push("closedOk:true");
 return out.join(";");
"##,
    ),
    (
        "scheduler-locks-shape",
        r##"
 function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("proto:"+keys(Scheduler.prototype)+"/"+keys(LockManager.prototype)+"/"+keys(Lock.prototype)+"/"+keys(Scheduling.prototype)+"/"+keys(TaskController.prototype)+"/"+keys(TaskSignal.prototype));
 out.push("isInputPending:"+navigator.scheduling.isInputPending()+"/"+navigator.scheduling.isInputPending({includeContinuous:true}));
 var c=new TaskController({priority:"background"});
 out.push("controller:"+(c instanceof TaskController)+"/"+(c instanceof AbortController)+"/"+(c.signal instanceof TaskSignal)+"/"+(c.signal instanceof AbortSignal)+"/"+c.signal.priority+"/"+c.signal.aborted);
 var seen=[];
 c.signal.addEventListener("prioritychange",function(e){seen.push(e.type+"/"+e.previousPriority+"/"+(e instanceof TaskPriorityChangeEvent));});
 c.signal.onprioritychange=function(e){seen.push("handler/"+e.previousPriority);};
 c.setPriority("user-blocking");
 out.push("priority:"+c.signal.priority+"/"+seen.join(","));
 c.setPriority("user-blocking");
 out.push("prioritySame:"+seen.length);
 out.push("validate:"+t(function(){return new TaskController({priority:"urgent"});})+"|"+t(function(){c.setPriority("urgent");})+"|"+t(function(){return scheduler.postTask(3);})+"|"+t(function(){return scheduler.postTask(function(){},{priority:"urgent"});})+"|"+t(function(){return navigator.locks.request("x");})+"|"+t(function(){return navigator.locks.request("x",{mode:"write"},function(){});}));
 out.push("illegal:"+t(function(){return new Scheduler();})+"|"+t(function(){return new LockManager();})+"|"+t(function(){return new Lock();})+"|"+t(function(){return new TaskSignal();}));
 c.abort();
 out.push("aborted:"+c.signal.aborted+"/"+c.signal.reason.name);
 return out.join(";");
"##,
    ),
    (
        "event-ctors",
        r##"
 function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 var close=new CloseEvent("close",{code:1000,reason:"bye",wasClean:true,bubbles:true});
 out.push("close:"+close.type+"/"+close.code+"/"+close.reason+"/"+close.wasClean+"/"+close.bubbles+"/"+(close instanceof Event)+"/"+Object.prototype.toString.call(close));
 var prog=new ProgressEvent("progress",{lengthComputable:true,loaded:3,total:9});
 out.push("progress:"+prog.lengthComputable+"/"+prog.loaded+"/"+prog.total);
 var form=document.createElement("form");
 var btn=document.createElement("button");
 var submit=new SubmitEvent("submit",{submitter:btn,cancelable:true});
 out.push("submit:"+(submit.submitter===btn)+"/"+submit.cancelable);
 var fd=new FormData();fd.append("a","1");
 var fde=new FormDataEvent("formdata",{formData:fd});
 out.push("formdata:"+(fde.formData===fd)+"/"+fde.formData.get("a"));
 var bu=new BeforeUnloadEvent("beforeunload",{returnValue:"stay"});
 out.push("beforeunload:"+bu.returnValue);
 var hc=new HashChangeEvent("hashchange",{oldURL:"https://example.com/#a",newURL:"https://example.com/#b"});
 out.push("hash:"+hc.oldURL+"/"+hc.newURL);
 var ps=new PopStateEvent("popstate",{state:{n:7}});
 out.push("pop:"+ps.state.n);
 var pt=new PageTransitionEvent("pageshow",{persisted:true});
 out.push("page:"+pt.persisted);
 var st=new StorageEvent("storage",{key:"k",oldValue:"1",newValue:"2",url:"https://example.com/",storageArea:localStorage});
 out.push("storage:"+st.key+"/"+st.oldValue+"/"+st.newValue+"/"+st.url+"/"+(st.storageArea===localStorage));
 var spv=new SecurityPolicyViolationEvent("securitypolicyviolation",{documentURI:"https://example.com/",blockedURI:"https://evil.example/",effectiveDirective:"script-src",violatedDirective:"script-src",originalPolicy:"script-src 'self'",sourceFile:"https://example.com/app.js",lineNumber:3,columnNumber:5,statusCode:200,disposition:"report",sample:"alert(1)"});
 out.push("spv:"+spv.documentURI+"/"+spv.blockedURI+"/"+spv.effectiveDirective+"/"+spv.lineNumber+"/"+spv.columnNumber+"/"+spv.statusCode+"/"+spv.disposition+"/"+spv.sample);
 out.push("defaults:"+new CloseEvent("close").code+"/"+new ProgressEvent("progress").loaded+"/"+new SubmitEvent("submit").submitter+"/"+new PopStateEvent("popstate").state+"/"+new StorageEvent("storage").key+"/"+new SecurityPolicyViolationEvent("x").disposition);
 out.push("proto:"+keys(CloseEvent.prototype)+"/"+keys(SecurityPolicyViolationEvent.prototype));
 out.push("validate:"+t(function(){return CloseEvent("close");})+"|"+t(function(){return new SecurityPolicyViolationEvent("x",{disposition:"block"});})+"|"+t(function(){return Object.getOwnPropertyDescriptor(CloseEvent.prototype,"code").get.call({});}));
 class MyClose extends CloseEvent {}
 var sub=new MyClose("close",{code:1001});
 out.push("subclass:"+(sub instanceof MyClose)+"/"+(sub instanceof CloseEvent)+"/"+sub.code);
 return out.join(";");
"##,
    ),
    (
        "hidden-dead-ends-otp",
        r##"
 function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 // Stage 1C: no idle/eye-dropper/PiP/GPU host, so the
 // names are absent and sites take their fallback
 // (previously presence + always-denied/null).
 var hidden=["IdleDetector","EyeDropper","GPU","GPUAdapter","GPUDevice","GPUBuffer","GPUTexture","GPUCanvasContext","GPUUncapturedErrorEvent","DocumentPictureInPicture","documentPictureInPicture"];
 out.push("hidden:"+hidden.map(function(n){return n+"="+typeof globalThis[n];}).join(","));
 out.push("navGpu:"+typeof navigator.gpu+"/"+("gpu" in navigator)+"/"+("gpu" in Object.getPrototypeOf(navigator)));
 var c=document.createElement("canvas");
 out.push("webgpuCtx:"+String(c.getContext("webgpu")));
 out.push("credChains:"+(Object.getPrototypeOf(OTPCredential.prototype)===Credential.prototype)+"/"+(Object.getPrototypeOf(DigitalCredential.prototype)===Credential.prototype)+"/"+keys(OTPCredential.prototype)+"/"+keys(DigitalCredential.prototype));
 out.push("illegal:"+t(function(){return new OTPCredential();})+"|"+t(function(){return new DigitalCredential();})+"|"+t(function(){return new ViewTransition();}));
 return out.join(";");
"##,
    ),
    (
        "intl-number-date",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 var nf=new Intl.NumberFormat("en-US",{style:"currency",currency:"EUR"});
 out.push("nf:"+nf.format(1234.5)+"/"+new Intl.NumberFormat("en-US").format(1234567.891)+"/"+new Intl.NumberFormat("en-US",{style:"percent"}).format(0.256)+"/"+new Intl.NumberFormat("en-US",{notation:"compact"}).format(1234567)+"/"+new Intl.NumberFormat("en-US",{minimumFractionDigits:2}).format(3)+"/"+new Intl.NumberFormat("en-US",{useGrouping:false}).format(1234567));
 out.push("nfParts:"+new Intl.NumberFormat("en-US").formatToParts(1234.5).map(function(p){return p.type+"="+p.value;}).join(","));
 out.push("nfRange:"+new Intl.NumberFormat("en-US").formatRange(3,5));
 out.push("nfResolved:"+JSON.stringify(new Intl.NumberFormat("en-US",{style:"currency",currency:"JPY"}).resolvedOptions()));
 out.push("nfBound:"+nf.format.call(null,2));
 out.push("nfNoNew:"+Intl.NumberFormat("en-US").format(1000)+"/"+(Intl.NumberFormat("en-US") instanceof Intl.NumberFormat));
 out.push("nfValidate:"+t(function(){return new Intl.NumberFormat("en-US",{style:"currency"});})+"|"+t(function(){return new Intl.NumberFormat("en-US",{style:"bogus"});})+"|"+t(function(){return new Intl.NumberFormat("!!");}));
 var d=new Date(Date.UTC(2026,0,2,15,4,5));
 var dtf=new Intl.DateTimeFormat("en-US",{timeZone:"UTC",year:"numeric",month:"long",day:"numeric",hour:"numeric",minute:"2-digit"});
 out.push("dtf:"+dtf.format(d));
 out.push("dtfParts:"+dtf.formatToParts(d).map(function(p){return p.type+"="+p.value;}).join(","));
 out.push("dtfStyles:"+new Intl.DateTimeFormat("en-US",{timeZone:"UTC",dateStyle:"full"}).format(d)+"/"+new Intl.DateTimeFormat("en-US",{timeZone:"UTC",timeStyle:"short"}).format(d)+"/"+new Intl.DateTimeFormat("en-US",{timeZone:"UTC"}).format(d));
 out.push("dtfResolved:"+JSON.stringify(new Intl.DateTimeFormat("en-US",{timeZone:"UTC"}).resolvedOptions()));
 out.push("dtfRange:"+new Intl.DateTimeFormat("en-US",{timeZone:"UTC",dateStyle:"medium"}).formatRange(d,new Date(Date.UTC(2026,0,5))));
 out.push("dtfValidate:"+t(function(){return new Intl.DateTimeFormat("en-US",{dateStyle:"huge"});})+"|"+t(function(){return dtf.format(NaN);}));
 out.push("helpers:"+Number(1234.5).toLocaleString("en-US")+"/"+d.toLocaleDateString("en-US",{timeZone:"UTC"})+"/"+d.toLocaleTimeString("en-US",{timeZone:"UTC",hour:"numeric",minute:"2-digit"}));
 return out.join(";");
"##,
    ),
    (
        "intl-rest",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("keys:"+Object.keys(Intl).join(","));
 out.push("coll:"+new Intl.Collator("en",{numeric:true}).compare("a2","a10")+"/"+new Intl.Collator("en").compare("apple","banana")+"/"+JSON.stringify(new Intl.Collator("en").resolvedOptions())+"/"+("b".localeCompare("a","en")));
 out.push("plural:"+new Intl.PluralRules("en").select(1)+"/"+new Intl.PluralRules("en").select(2)+"/"+new Intl.PluralRules("en",{type:"ordinal"}).select(1)+"/"+new Intl.PluralRules("en",{type:"ordinal"}).select(2)+"/"+new Intl.PluralRules("en",{type:"ordinal"}).select(3)+"/"+new Intl.PluralRules("en",{type:"ordinal"}).select(11)+"/"+JSON.stringify(new Intl.PluralRules("en").resolvedOptions()));
 out.push("rtf:"+new Intl.RelativeTimeFormat("en",{numeric:"auto"}).format(-1,"day")+"/"+new Intl.RelativeTimeFormat("en").format(2,"hour")+"/"+new Intl.RelativeTimeFormat("en").format(-3,"weeks")+"/"+new Intl.RelativeTimeFormat("en",{style:"short"}).format(1,"minute"));
 out.push("rtfParts:"+new Intl.RelativeTimeFormat("en").formatToParts(-2,"day").map(function(p){return p.type+"="+p.value+"/"+(p.unit||"");}).join(","));
 out.push("rtfValidate:"+t(function(){return new Intl.RelativeTimeFormat("en").format(1,"fortnight");}));
 out.push("list:"+new Intl.ListFormat("en").format(["a","b","c"])+"/"+new Intl.ListFormat("en",{type:"disjunction"}).format(["a","b"])+"/"+new Intl.ListFormat("en",{type:"unit"}).format(["1 kg","2 m"])+"/"+new Intl.ListFormat("en").format([]));
 out.push("listParts:"+new Intl.ListFormat("en").formatToParts(["a","b","c"]).map(function(p){return p.type+"="+p.value;}).join(","));
 var seg=new Intl.Segmenter("en",{granularity:"word"});
 out.push("segWord:"+Array.from(seg.segment("hi there, friend")).map(function(s){return s.segment+"/"+s.index+"/"+s.isWordLike;}).join(","));
 out.push("segContaining:"+seg.segment("hi there").containing(4).segment+"/"+seg.segment("hi").containing(9));
 out.push("segGrapheme:"+Array.from(new Intl.Segmenter("en").segment("a👍b")).map(function(s){return s.segment+"/"+s.index;}).join(","));
 out.push("segSentence:"+Array.from(new Intl.Segmenter("en",{granularity:"sentence"}).segment("One. Two!")).map(function(s){return s.segment;}).join("|"));
 out.push("dn:"+new Intl.DisplayNames(["en"],{type:"region"}).of("US")+"/"+new Intl.DisplayNames(["en"],{type:"language"}).of("fr")+"/"+new Intl.DisplayNames(["en"],{type:"currency"}).of("EUR")+"/"+new Intl.DisplayNames(["en"],{type:"region",fallback:"none"}).of("XX")+"/"+JSON.stringify(new Intl.DisplayNames(["en"],{type:"region"}).resolvedOptions()));
 out.push("dnValidate:"+t(function(){return new Intl.DisplayNames(["en"],{});}));
 var loc=new Intl.Locale("en-US");
 out.push("locale:"+loc.language+"/"+loc.region+"/"+loc.baseName+"/"+String(loc)+"/"+new Intl.Locale("zh-Hant-TW").script+"/"+new Intl.Locale("en").maximize().toString()+"/"+new Intl.Locale("en-Latn-US").minimize().toString()+"/"+new Intl.Locale("de-DE-u-ca-buddhist").calendar);
 out.push("canon:"+Intl.getCanonicalLocales(["EN-us","fr-FR","zh-hant-tw"]).join(","));
 // intl_family.js: real multi-locale data; a locale
 // outside the data resolves to en-US, stated.
 out.push("supported:"+Intl.NumberFormat.supportedLocalesOf(["en-US","fr"]).join(",")+"/"+Intl.NumberFormat.supportedLocalesOf(["fr","de"]).join(",")+"/"+Intl.NumberFormat.supportedLocalesOf(["en","en-GB","EN-us"]).join(",")+"/"+Intl.DateTimeFormat.supportedLocalesOf("fr").join(",")+"/"+Intl.NumberFormat.supportedLocalesOf(["xx-YY"]).length+"/"+Intl.supportedValuesOf("calendar").indexOf("gregory")+"/"+(Intl.supportedValuesOf("timeZone").indexOf("UTC")>=0)+"/"+t(function(){return Intl.supportedValuesOf("bogus");}));
 out.push("resolvedLocale:"+new Intl.NumberFormat("fr").resolvedOptions().locale+"/"+new Intl.DateTimeFormat("de-DE").resolvedOptions().locale+"/"+new Intl.Collator("fr").resolvedOptions().locale+"/"+new Intl.PluralRules("fr").resolvedOptions().locale+"/"+new Intl.RelativeTimeFormat("fr").resolvedOptions().locale+"/"+new Intl.ListFormat("fr").resolvedOptions().locale+"/"+new Intl.Segmenter("fr").resolvedOptions().locale+"/"+new Intl.DisplayNames(["fr"],{type:"region"}).resolvedOptions().locale+"/"+new Intl.NumberFormat("en").resolvedOptions().locale+"/"+new Intl.NumberFormat("xx-YY").resolvedOptions().locale);
 out.push("frFormats:"+new Intl.NumberFormat("fr").format(1234.5)+"/"+new Intl.NumberFormat("de-DE").format(1234.5)+"/"+t(function(){return new Intl.NumberFormat("!!");}));
 out.push("brand:"+t(function(){return Intl.NumberFormat.prototype.format.call({},1);}));
 return out.join(";");
"##,
    ),
    (
        // intl_family.js depth beyond the old en-US
        // tail Intl: real zones/DST, grouping systems,
        // DurationFormat, collation tailoring, and
        // toLocaleString honouring locale/options.
        "intl-deep",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 var summer=new Date(Date.UTC(2026,6,15,12,0,0));
 var winter=new Date(Date.UTC(2026,0,15,12,0,0));
 out.push("zones:"+new Intl.DateTimeFormat("en-US",{timeZone:"America/New_York",hour:"numeric",hourCycle:"h23"}).format(summer)+"/"+new Intl.DateTimeFormat("en-US",{timeZone:"America/New_York",hour:"numeric",hourCycle:"h23"}).format(winter)+"/"+new Intl.DateTimeFormat("en-GB",{timeZone:"Europe/London",dateStyle:"medium"}).format(summer)+"/"+new Intl.DateTimeFormat("ja-JP",{timeZone:"Asia/Tokyo",year:"numeric",month:"numeric",day:"numeric"}).format(summer));
 out.push("zoneValidate:"+t(function(){return new Intl.DateTimeFormat("en",{timeZone:"Bogus/Zone"});})+"|"+t(function(){return new Intl.DateTimeFormat("en",{calendar:"buddhist"});}));
 out.push("grouping:"+new Intl.NumberFormat("en-IN").format(1234567.89)+"/"+new Intl.NumberFormat("de-DE",{style:"currency",currency:"EUR"}).format(1234.5)+"/"+new Intl.NumberFormat("ar-EG").format(1234.5)+"/"+new Intl.NumberFormat("en-US",{style:"unit",unit:"kilometer-per-hour"}).format(42));
 out.push("duration:"+typeof Intl.DurationFormat+"/"+new Intl.DurationFormat("en").format({hours:1,minutes:30})+"/"+new Intl.DurationFormat("en",{style:"digital"}).format({hours:1,minutes:2,seconds:3})+"/"+JSON.stringify(new Intl.DurationFormat("de").resolvedOptions().locale));
 out.push("collate:"+("ä".localeCompare("z","sv"))+"/"+("ä".localeCompare("z","en"))+"/"+new Intl.Collator("sv").compare("ö","z")+"/"+new Intl.Collator("es").compare("ñ","n"));
 out.push("pluralDeep:"+new Intl.PluralRules("ru").select(1)+"/"+new Intl.PluralRules("ru").select(2)+"/"+new Intl.PluralRules("ru").select(5)+"/"+new Intl.PluralRules("ar").select(2));
 out.push("listDeep:"+new Intl.ListFormat("de").format(["a","b","c"])+"/"+new Intl.RelativeTimeFormat("de",{numeric:"auto"}).format(-1,"day"));
 out.push("localeHelpers:"+(1234.5).toLocaleString("de-DE")+"/"+(1234567n).toLocaleString("en-US")+"/"+summer.toLocaleDateString("de-DE",{timeZone:"UTC"})+"/"+summer.toLocaleString("en-US",{timeZone:"UTC",dateStyle:"short",timeStyle:"short"}));
 out.push("names:"+Object.getOwnPropertyNames(Intl).join(",")+"/"+Object.prototype.toString.call(Intl));
 return out.join(";");
"##,
    ),
    (
        // __tokUsing* helpers + DisposableStack shape,
        // identical in both engines. The `using`
        // syntax itself is tok-only (next test): the
        // helpers are what tok-js compiles it to, and
        // QuickJS gets the same stacks/helpers even
        // though its parser rejects the syntax.
        "using-helpers",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("presence:"+typeof __tokUsingStack+"/"+typeof __tokUsingAdd+"/"+typeof __tokUsingDispose+"/"+typeof __tokUsingCaught+"/"+typeof __tokUsingDisposeAsync+"/"+typeof __tokUsingCaughtAsync+"/"+typeof DisposableStack+"/"+typeof AsyncDisposableStack+"/"+typeof SuppressedError+"/"+typeof Symbol.dispose+"/"+typeof Symbol.asyncDispose);
 var d=Object.getOwnPropertyDescriptor(globalThis,"__tokUsingAdd");
 out.push("locked:"+d.writable+"/"+d.configurable+"/"+d.enumerable+"/"+(function(){try{"use strict";globalThis.__tokUsingAdd=null;return "assigned";}catch(e){return "throw:"+e.name;}})());
 var log=[];
 var stack=__tokUsingStack();
 __tokUsingAdd(stack,{[Symbol.dispose]:function(){log.push("a");}},false);
 __tokUsingAdd(stack,null,false);
 __tokUsingAdd(stack,{[Symbol.dispose]:function(){log.push("c");}},false);
 __tokUsingDispose(stack);
 out.push("order:"+log.join(","));
 out.push("validate:"+t(function(){__tokUsingAdd(__tokUsingStack(),42,false);})+"|"+t(function(){__tokUsingAdd(__tokUsingStack(),{},false);})+"|"+t(function(){__tokUsingAdd(__tokUsingStack(),{},true);}));
 var caught=t(function(){var s=__tokUsingStack();__tokUsingAdd(s,{[Symbol.dispose]:function(){throw new RangeError("dispose-boom");}},false);__tokUsingCaught(s,new TypeError("body-boom"));});
 out.push("suppressed:"+caught);
 var ds=new DisposableStack();
 var log2=[];
 ds.defer(function(){log2.push(1);});
 ds.adopt("x",function(v){log2.push(v);});
 var used=ds.use({[Symbol.dispose]:function(){log2.push(3);}});
 out.push("stack:"+ds.disposed+"/"+(used!==undefined));
 ds.dispose();
 out.push("stackOrder:"+log2.join(",")+"/"+ds.disposed+"/"+t(function(){ds.defer(function(){});}));
 out.push("stackShape:"+DisposableStack.name+"/"+AsyncDisposableStack.name+"/"+Object.prototype.toString.call(ds)+"/"+t(function(){DisposableStack();})+"/"+typeof ds[Symbol.dispose]+"/"+typeof new AsyncDisposableStack()[Symbol.asyncDispose]);
 var se=new SuppressedError(new Error("new"),new Error("old"),"msg");
 out.push("suppressedShape:"+(se instanceof Error)+"/"+se.name+"/"+se.message+"/"+se.error.message+"/"+se.suppressed.message);
 return out.join(";");
"##,
    ),
];

const DIFF_ASYNC_SCRIPTS: &[(&str, &str)] = &[
    (
        "scheduler-tasks",
        r##"
 var order=[];
 scheduler.postTask(function(){order.push("visible");return 1;}).then(function(v){order.push("visible-done/"+v);});
 scheduler.postTask(function(){order.push("background");},{priority:"background"});
 scheduler.postTask(function(){order.push("blocking");},{priority:"user-blocking"});
 scheduler.yield().then(function(){order.push("yield");});
 setTimeout(function(){T("order",function(){return order.join(",");});},30);
"##,
    ),
    (
        "scheduler-abort-delay",
        r##"
 var c=new TaskController();
 var p=scheduler.postTask(function(){return "ran";},{signal:c.signal,delay:5});
 p.then(function(v){T("abort",function(){return "resolved/"+v;});},function(e){T("abort",function(){return "rejected/"+e.name;});});
 c.abort();
 scheduler.postTask(function(){return "delayed";},{delay:10}).then(function(v){T("delay",function(){return v;});});
 scheduler.postTask(function(){throw new RangeError("boom");}).then(null,function(e){T("throw",function(){return e.name+"/"+e.message;});});
"##,
    ),
    (
        "locks-queue",
        r##"
 var order=[];
 navigator.locks.request("res",function(lock){order.push("a/"+lock.name+"/"+lock.mode+"/"+(lock instanceof Lock));return navigator.locks.query().then(function(q){order.push("query/"+q.held.length+"/"+q.pending.length+"/"+q.held[0].name+"/"+q.held[0].mode);return new Promise(function(res){setTimeout(res,10);});});}).then(function(){order.push("a-done");});
 navigator.locks.request("res",function(lock){order.push("b/"+lock.mode);}).then(function(){order.push("b-done");T("order",function(){return order.join(",");});});
"##,
    ),
    (
        "locks-shared-ifavailable-steal",
        r##"
 var order=[];
 var release;
 var gate=new Promise(function(res){release=res;});
 navigator.locks.request("s",{mode:"shared"},function(){order.push("shared-a");return gate;});
 navigator.locks.request("s",{mode:"shared"},function(){order.push("shared-b");}).then(function(){order.push("shared-b-done");});
 navigator.locks.request("s",{ifAvailable:true},function(lock){order.push("ifAvailable/"+lock);});
 setTimeout(function(){release();},15);
 setTimeout(function(){
   navigator.locks.request("s",function(){order.push("exclusive");return gate;});
   navigator.locks.request("s",{steal:true},function(lock){order.push("steal/"+lock.mode);}).then(function(){T("order",function(){return order.join(",");});});
 },30);
"##,
    ),
    (
        "locks-abort-validate",
        r##"
 var c=new AbortController();
 var release;var gate=new Promise(function(res){release=res;});
 navigator.locks.request("held",function(){return gate;});
 navigator.locks.request("held",{signal:c.signal},function(){T("abort",function(){return "ran";});}).then(null,function(e){T("abort",function(){return "rejected/"+e.name;});});
 c.abort();
 navigator.locks.request("-bad",function(){}).then(null,function(e){T("badName",function(){return e.name;});});
 navigator.locks.request("x",{steal:true,ifAvailable:true},function(){}).then(null,function(e){T("stealIf",function(){return e.name+"/"+e.message;});});
 setTimeout(release,20);
"##,
    ),
    (
        "webtransport-reject",
        r##"
 var wt=new WebTransport("https://example.com/wt");
 wt.ready.then(function(){T("ready",function(){return "resolved";});},function(e){T("ready",function(){return "rejected/"+e.name+"/"+e.source+"/"+e.message;});});
 wt.closed.then(null,function(e){T("closed",function(){return "rejected/"+e.name;});});
 wt.createBidirectionalStream().then(null,function(e){T("bidi",function(){return "rejected/"+e.name;});});
 wt.createUnidirectionalStream().then(null,function(e){T("uni",function(){return "rejected/"+e.name;});});
 wt.getStats().then(null,function(e){T("stats",function(){return "rejected/"+e.name;});});
 wt.datagrams.readable.getReader().read().then(function(){T("datagramRead",function(){return "resolved";});},function(e){T("datagramRead",function(){return "rejected/"+e.name;});});
"##,
    ),
    (
        "honest-rejections",
        r##"
 // Stage 1C: idle/eye/gpu/pip names absent, not
 // present-but-rejecting.
 T("hidden",function(){return typeof IdleDetector+"/"+typeof EyeDropper+"/"+typeof navigator.gpu+"/"+typeof documentPictureInPicture;});
 navigator.credentials.get({otp:{transport:["sms"]}}).then(null,function(e){T("otp",function(){return e.name+"/"+e.message;});});
 navigator.credentials.get({digital:{providers:[{protocol:"openid4vp",request:"{}"}]}}).then(null,function(e){T("digital",function(){return e.name+"/"+e.message;});});
 navigator.credentials.get({identity:{providers:[{configURL:"https://example.com/config.json",clientId:"x"}]}}).then(null,function(e){T("identity",function(){return e.name+"/"+e.message;});});
"##,
    ),
    (
        "view-transition",
        r##"
 var order=[];
 var vt=document.startViewTransition(function(){order.push("update");});
 T("vt",function(){return (vt instanceof ViewTransition)+"/"+(vt.ready instanceof Promise)+"/"+(vt.finished instanceof Promise)+"/"+vt.types.size+"/"+(document.activeViewTransition===vt);});
 vt.updateCallbackDone.then(function(){order.push("updateDone");});
 vt.ready.then(function(){order.push("ready");},function(e){order.push("readyReject:"+e.name);});
 vt.finished.then(function(){order.push("finished");T("order",function(){return order.join(",")+"/"+document.activeViewTransition;});});
 var vt2=document.startViewTransition({types:["slide"],update:function(){return Promise.resolve();}});
 T("vt2",function(){return Array.from(vt2.types).join(",");});
 vt2.ready.then(null,function(e){order.push("vt2ReadyReject:"+e.name);});
 vt2.skipTransition();
 var vt3=document.startViewTransition(function(){throw new RangeError("nope");});
 vt3.ready.then(null,function(e){T("vtThrow",function(){return e.name+"/"+e.message;});});
"##,
    ),
];

const WORKER_SCRIPT: &str = r##"
onmessage = function (e) {
  var out = [];
  var names = ["TrustedTypePolicyFactory","TrustedHTML","Sanitizer","ReportingObserver","WebTransport","Scheduler","TaskController","TaskSignal","LockManager","Lock","IdleDetector","EyeDropper","CloseEvent","ProgressEvent","SubmitEvent","StorageEvent","FileReaderSync","OTPCredential","GPU","GPUAdapter","DocumentPictureInPicture","ViewTransition","LargestContentfulPaint"];
  for (var i = 0; i < names.length; i++) {
    out.push(names[i] + "=" + typeof globalThis[names[i]]);
  }
  out.push("trustedTypes=" + Object.prototype.toString.call(trustedTypes));
  var p = trustedTypes.createPolicy("w", { createHTML: function (s) { return s; } });
  out.push("policy=" + String(p.createHTML("<b>x</b>")));
  out.push("scheduler=" + Object.prototype.toString.call(scheduler));
  out.push("locks=" + Object.prototype.toString.call(navigator.locks));
  out.push("gpu=" + typeof navigator.gpu + "/" + ("gpu" in navigator));
  out.push("intl=" + new Intl.NumberFormat("en-US", { style: "currency", currency: "EUR" }).format(1234.5) + "/" + new Intl.Locale("en-US").language);
  var reader = new FileReaderSync();
  var blob = new Blob(["hello worker"], { type: "text/plain" });
  out.push("syncText=" + reader.readAsText(blob));
  out.push("syncBuffer=" + new Uint8Array(reader.readAsArrayBuffer(blob)).length);
  out.push("syncDataUrl=" + reader.readAsDataURL(blob));
  out.push("syncBinary=" + reader.readAsBinaryString(new Blob(["ab"])));
  Promise.all([
    scheduler.postTask(function () { return "task"; }),
    navigator.locks.request("wlock", function (lock) { return lock.name + "/" + lock.mode; }),
    Promise.resolve(typeof navigator.gpu)
  ]).then(function (values) {
    out.push("async=" + values.join(","));
    postMessage(out.join("\n"));
  }).catch(function (err) {
    out.push("error=" + err.name + ":" + err.message);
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
fn tail_differential() {
    let (_guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, DIFF_SCRIPTS, 0);
    report("sync", DIFF_SCRIPTS.len(), &mismatches);
}

#[test]
fn tail_async_differential() {
    let (_guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, DIFF_ASYNC_SCRIPTS, 1);
    report("async", DIFF_ASYNC_SCRIPTS.len(), &mismatches);
}

#[test]
fn tail_worker_differential() {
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
    eprintln!("tail worker: 1/1 identical");
}

#[test]
fn tail_reset_restores_shape() {
    let (_guard, mut realm) = realm();
    // First run creates a policy + takes a lock name;
    // reset (tok) / fresh tab (QuickJS) must allow the
    // same policy name again with identical shape.
    let script = r##"
 var out=[];
 var p=trustedTypes.createPolicy("resettable",{createHTML:function(s){return s;}});
 out.push(p.name+"/"+String(p.createHTML("x")));
 out.push(typeof Sanitizer+"/"+typeof WebTransport+"/"+typeof scheduler.postTask+"/"+typeof navigator.locks.request+"/"+typeof Intl.Locale);
 return out.join(";");
"##;
    let quick = diff_quick(script);
    let tok = diff_tok(&mut realm, script);
    assert_eq!(quick, tok);
    let tok2 = diff_tok(&mut realm, script);
    assert_eq!(quick, tok2);
    eprintln!("tail reset: 1/1 identical");
}

#[test]
fn tok_using_declarations_page_realm() {
    // tok-js compiles `using`/`await using` to the
    // __tokUsing* helpers intl_family.js installs
    // (prelude parts 49-52); before this wiring page
    // code died with a missing-helper ReferenceError.
    // QuickJS cannot parse the syntax yet, so this is
    // tok-only; the helpers/stacks themselves are
    // pinned identical in both engines by the
    // "using-helpers" differential script above.
    let (_guard, mut realm) = realm();
    let script = r##"
 var out=[];
 var log=[];
 {
   using a = { [Symbol.dispose]: function () { log.push("a"); } };
   using b = null;
   using c = { [Symbol.dispose]: function () { log.push("c"); } };
   log.push("body");
 }
 out.push("order:" + log.join(","));
 var log2 = [];
 try {
   using d = { [Symbol.dispose]: function () {
     log2.push("d"); throw new RangeError("dispose-boom");
   } };
   throw new TypeError("body-boom");
 } catch (e) {
   out.push("suppressed:" + e.name + "/" +
     (e.error && e.error.message) + "/" +
     (e.suppressed && e.suppressed.message) + "/" +
     log2.join(","));
 }
 var log3 = [];
 {
   using stack = new DisposableStack();
   stack.defer(function () { log3.push(1); });
   stack.defer(function () { log3.push(2); });
 }
 out.push("stack:" + log3.join(","));
 globalThis.__usingAsync = "pending";
 (async function () {
   var log4 = [];
   {
     await using e = { [Symbol.asyncDispose]:
       function () { log4.push("e"); } };
     using f = { [Symbol.dispose]:
       function () { log4.push("f"); } };
     await using g = { [Symbol.dispose]:
       function () { log4.push("g"); } };
   }
   globalThis.__usingAsync = log4.join(",");
 })().catch(function (err) {
   globalThis.__usingAsync = "error:" + err.name +
     ":" + err.message;
 });
 return out.join(";");
"##;
    let tok = diff_tok(&mut realm, script);
    assert!(
        tok.contains("order:body,c,a"),
        "using order: {tok}"
    );
    assert!(
        tok.contains(
            "suppressed:SuppressedError/dispose-boom/body-boom/d"
        ),
        "using suppressed: {tok}"
    );
    assert!(tok.contains("stack:2,1"), "using stack: {tok}");
    // diff_tok tore the realm down; rerun for the async
    // half and drain turns until it settles.
    tok_setup(&mut realm);
    realm.set_virtual_clock(false);
    let _ = realm.eval(EvalKind::Classic, &diff_wrap(script), "using.js");
    let deadline =
        std::time::Instant::now() + std::time::Duration::from_secs(25);
    let async_out = loop {
        let value = realm
            .eval_expr("String(globalThis.__usingAsync)")
            .unwrap_or_else(|e| JsValue::String(format!("{e}")));
        if let JsValue::String(text) = &value {
            if text != "pending" {
                break text.clone();
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "await using timed out"
        );
        let _ = realm.run_turn();
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    tok_teardown(&mut realm);
    assert_eq!(async_out, "g,f,e", "await using order");
    eprintln!("tok using: sync+async page realm ok");
}
