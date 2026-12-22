//! CSSOM/storage/observers/performance round R4 differential
//! tests (Erin 2026-12-18 top-50): CSSStyleDeclaration,
//! DOMTokenList, Storage, Intersection/Mutation/Resize
//! observers + entries, Performance/PerformanceObserver,
//! MediaQueryList, DOMRect (+ CSSStyleSheet/CSSRule/
//! MediaList/Screen/VisualViewport adjacent shape). One
//! shared implementation (src/bindings/css_obs_family.js)
//! runs verbatim in both engines. See WEB-API-TOP50.md R4.
//!
//! Deterministic output only: performance.now() values are
//! never compared, only shape/monotonicity/entry fields the
//! scripts pin explicitly (mark startTime options etc).

use std::sync::Mutex;

use pluto_js::{EvalKind, JsEngine, JsValue, RealmConfig, TabJs, TokJsRealm};

static LOCK: Mutex<()> = Mutex::new(());

fn realm() -> (std::sync::MutexGuard<'static, ()>, TokJsRealm) {
    let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    (guard, TokJsRealm::new().expect("claim tok-js realm"))
}

const DIFF_DOC: &str = "<!doctype html><html><head><title>Test Page</title><style id=\"sheet\">.c1 { color: red; } @media (max-width: 600px) { .c2 { width: 1px; } }</style></head><body><div id=\"d\" class=\"c1 c2\" style=\"color: red; width: 10px\" data-x=\"1\"><p id=\"para\">hello</p></div><a id=\"a\" href=\"/x\" rel=\"noopener tag\">link</a></body></html>";

fn diff_host() -> pluto_js::bindings::test_host::TestHost {
    use pluto_js::host::DomHost as _;
    let mut host = pluto_js::bindings::test_host::TestHost::from_html(DIFF_DOC);
    host.metrics_scroll_size.set(Some((400.0, 300.0)));
    if let Some(d) = host.get_element_by_id("d") {
        host.computed_styles.insert(
            d,
            vec![
                ("color".to_string(), "red".to_string()),
                ("background-color".to_string(), "rgb(1, 2, 3)".to_string()),
                ("font-size".to_string(), "16px".to_string()),
                ("display".to_string(), "block".to_string()),
            ],
        );
    }
    host
}

/// Origin so storage is available; fetch always fails.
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

/// 200 "hello" for every fetch (resource-entry test).
struct OkBackend;
impl pluto_js::bindings::fetch::FetchBackend for OkBackend {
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
            result: Ok(pluto_js::bindings::fetch::FetchResponse {
                status: 200,
                status_text: "OK".into(),
                headers: vec![("Content-Type".to_string(), "text/plain".to_string())],
                body: b"hello".to_vec(),
                response_type: pluto_js::bindings::fetch::ResponseType::Basic,
            }),
        });
    }
    fn start_stream_fetch(
        &self,
        request: pluto_js::bindings::fetch::FetchRequest,
        stream_tx: std::sync::mpsc::Sender<pluto_js::bindings::fetch::FetchStreamEvent>,
    ) {
        use pluto_js::bindings::fetch::{FetchStreamEvent, ResponseType};
        let id = request.id;
        let _ = stream_tx.send(FetchStreamEvent::Headers {
            id,
            status: 200,
            status_text: "OK".into(),
            headers: vec![("Content-Type".to_string(), "text/plain".to_string())],
            response_type: ResponseType::Basic,
        });
        let _ = stream_tx.send(FetchStreamEvent::Chunk {
            id,
            bytes: b"hello".to_vec(),
        });
        let _ = stream_tx.send(FetchStreamEvent::Done { id });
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
    let console = tab.take_console_lines();
    let errors = tab.script_errors().len();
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
    let console = realm.take_console_lines();
    let errors = realm.take_script_errors().len();
    tok_teardown(realm);
    format!(
        "{value:?}|{:?}|errors={errors}|idle_ok={}",
        normalize_console(console),
        idle.is_ok()
    )
}

/// Host-step harness (dom_stage_ijk precedent): resize +
/// intersection initial delivery, twice (initial, then quiet).
fn diff_host_step_quick(script: &str) -> String {
    use pluto_js::observers::{ComputedIntersection, MarginValue};
    let mut tab = TabJs::new(&RealmConfig::default()).expect("quickjs tab");
    tab.set_dom_host(Box::new(diff_host()));
    tab.set_fetch_backend(std::sync::Arc::new(OriginBackend));
    let _ = tab.eval_script(&diff_async_wrap(script), "diff.js");
    for _ in 0..2 {
        tab.run_resize_observers();
        let mut geometry = std::collections::HashMap::new();
        for (id, target, root, margin) in tab.intersection_observation_targets() {
            let root_rect = if root.is_some() {
                [0.0, 0.0, 100.0, 50.0]
            } else {
                [0.0, 0.0, 1024.0, 768.0]
            };
            let resolve = |value: MarginValue, whole: f64| match value {
                MarginValue::Px(v) => v,
                MarginValue::Percent(f) => f * whole,
            };
            let top = resolve(margin.top, root_rect[3]);
            let right = resolve(margin.right, root_rect[2]);
            let bottom = resolve(margin.bottom, root_rect[3]);
            let left = resolve(margin.left, root_rect[2]);
            let bounds = [
                root_rect[0] - left,
                root_rect[1] - top,
                root_rect[2] + left + right,
                root_rect[3] + top + bottom,
            ];
            let target_rect: [f64; 4] = [0.0, 0.0, 100.0, 50.0];
            let x1 = target_rect[0].max(bounds[0]);
            let y1 = target_rect[1].max(bounds[1]);
            let x2 = (target_rect[0] + target_rect[2]).min(bounds[0] + bounds[2]);
            let y2 = (target_rect[1] + target_rect[3]).min(bounds[1] + bounds[3]);
            let (intersection_rect, ratio) = if x2 > x1 && y2 > y1 {
                (
                    [x1, y1, x2 - x1, y2 - y1],
                    ((x2 - x1) * (y2 - y1)) / (target_rect[2] * target_rect[3]),
                )
            } else {
                ([0.0, 0.0, 0.0, 0.0], 0.0)
            };
            geometry.insert(
                (id, target),
                ComputedIntersection {
                    target_rect,
                    root_bounds: bounds,
                    intersection_rect,
                    ratio,
                    is_intersecting: ratio > 0.0,
                },
            );
        }
        tab.run_intersection_observers_with_geometry(&geometry, 0.0, (0.0, 0.0));
        tab.deliver_pending_intersection_entries();
    }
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

fn diff_host_step_tok(realm: &mut TokJsRealm, script: &str) -> String {
    tok_setup(realm);
    realm.set_virtual_clock(true);
    let _ = realm.eval(EvalKind::Classic, &diff_async_wrap(script), "diff.js");
    let _ = realm.script_task_checkpoint();
    for _ in 0..2 {
        realm.run_resize_observers();
        realm.run_intersection_observers();
        realm.deliver_pending_intersection_entries();
    }
    let idle = realm.run_until_idle();
    let value = realm
        .eval_expr("__diffOut.join('|')")
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    let console = realm.take_console_lines();
    let errors = realm.take_script_errors().len();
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
    mode: u8, // 0 sync, 1 async, 2 host-step
) -> Vec<(String, String, String)> {
    let mut mismatches = Vec::new();
    for (name, script) in scripts {
        let (quick, tok) = match mode {
            1 => (diff_async_quick(script), diff_async_tok(realm, script)),
            2 => (
                diff_host_step_quick(script),
                diff_host_step_tok(realm, script),
            ),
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
        eprintln!("cssobs {label}: {total}/{total} identical");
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
        "ctor-shape",
        r##"
  var out=[];
  ["CSSStyleDeclaration","DOMTokenList","Storage","StorageManager",
   "IntersectionObserver","MutationObserver","ResizeObserver",
   "Performance","PerformanceObserver","PerformanceEntry",
   "PerformanceMark","PerformanceMeasure",
   "PerformanceResourceTiming","PerformanceNavigationTiming",
   "PerformanceObserverEntryList","MediaQueryList",
   "MediaQueryListEvent","DOMRect","DOMRectReadOnly","DOMRectList",
   "MutationRecord","IntersectionObserverEntry",
   "ResizeObserverEntry","ResizeObserverSize","CSSStyleSheet",
   "CSSRule","CSSStyleRule","CSSConditionRule","CSSMediaRule",
   "CSSSupportsRule","CSSImportRule","CSSFontFaceRule",
   "CSSPageRule","CSSKeyframesRule","CSSKeyframeRule",
   "CSSNamespaceRule","CSSCharsetRule","StyleSheet",
   "StyleSheetList","CSSRuleList","MediaList","Screen",
   "VisualViewport","ScreenOrientation","StorageEvent"
  ].forEach(function(n){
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
     "/super="+(sup===Function.prototype?"Function":
       (sup&&sup.name)));
  });
  function md(C,m){var d=Object.getOwnPropertyDescriptor(C.prototype,m);
    if(!d)return m+"=none";
    return m+"="+(d.get?"get"+(d.set?"+set":""):"val")+"/"+
      [d.writable,d.enumerable,d.configurable].join("")+
      "/len="+((d.value||d.get||{}).length);}
  out.push(md(CSSStyleDeclaration,"cssText"));
  out.push(md(CSSStyleDeclaration,"getPropertyValue"));
  out.push(md(CSSStyleDeclaration,"length"));
  out.push(md(DOMTokenList,"value"));
  out.push(md(DOMTokenList,"toggle"));
  out.push(md(Storage,"length"));
  out.push(md(Storage,"getItem"));
  out.push(md(Performance,"now"));
  out.push(md(Performance,"timeOrigin"));
  out.push(md(DOMRect,"x"));
  out.push(md(DOMRectReadOnly,"x"));
  out.push(md(MediaQueryList,"matches"));
  out.push(md(MediaQueryList,"onchange"));
  out.push(md(CSSStyleSheet,"cssRules"));
  out.push(md(CSSRule,"cssText"));
  out.push(md(Screen,"width"));
  out.push(md(VisualViewport,"width"));
  var sd=Object.getOwnPropertyDescriptor(
    PerformanceObserver,"supportedEntryTypes");
  out.push("supportedDesc="+(sd&&typeof sd.get)+"/"+
    [sd&&sd.enumerable,sd&&sd.configurable].join(""));
  out.push("ruleConsts="+CSSRule.STYLE_RULE+","+CSSRule.MEDIA_RULE+
    ","+CSSRule.IMPORT_RULE+","+CSSRule.FONT_FACE_RULE+","+
    CSSRule.prototype.STYLE_RULE+","+CSSRule.KEYFRAMES_RULE);
  return out.join("\n");
 "##,
    ),
    (
        "illegal-and-subclass",
        r##"
  var out=[];
  function T(l,f){try{out.push(l+"="+f());}
    catch(e){out.push(l+"=throw:"+e.name+":"+e.message);}}
  ["CSSStyleDeclaration","DOMTokenList","Storage","StorageManager",
   "Performance","PerformanceEntry","PerformanceMeasure",
   "PerformanceResourceTiming","PerformanceNavigationTiming",
   "PerformanceObserverEntryList","MediaQueryList","DOMRectList",
   "MutationRecord","IntersectionObserverEntry",
   "ResizeObserverEntry","ResizeObserverSize","CSSRule",
   "CSSStyleRule","CSSMediaRule","StyleSheet","StyleSheetList",
   "CSSRuleList","MediaList","Screen","VisualViewport",
   "ScreenOrientation"].forEach(function(n){
    T("illegal-"+n,function(){return new globalThis[n]();});
  });
  T("plain-MO",function(){return MutationObserver(function(){});});
  T("plain-RO",function(){return ResizeObserver(function(){});});
  T("plain-IO",function(){return IntersectionObserver(function(){});});
  T("plain-PO",function(){return PerformanceObserver(function(){});});
  T("plain-Mark",function(){return PerformanceMark("x");});
  T("plain-Rect",function(){return DOMRect(1,2,3,4);});
  T("plain-MQLE",function(){return MediaQueryListEvent("change");});
  T("sub-rect",function(){
    class R extends DOMRect {}
    var r=new R(1,2,3,4);
    return (r instanceof R)+","+(r instanceof DOMRect)+","+
      (r instanceof DOMRectReadOnly)+","+r.width;});
  T("sub-mark",function(){
    class M extends PerformanceMark {}
    var m=new M("sm",{startTime:2});
    return (m instanceof M)+","+(m instanceof PerformanceMark)+
      ","+(m instanceof PerformanceEntry)+","+m.startTime;});
  T("sub-po",function(){
    class P extends PerformanceObserver {}
    var p=new P(function(){});
    return (p instanceof P)+","+
      (p instanceof PerformanceObserver);});
  T("sub-mo",function(){
    class M extends MutationObserver {}
    var m=new M(function(){});
    return (m instanceof M)+","+(m instanceof MutationObserver);});
  T("sub-ro",function(){
    class R extends ResizeObserver {}
    var r=new R(function(){});
    return (r instanceof R)+","+(r instanceof ResizeObserver);});
  T("sub-io",function(){
    class I extends IntersectionObserver {}
    var i=new I(function(){});
    return (i instanceof I)+","+
      (i instanceof IntersectionObserver)+","+i.rootMargin;});
  T("sub-sheet",function(){
    class S extends CSSStyleSheet {}
    var s=new S();
    return (s instanceof S)+","+(s instanceof CSSStyleSheet)+
      ","+(s instanceof StyleSheet);});
  T("sub-mqle",function(){
    class E extends MediaQueryListEvent {}
    var e=new E("change",{matches:true,media:"all"});
    return (e instanceof E)+","+
      (e instanceof MediaQueryListEvent)+","+
      (e instanceof Event)+","+e.matches+","+e.media;});
  T("sub-storageevent",function(){
    class E extends StorageEvent {}
    var e=new E("storage",{key:"k",storageArea:localStorage});
    return (e instanceof E)+","+(e instanceof StorageEvent)+
      ","+(e instanceof Event)+","+e.key+","+
      (e.storageArea===localStorage);});
  T("sub-illegal",function(){
    class S extends Storage {}
    return new S();});
  return out.join("\n");
 "##,
    ),
    (
        "instances-shape",
        r##"
  var d=document.getElementById("d");
  function s(label,o){return label+" tag="+
    Object.prototype.toString.call(o)+" own="+
    Object.keys(o).join(",");}
  return [s("style",d.style),s("classList",d.classList),
   s("local",localStorage),s("session",sessionStorage),
   s("perf",performance),s("mql",matchMedia("(max-width: 600px)")),
   s("screen",screen),s("vv",visualViewport),
   s("rect",d.getBoundingClientRect()),
   s("computed",getComputedStyle(d)),
   s("sheets",document.styleSheets),
   s("sheet",document.styleSheets[0]),
   s("rule",document.styleSheets[0].cssRules[0]),
   s("media",document.styleSheets[0].media),
   "styleProto="+(Object.getPrototypeOf(d.style)===
     CSSStyleDeclaration.prototype),
   "clProto="+(Object.getPrototypeOf(d.classList)===
     DOMTokenList.prototype),
   "lsProto="+(Object.getPrototypeOf(localStorage)===
     Storage.prototype),
   "perfProto="+(Object.getPrototypeOf(performance)===
     Performance.prototype),
   "mqlProto="+(Object.getPrototypeOf(matchMedia("all"))===
     MediaQueryList.prototype),
   "screenProto="+(Object.getPrototypeOf(screen)===
     Screen.prototype),
   "vvProto="+(Object.getPrototypeOf(visualViewport)===
     VisualViewport.prototype),
   "rectProto="+(Object.getPrototypeOf(d.getBoundingClientRect())===
     DOMRect.prototype),
   "sameStyle="+(d.style===d.style),
   "sameCL="+(d.classList===d.classList),
   "sameSheets="+(document.styleSheets===document.styleSheets),
   "sameSheet="+(document.styleSheets[0]===
     document.styleSheets[0]),
   "sameComputed="+(getComputedStyle(d)===getComputedStyle(d)),
   "mqlNew="+(matchMedia("all")!==matchMedia("all")),
   "perfET="+(performance instanceof EventTarget),
   "mqlET="+(matchMedia("all") instanceof EventTarget),
   "vvET="+(visualViewport instanceof EventTarget)
  ].join("\n");
 "##,
    ),
    (
        "style-behaviour",
        r##"
  var d=document.getElementById("d"); var st=d.style; var out=[];
  function T(l,f){try{out.push(l+"="+f());}
    catch(e){out.push(l+"=throw:"+e.name+":"+e.message);}}
  T("cssText",function(){return JSON.stringify(st.cssText);});
  T("len-item-idx",function(){return st.length+","+st.item(0)+
    ","+st.item(1)+","+st.item(2)+","+st[0]+","+st[1]+","+
    Object.keys(st).join("+");});
  T("get",function(){return st.color+","+st.width+","+
    st.getPropertyValue("color")+","+
    st.getPropertyValue("missing")+","+
    st.getPropertyPriority("color");});
  T("setImp",function(){
    st.setProperty("color","blue","important");
    return st.cssText+"|"+st.color+"|"+
      st.getPropertyPriority("color");});
  T("setNamedImp",function(){
    st.width="20px !important";
    return st.cssText+"|"+st.width+"|"+
      st.getPropertyPriority("width");});
  T("setBadPrio",function(){
    st.setProperty("color","green","bogus");
    return st.cssText;});
  T("setCustom",function(){
    st.setProperty("--My-Var","1px");
    return st.cssText+"|"+st.getPropertyValue("--My-Var")+"|"+
      st.getPropertyValue("--my-var");});
  T("camel",function(){
    st.backgroundColor="rgb(1, 2, 3)";
    return st.backgroundColor+"|"+
      st.getPropertyValue("background-color")+"|"+st.cssText;});
  T("cssFloat",function(){
    st.cssFloat="left";
    return st.cssFloat+"|"+st.getPropertyValue("float");});
  T("remove",function(){
    var old=st.removeProperty("color");
    return old+"|"+st.cssText+"|"+st.removeProperty("color");});
  T("emptyRemoves",function(){
    st.setProperty("width","");
    return st.cssText+"|"+st.length;});
  T("cssTextSet",function(){
    st.cssText="color: red; color: blue !important; bogus; "+
      "width: 5px; --x: y";
    return st.cssText+"|len="+st.length+"|"+st.color+"|"+
      st.getPropertyPriority("color");});
  T("attrSync",function(){return d.getAttribute("style");});
  T("parentRule",function(){return st.parentRule;});
  T("brand",function(){
    return CSSStyleDeclaration.prototype.getPropertyValue
      .call({},"color");});
  T("brandCssText",function(){
    var g=Object.getOwnPropertyDescriptor(
      CSSStyleDeclaration.prototype,"cssText").get;
    return g.call({});});
  return out.join("\n");
 "##,
    ),
    (
        "computed-style",
        r##"
  var d=document.getElementById("d");
  var cs=getComputedStyle(d); var out=[];
  function T(l,f){try{out.push(l+"="+f());}
    catch(e){out.push(l+"=throw:"+e.name+":"+e.message);}}
  T("cssText",function(){return cs.cssText;});
  T("len-item",function(){return cs.length+","+cs.item(0)+","+
    cs[0]+","+Object.keys(cs).join("+");});
  T("get",function(){return cs.color+","+
    cs.getPropertyValue("background-color")+","+
    cs.getPropertyValue("missing")+","+
    cs.getPropertyPriority("color")+","+cs.parentRule;});
  T("readonly",function(){
    cs.setProperty("color","blue");
    cs.removeProperty("color");
    cs.cssText="color: blue;";
    cs.color="blue";
    return cs.color+"|"+cs.cssText;});
  T("instanceof",function(){
    return (cs instanceof CSSStyleDeclaration)+","+
      Object.prototype.toString.call(cs);});
  return out.join("\n");
 "##,
    ),
    (
        "tokenlist",
        r##"
  var d=document.getElementById("d");
  var a=document.getElementById("a");
  var cl=d.classList; var out=[];
  function T(l,f){try{out.push(l+"="+f());}
    catch(e){out.push(l+"=throw:"+e.name+":"+e.message);}}
  T("initial",function(){return cl.length+","+cl.value+","+
    cl.item(0)+","+cl[1]+","+cl.contains("c1")+","+
    cl.contains("zz")+","+cl.toString();});
  T("add",function(){cl.add("c3","c1");return cl.value+","+
    d.getAttribute("class");});
  T("remove",function(){cl.remove("c1","zz");return cl.value;});
  T("toggle",function(){
    return cl.toggle("c2")+","+cl.value+","+
      cl.toggle("c2")+","+cl.value;});
  T("toggleForce",function(){
    return cl.toggle("c9",true)+","+cl.toggle("c9",true)+","+
      cl.value+","+cl.toggle("c9",false)+","+cl.value;});
  T("replace",function(){
    cl.add("x1");
    var r=cl.replace("c3","x1");
    return r+","+cl.value+","+cl.replace("zz","y");});
  T("valueSet",function(){
    cl.value="n1  n2 n1";
    return cl.value+","+cl.length+","+d.className;});
  T("iterate",function(){
    var keys=[];for(var k of cl.keys())keys.push(k);
    var vals=[];for(var v of cl)vals.push(v);
    var entries=[];
    cl.forEach(function(v,i){entries.push(i+"="+v);});
    var ent=[];for(var e of cl.entries())ent.push(e[0]+":"+e[1]);
    return keys.join("+")+"|"+vals.join("+")+"|"+
      entries.join("+")+"|"+ent.join("+");});
  T("supportsClass",function(){return cl.supports("c1");});
  T("relList",function(){
    var rl=a.relList;
    return (rl instanceof DOMTokenList)+","+rl.value+","+
      rl.supports("noopener")+","+rl.supports("NOOPENER")+","+
      rl.supports("bogus-token")+","+rl.contains("tag");});
  T("badTokens",function(){
    var r=[];
    try{cl.add("");}catch(e){r.push(e.name+":"+e.message);}
    try{cl.add("a b");}catch(e){r.push(e.name+":"+e.message);}
    try{cl.toggle("");}catch(e){r.push(e.name);}
    return r.join("|");});
  T("brand",function(){
    return DOMTokenList.prototype.contains.call({},"c1");});
  T("argCount",function(){return cl.add();});
  return out.join("\n");
 "##,
    ),
    (
        "storage",
        r##"
  var out=[];
  function T(l,f){try{out.push(l+"="+f());}
    catch(e){out.push(l+"=throw:"+e.name+":"+e.message);}}
  localStorage.clear(); sessionStorage.clear();
  T("setget",function(){
    localStorage.setItem("k1","v1");
    localStorage.setItem("n",3);
    return localStorage.getItem("k1")+","+
      localStorage.getItem("n")+","+
      localStorage.getItem("missing");});
  T("lenkey",function(){
    return localStorage.length+","+localStorage.key(0)+","+
      localStorage.key(1)+","+localStorage.key(2)+","+
      localStorage.key(-1)+","+localStorage.key(1.9);});
  T("named",function(){
    localStorage.named="nv";
    return localStorage.named+","+("named" in localStorage)+
      ","+Object.keys(localStorage).join("+");});
  T("namedDel",function(){
    var r=delete localStorage.named;
    return r+","+localStorage.getItem("named")+","+
      localStorage.length;});
  T("shadow",function(){
    localStorage.setItem("length","L");
    localStorage.setItem("getItem","G");
    return localStorage.length+","+
      localStorage.getItem("length")+","+
      typeof localStorage.getItem;});
  T("remove",function(){
    localStorage.removeItem("k1");
    return localStorage.getItem("k1")+","+localStorage.length;});
  T("sessionSeparate",function(){
    return sessionStorage.length+","+
      sessionStorage.getItem("n");});
  T("brand",function(){
    return Storage.prototype.getItem.call({},"k");});
  T("argCount",function(){
    var r=[];
    try{localStorage.getItem();}catch(e){r.push(e.name+":"+
      e.message);}
    try{localStorage.setItem("only");}catch(e){r.push(e.name+
      ":"+e.message);}
    try{localStorage.key();}catch(e){r.push(e.name);}
    return r.join("|");});
  T("symbol",function(){
    return localStorage.getItem(Symbol("s"));});
  T("manager",function(){
    return (navigator.storage instanceof StorageManager)+","+
      Object.prototype.toString.call(navigator.storage);});
  T("clear",function(){
    localStorage.clear();
    return localStorage.length+","+localStorage.key(0)+","+
      Object.keys(localStorage).length;});
  T("eventCtor",function(){
    var e=new StorageEvent("storage",{key:"k",oldValue:"o",
      newValue:"n",url:"u",storageArea:localStorage});
    return e.type+","+e.key+","+e.oldValue+","+e.newValue+","+
      e.url+","+(e.storageArea===localStorage)+","+
      (e instanceof StorageEvent)+","+(e instanceof Event)+","+
      e.bubbles+","+e.cancelable;});
  return out.join("\n");
 "##,
    ),
    (
        "storage-quota",
        r##"
  localStorage.clear();
  var chunk="x".repeat(65536);
  var failedAt=-1, name="", message="";
  for(var i=0;i<100;i++){
    try{localStorage.setItem("k"+i,chunk);}
    catch(e){failedAt=i;name=e.name;message=e.message;break;}
  }
  var len=localStorage.length;
  localStorage.clear();
  return "failedAt="+failedAt+",name="+name+",message="+
    message+",len="+len+",afterClear="+localStorage.length;
 "##,
    ),
    (
        "performance",
        r##"
  var out=[];
  function T(l,f){try{out.push(l+"="+f());}
    catch(e){out.push(l+"=throw:"+e.name+":"+e.message);}}
  T("nowShape",function(){
    var a=performance.now(),b=performance.now();
    return typeof a+","+(a>=0)+","+(b>=a)+","+
      (performance.timeOrigin>0)+","+
      typeof performance.timeOrigin;});
  T("mark",function(){
    var m=performance.mark("m1",{startTime:5,
      detail:{x:1}});
    return m.name+","+m.entryType+","+m.startTime+","+
      m.duration+","+JSON.stringify(m.detail)+","+
      (m instanceof PerformanceMark)+","+
      (m instanceof PerformanceEntry)+","+
      Object.prototype.toString.call(m)+","+
      Object.keys(m).join("+");});
  T("measure",function(){
    performance.mark("m2",{startTime:15});
    var ms=performance.measure("meas","m1","m2");
    return ms.name+","+ms.entryType+","+ms.startTime+","+
      ms.duration+","+(ms instanceof PerformanceMeasure);});
  T("measureOpts",function(){
    var ms=performance.measure("meas2",
      {start:10,duration:7,detail:"d"});
    return ms.startTime+","+ms.duration+","+ms.detail;});
  T("entries",function(){
    return performance.getEntriesByType("mark")
      .map(function(e){return e.name;}).join("+")+"|"+
      performance.getEntriesByType("measure").length+"|"+
      performance.getEntriesByName("m1").length+"|"+
      performance.getEntriesByName("m1","mark").length+"|"+
      performance.getEntries().length;});
  T("nav",function(){
    var nav=performance.getEntriesByType("navigation");
    var n=nav[0];
    return nav.length+","+n.entryType+","+
      (n instanceof PerformanceNavigationTiming)+","+
      (n instanceof PerformanceResourceTiming)+","+
      n.type+","+(n.name.indexOf("example.com")>=0)+","+
      (n.duration>=0)+","+typeof n.domContentLoadedEventEnd;});
  T("clear",function(){
    performance.clearMarks("m1");
    var a=performance.getEntriesByType("mark").length;
    performance.clearMarks();
    performance.clearMeasures();
    return a+","+performance.getEntriesByType("mark").length+
      ","+performance.getEntriesByType("measure").length;});
  T("badMeasure",function(){
    return performance.measure("bad","nope-mark");});
  T("reservedMark",function(){
    return performance.mark("navigationStart");});
  T("markCtor",function(){
    var m=new PerformanceMark("solo",{startTime:3});
    return m.name+","+m.startTime+","+m.duration+","+
      m.detail;});
  T("markCtorBad",function(){
    return new PerformanceMark("neg",{startTime:-1});});
  T("supported",function(){
    var s=PerformanceObserver.supportedEntryTypes;
    return s.join("+")+","+Object.isFrozen(s);});
  T("resourceBuffer",function(){
    performance.setResourceTimingBufferSize(10);
    performance.clearResourceTimings();
    return performance.getEntriesByType("resource").length;});
  T("toJSON",function(){
    var j=performance.toJSON();
    return (typeof j.timeOrigin)+","+
      Object.keys(j).join("+");});
  T("entryToJSON",function(){
    var m=performance.mark("mj",{startTime:1});
    return JSON.stringify(m.toJSON());});
  T("brand",function(){
    return Performance.prototype.now.call({});});
  T("listeners",function(){
    var n=0;
    function fn(){n++;}
    performance.addEventListener("resourcetimingbufferfull",fn);
    performance.dispatchEvent(
      new Event("resourcetimingbufferfull"));
    performance.removeEventListener(
      "resourcetimingbufferfull",fn);
    performance.dispatchEvent(
      new Event("resourcetimingbufferfull"));
    return n;});
  return out.join("\n");
 "##,
    ),
    (
        "observers-shape",
        r##"
  var d=document.getElementById("d"); var out=[];
  function T(l,f){try{out.push(l+"="+f());}
    catch(e){out.push(l+"=throw:"+e.name+":"+e.message);}}
  T("moObserve",function(){
    var mo=new MutationObserver(function(){});
    mo.observe(d,{attributes:true});
    var r=mo.takeRecords();
    mo.disconnect();
    return Array.isArray(r)+","+r.length;});
  T("moNoOptions",function(){
    var mo=new MutationObserver(function(){});
    return mo.observe(d);});
  T("moEmptyOptions",function(){
    var mo=new MutationObserver(function(){});
    return mo.observe(d,{});});
  T("moOldValueDep",function(){
    var mo=new MutationObserver(function(){});
    return mo.observe(d,{attributeOldValue:true});});
  T("moCharOldDep",function(){
    var mo=new MutationObserver(function(){});
    return mo.observe(d,{characterDataOldValue:true});});
  T("roObserve",function(){
    var ro=new ResizeObserver(function(){});
    ro.observe(d);
    ro.observe(d,{box:"border-box"});
    ro.unobserve(d);
    ro.disconnect();
    return "ok";});
  T("roBadBox",function(){
    var ro=new ResizeObserver(function(){});
    return ro.observe(d,{box:"bogus"});});
  T("roBadTarget",function(){
    var ro=new ResizeObserver(function(){});
    return ro.observe(document);});
  T("ioProps",function(){
    var io=new IntersectionObserver(function(){},
      {rootMargin:"10px",threshold:[1,0,0.5,0.5]});
    return io.root+","+io.rootMargin+","+
      io.thresholds.join("+")+","+Object.isFrozen(io.thresholds);
    });
  T("ioDefaults",function(){
    var io=new IntersectionObserver(function(){});
    return io.root+","+io.rootMargin+","+
      io.thresholds.join("+");});
  T("ioBadMargin",function(){
    return new IntersectionObserver(function(){},
      {rootMargin:"10em"});});
  T("ioBadThreshold",function(){
    return new IntersectionObserver(function(){},
      {threshold:2});});
  T("ioBadRoot",function(){
    return new IntersectionObserver(function(){},
      {root:document});});
  T("ioObserve",function(){
    var io=new IntersectionObserver(function(){});
    io.observe(d);
    var r=io.takeRecords();
    io.unobserve(d);
    io.disconnect();
    return Array.isArray(r)+","+r.length;});
  T("brandMO",function(){
    return MutationObserver.prototype.disconnect.call({});});
  T("brandRO",function(){
    return ResizeObserver.prototype.observe.call({},d);});
  T("brandIO",function(){
    return IntersectionObserver.prototype.takeRecords
      .call({});});
  return out.join("\n");
 "##,
    ),
    (
        "mql",
        r##"
  var out=[];
  function T(l,f){try{out.push(l+"="+f());}
    catch(e){out.push(l+"=throw:"+e.name+":"+e.message);}}
  T("basic",function(){
    var m=matchMedia("(max-width: 600px)");
    return m.media+","+m.matches+","+m.onchange+","+
      typeof m.addEventListener+","+typeof m.addListener+","+
      typeof m.removeListener;});
  T("types",function(){
    return ["(min-width: 600px)","(max-width: 600px)",
      "screen","print","all","not print",
      "(orientation: landscape)","(orientation: portrait)",
      "(hover: hover)","(pointer: fine)",
      "(prefers-color-scheme: light)",
      "(prefers-color-scheme: dark)",
      // JS/CSS evaluator agreement (pluto-css desktop
      // truth): bare (prefers-reduced-motion) means
      // reduce=false, (monochrome)/(grid) false, integer
      // exact/min/max not swapped.
      "(prefers-reduced-motion)",
      "(prefers-reduced-motion: no-preference)",
      "(prefers-reduced-motion: reduce)",
      "(prefers-reduced-data: no-preference)",
      "(forced-colors: none)", "(forced-colors)",
      "(color)", "(color: 8)", "(color: 4)",
      "(min-color: 8)", "(max-color: 4)",
      "(monochrome)", "(monochrome: 0)",
      "(min-monochrome: 1)", "(max-monochrome: 0)",
      "(grid)", "(grid: 0)", "(color-gamut: srgb)",
      "(dynamic-range: standard)",
      "(min-width: 60em)","(width >= 600px)",
      "(unknown-feature: 1)","bogus-type",
      "screen and (min-width: 600px)",
      "(max-width: 600px), (min-width: 900px)"]
      .map(function(q){return matchMedia(q).matches;})
      .join(",");});
  T("listeners",function(){
    var m=matchMedia("(max-width: 600px)");
    var seen=[];
    function fn(e){seen.push("fn:"+e.type+":"+e.matches+":"+
      (e.target===m)+":"+(e instanceof MediaQueryListEvent));}
    m.addEventListener("change",fn);
    m.onchange=function(e){seen.push("onchange:"+e.media);};
    m.dispatchEvent(new MediaQueryListEvent("change",
      {matches:true,media:m.media}));
    m.removeEventListener("change",fn);
    m.onchange=null;
    m.dispatchEvent(new MediaQueryListEvent("change",
      {matches:false,media:m.media}));
    return seen.join("|")+","+m.onchange;});
  T("legacy",function(){
    var m=matchMedia("all");
    var n=0;
    function fn(){n++;}
    m.addListener(fn);
    m.dispatchEvent(new MediaQueryListEvent("change",
      {matches:true,media:"all"}));
    m.removeListener(fn);
    m.dispatchEvent(new MediaQueryListEvent("change",
      {matches:true,media:"all"}));
    return n;});
  T("brand",function(){
    var g=Object.getOwnPropertyDescriptor(
      MediaQueryList.prototype,"matches").get;
    return g.call({});});
  T("noArg",function(){
    var m=matchMedia();
    return m.media+","+m.matches;});
  return out.join("\n");
 "##,
    ),
    (
        "rect",
        r##"
  var d=document.getElementById("d"); var out=[];
  function T(l,f){try{out.push(l+"="+f());}
    catch(e){out.push(l+"=throw:"+e.name+":"+e.message);}}
  T("rect",function(){
    var r=new DOMRect(10,20,-5,-8);
    return [r.x,r.y,r.width,r.height,r.left,r.right,r.top,
      r.bottom].join(",")+","+JSON.stringify(r.toJSON())+","+
      (r instanceof DOMRect)+","+(r instanceof DOMRectReadOnly);
    });
  T("rectWrite",function(){
    var r=new DOMRect(1,2,3,4);
    r.x=9;r.width=10;
    return r.x+","+r.right+","+r.left;});
  T("rectRO",function(){
    var r=new DOMRectReadOnly(1,2,3,4);
    r.x=9;
    return r.x+","+(r instanceof DOMRect)+","+
      Object.prototype.toString.call(r);});
  T("fromRect",function(){
    var a=DOMRect.fromRect({x:3,y:4,width:5,height:6});
    var b=DOMRectReadOnly.fromRect(a);
    var c=DOMRect.fromRect();
    return (a instanceof DOMRect)+","+
      (b instanceof DOMRectReadOnly)+","+
      (b instanceof DOMRect)+","+b.x+","+c.x+","+c.width+","+
      DOMRect.fromRect.length;});
  T("gbcr",function(){
    var r=d.getBoundingClientRect();
    return (r instanceof DOMRect)+","+
      (r instanceof DOMRectReadOnly)+","+typeof r.width+","+
      typeof r.x;});
  T("clientRects",function(){
    var list=d.getClientRects();
    var vals=[];
    for(var r of list)vals.push(r instanceof DOMRectReadOnly);
    return (list instanceof DOMRectList)+","+list.length+","+
      (list.item(0) instanceof DOMRect)+","+
      (list[0] instanceof DOMRect)+","+vals.join("+")+","+
      list.item(99);});
  T("brand",function(){
    var g=Object.getOwnPropertyDescriptor(
      DOMRectReadOnly.prototype,"x").get;
    return g.call({});});
  return out.join("\n");
 "##,
    ),
    (
        "sheet",
        r##"
  var out=[];
  function T(l,f){try{out.push(l+"="+f());}
    catch(e){out.push(l+"=throw:"+e.name+":"+e.message);}}
  var sheets=document.styleSheets;
  var sheet=sheets[0];
  T("list",function(){
    var vals=[];
    for(var s of sheets)vals.push(s===sheet);
    return (sheets instanceof StyleSheetList)+","+
      sheets.length+","+(sheets.item(0)===sheet)+","+
      sheets.item(9)+","+vals.join("+");});
  T("sheetShape",function(){
    return sheet.type+","+sheet.href+","+
      (sheet.ownerNode===document.getElementById("sheet"))+
      ","+sheet.parentStyleSheet+","+sheet.ownerRule+","+
      JSON.stringify(sheet.title)+","+sheet.disabled+","+
      (sheet instanceof CSSStyleSheet)+","+
      (sheet instanceof StyleSheet);});
  T("rules",function(){
    var rules=sheet.cssRules;
    return (rules instanceof CSSRuleList)+","+rules.length+
      ","+(rules===sheet.rules)+","+
      (rules[0] instanceof CSSStyleRule)+","+
      (rules[0] instanceof CSSRule)+","+rules[0].type+","+
      rules[0].selectorText+","+rules[0].cssText;});
  T("ruleStyle",function(){
    var rule=sheet.cssRules[0];
    return (rule.style instanceof CSSStyleDeclaration)+","+
      rule.style.cssText+","+rule.style.color+","+
      (rule.style.parentRule===rule)+","+
      (rule.parentStyleSheet===sheet)+","+rule.parentRule;});
  T("mediaRule",function(){
    var rule=sheet.cssRules[1];
    return (rule instanceof CSSMediaRule)+","+
      (rule instanceof CSSConditionRule)+","+rule.type+","+
      rule.conditionText+","+
      (rule.media instanceof MediaList)+","+
      rule.media.mediaText+","+rule.cssRules.length+","+
      rule.cssRules[0].selectorText;});
  T("mediaList",function(){
    var media=sheet.media;
    media.appendMedium("screen");
    media.appendMedium("(max-width: 600px)");
    var before=media.length+","+media.item(0)+","+
      media[1]+","+media.mediaText;
    media.deleteMedium("screen");
    return before+"|"+media.length+","+media.mediaText;});
  T("mediaListBad",function(){
    return sheet.media.deleteMedium("print");});
  T("elementSheet",function(){
    var el=document.getElementById("sheet");
    return (el.sheet===sheet)+","+
      (el.sheet===el.sheet);});
  T("constructed",function(){
    var s=new CSSStyleSheet({media:"screen",disabled:true});
    s.replaceSync(".a { color: red; } .b { width: 1px; }");
    return s.cssRules.length+","+s.cssRules[0].selectorText+
      ","+s.disabled+","+s.media.mediaText+","+s.ownerNode+
      ","+s.href;});
  T("insertDelete",function(){
    var s=new CSSStyleSheet();
    s.replaceSync(".a { color: red; }");
    var idx=s.insertRule(".b { width: 2px; }",0);
    var before=idx+","+s.cssRules.length+","+
      s.cssRules[0].selectorText;
    s.deleteRule(0);
    return before+"|"+s.cssRules.length+","+
      s.cssRules[0].selectorText;});
  T("insertBad",function(){
    var s=new CSSStyleSheet();
    var r=[];
    try{s.insertRule(".a { color: red; }",5);}
    catch(e){r.push(e.name+":"+e.message);}
    try{s.insertRule("not a rule");}
    catch(e){r.push(e.name+":"+e.message);}
    try{s.deleteRule(0);}
    catch(e){r.push(e.name+":"+e.message);}
    return r.join("|");});
  T("replaceSyncDoc",function(){
    return sheet.replaceSync(".x { color: blue; }");});
  T("ruleMutate",function(){
    var s=new CSSStyleSheet();
    s.replaceSync(".a { color: red; }");
    var rule=s.cssRules[0];
    rule.style.setProperty("color","blue","important");
    rule.selectorText=".z";
    return rule.cssText+"|"+s.cssRules[0].cssText;});
  T("addRemoveRule",function(){
    var s=new CSSStyleSheet();
    var idx=s.addRule(".a","color: red;");
    var before=idx+","+s.cssRules[0].cssText;
    s.removeRule(0);
    return before+"|"+s.cssRules.length;});
  T("adopted",function(){
    var s=new CSSStyleSheet();
    s.replaceSync(".a { color: red; }");
    document.adoptedStyleSheets=[s];
    var got=document.adoptedStyleSheets;
    var r=got.length+","+(got[0]===s)+","+
      Object.isFrozen(got);
    document.adoptedStyleSheets=[];
    return r+","+document.adoptedStyleSheets.length;});
  T("adoptedBad",function(){
    document.adoptedStyleSheets=[{}];
    return "no-throw";});
  T("brand",function(){
    return CSSStyleSheet.prototype.insertRule.call({},
      ".a {}");});
  return out.join("\n");
 "##,
    ),
    (
        "screen-vv",
        r##"
  var out=[];
  function T(l,f){try{out.push(l+"="+f());}
    catch(e){out.push(l+"=throw:"+e.name+":"+e.message);}}
  T("screen",function(){
    return screen.width+","+screen.height+","+
      screen.availWidth+","+screen.availHeight+","+
      screen.colorDepth+","+screen.pixelDepth+","+
      (screen instanceof Screen)+","+
      Object.prototype.toString.call(screen);});
  T("orientation",function(){
    var o=screen.orientation;
    return (o instanceof ScreenOrientation)+","+o.type+","+
      o.angle+","+typeof o.addEventListener;});
  T("vv",function(){
    return visualViewport.width+","+visualViewport.height+
      ","+visualViewport.scale+","+visualViewport.offsetLeft+
      ","+visualViewport.offsetTop+","+
      visualViewport.pageLeft+","+visualViewport.pageTop+","+
      typeof visualViewport.addEventListener;});
  T("brandScreen",function(){
    var g=Object.getOwnPropertyDescriptor(
      Screen.prototype,"width").get;
    return g.call({});});
  T("brandVV",function(){
    var g=Object.getOwnPropertyDescriptor(
      VisualViewport.prototype,"width").get;
    return g.call({});});
  return out.join("\n");
 "##,
    ),
    (
        "brand-errors",
        r##"
  var out=[];
  function T(l,f){try{out.push(l+"="+f());}
    catch(e){out.push(l+"=throw:"+e.name+":"+e.message);}}
  T("token",function(){
    return DOMTokenList.prototype.add.call({},"x");});
  T("storage",function(){
    return Storage.prototype.setItem.call({},"k","v");});
  T("perf",function(){
    return Performance.prototype.mark.call({},"m");});
  T("po",function(){
    return PerformanceObserver.prototype.observe.call({},
      {entryTypes:["mark"]});});
  T("mql",function(){
    return MediaQueryList.prototype.addEventListener
      .call({},"change",function(){});});
  T("rect",function(){
    return DOMRect.prototype.toJSON.call({});});
  T("sheet",function(){
    var g=Object.getOwnPropertyDescriptor(
      CSSStyleSheet.prototype,"cssRules").get;
    return g.call({});});
  T("rule",function(){
    var g=Object.getOwnPropertyDescriptor(
      CSSRule.prototype,"cssText").get;
    return g.call({});});
  T("mediaList",function(){
    return MediaList.prototype.item.call({},0);});
  T("manager",function(){
    return StorageManager.prototype.estimate.call({});});
  return out.join("\n");
 "##,
    ),
];

const ASYNC: &[(&str, &str)] = &[
    (
        "mutation-delivery",
        r##"
  var d=document.getElementById("d");
  var para=document.getElementById("para");
  var mo=new MutationObserver(function(records,observer){
    var r=records[0];
    out.push("cb:this="+(this===mo)+",args="+arguments.length+
      ",observer="+(observer===mo)+",n="+records.length);
    out.push("rec:"+(r instanceof MutationRecord)+","+r.type+
      ","+(r.target===d)+","+r.attributeName+","+r.oldValue+
      ","+r.attributeNamespace+","+
      (r.addedNodes instanceof NodeList)+","+
      r.addedNodes.length+","+r.removedNodes.length+","+
      Object.keys(r).join("+")+","+
      Object.prototype.toString.call(r));
    var r2=records[1];
    if(r2)out.push("rec2:"+r2.type+","+
      (r2.target===para.firstChild)+","+r2.oldValue);
  });
  mo.observe(d,{attributes:true,attributeOldValue:true,
    childList:true,characterData:true,subtree:true});
  d.setAttribute("data-x","2");
  para.firstChild.data="bye";
  out.push("sync");
 "##,
    ),
    (
        "mutation-takerecords",
        r##"
  var d=document.getElementById("d");
  var mo=new MutationObserver(function(){
    out.push("cb-fired");
  });
  mo.observe(d,{attributes:true});
  d.setAttribute("data-x","9");
  var records=mo.takeRecords();
  out.push("taken:"+records.length+","+
    (records[0] instanceof MutationRecord)+","+
    records[0].type+","+records[0].attributeName);
  mo.disconnect();
  d.setAttribute("data-x","10");
  out.push("after:"+mo.takeRecords().length);
 "##,
    ),
    (
        "performance-observer",
        r##"
  performance.mark("pre",{startTime:1});
  var po=new PerformanceObserver(function(list,observer){
    out.push("cb:this="+(this===po)+",observer="+
      (observer===po)+","+
      (list instanceof PerformanceObserverEntryList)+","+
      list.getEntries().map(function(e){
        return e.entryType+":"+e.name;}).join("+")+","+
      list.getEntriesByType("mark").length+","+
      list.getEntriesByName("pre").length);
  });
  po.observe({entryTypes:["mark","measure"],buffered:true});
  performance.mark("post",{startTime:2});
  performance.measure("mm",{start:0,duration:1});
  setTimeout(function(){
    po.disconnect();
    performance.mark("late",{startTime:3});
    out.push("taken:"+po.takeRecords().length);
  },0);
 "##,
    ),
    (
        "performance-observer-errors",
        r##"
  function T2(l,f){try{out.push(l+":"+f());}
    catch(e){out.push(l+":throw:"+e.name+":"+e.message);}}
  var po=new PerformanceObserver(function(){});
  T2("empty",function(){return po.observe({entryTypes:[]});});
  T2("typeBuffered",function(){
    return po.observe({type:"mark",buffered:true});});
  T2("both",function(){
    return po.observe({type:"mark",entryTypes:["mark"]});});
  T2("unsupported",function(){
    po.observe({type:"paint",buffered:true});
    return "ok";});
  T2("noArgs",function(){return po.observe();});
  po.disconnect();
 "##,
    ),
    (
        "storage-no-self-event-and-manager",
        r##"
  var n=0;
  window.addEventListener("storage",function(){n++;});
  localStorage.clear();
  localStorage.setItem("k","v");
  navigator.storage.estimate().then(function(est){
    out.push("estimate:"+typeof est.usage+","+est.quota+","+
      (est.usage>0));
    return navigator.storage.persisted();
  }).then(function(p){
    out.push("persisted:"+p);
    return navigator.storage.persist();
  }).then(function(p){
    out.push("persist:"+p+",events:"+n);
    localStorage.clear();
  });
 "##,
    ),
    (
        "sheet-replace-promise",
        r##"
  var s=new CSSStyleSheet();
  s.replace(".a { color: red; }").then(function(sheet){
    out.push("replaced:"+(sheet===s)+","+
      s.cssRules[0].selectorText);
    return document.styleSheets[0].replace(".x {}");
  }).then(function(){
    out.push("doc-replace:no-throw");
  },function(e){
    out.push("doc-replace:reject:"+e.name+":"+e.message);
  });
 "##,
    ),
];

const HOST_STEP: &[(&str, &str)] = &[
    (
        "resize-initial-entry",
        r##"
  var d=document.getElementById("d");
  var ro=new ResizeObserver(function(entries,observer){
    var e=entries[0];
    out.push("ro:this="+(this===ro)+",observer="+
      (observer===ro)+",n="+entries.length);
    out.push("entry:"+(e instanceof ResizeObserverEntry)+","+
      (e.target===d)+","+
      (e.contentRect instanceof DOMRectReadOnly)+","+
      e.contentRect.width+","+e.contentRect.height+","+
      Object.keys(e).join("+"));
    out.push("boxes:"+e.borderBoxSize.length+","+
      (e.borderBoxSize[0] instanceof ResizeObserverSize)+","+
      e.borderBoxSize[0].inlineSize+","+
      e.borderBoxSize[0].blockSize+","+
      Object.isFrozen(e.borderBoxSize)+","+
      e.contentBoxSize[0].inlineSize+","+
      e.devicePixelContentBoxSize[0].inlineSize);
  });
  ro.observe(d);
  out.push("sync");
 "##,
    ),
    (
        "resize-unobserve-disconnect",
        r##"
  var d=document.getElementById("d");
  var a=document.getElementById("a");
  var ro=new ResizeObserver(function(entries){
    out.push("ro:"+entries.map(function(e){
      return e.target.id;}).join("+"));
  });
  ro.observe(d);
  ro.observe(a);
  ro.unobserve(a);
  var ro2=new ResizeObserver(function(){
    out.push("ro2-fired");
  });
  ro2.observe(d);
  ro2.disconnect();
  out.push("sync");
 "##,
    ),
    (
        "intersection-initial-entry",
        r##"
  var d=document.getElementById("d");
  var io=new IntersectionObserver(function(entries,observer){
    var e=entries[0];
    out.push("io:this="+(this===io)+",observer="+
      (observer===io)+",n="+entries.length);
    out.push("entry:"+(e instanceof IntersectionObserverEntry)+
      ","+(e.target===d)+","+e.intersectionRatio+","+
      e.isIntersecting+","+typeof e.time+","+
      Object.keys(e).join("+"));
    out.push("rects:"+
      (e.boundingClientRect instanceof DOMRectReadOnly)+","+
      e.boundingClientRect.width+","+
      e.boundingClientRect.height+","+
      (e.intersectionRect instanceof DOMRectReadOnly)+","+
      e.intersectionRect.width+","+e.intersectionRect.height+
      ","+(e.rootBounds instanceof DOMRectReadOnly)+","+
      e.rootBounds.width+","+e.rootBounds.height);
  });
  io.observe(d);
  out.push("sync");
 "##,
    ),
    (
        "intersection-takerecords-unobserve",
        r##"
  var d=document.getElementById("d");
  var io=new IntersectionObserver(function(){
    out.push("io-fired");
  });
  io.observe(d);
  var taken=io.takeRecords();
  out.push("taken:"+taken.length);
  var io2=new IntersectionObserver(function(){
    out.push("io2-fired");
  });
  io2.observe(d);
  io2.unobserve(d);
  out.push("sync");
 "##,
    ),
];

#[test]
fn css_obs_sync_differential() {
    let (_g, mut realm) = realm();
    let mismatches = run_differential(&mut realm, SYNC, 0);
    report("sync", SYNC.len(), &mismatches);
}

#[test]
fn css_obs_async_differential() {
    let (_g, mut realm) = realm();
    let mismatches = run_differential(&mut realm, ASYNC, 1);
    report("async", ASYNC.len(), &mismatches);
}

#[test]
fn css_obs_host_step_differential() {
    let (_g, mut realm) = realm();
    let mismatches = run_differential(&mut realm, HOST_STEP, 2);
    report("host-step", HOST_STEP.len(), &mismatches);
}

/// MediaQueryList change firing on viewport resize: the
/// renderer dispatches window resize after set_viewport;
/// both engines must fire change (family resize listener)
/// with the new matches value.
#[test]
fn css_obs_mql_change_on_resize() {
    let (_g, mut realm) = realm();
    let script = "\
        globalThis.__out = []; \
        var mql = matchMedia('(max-width: 600px)'); \
        mql.addEventListener('change', function (e) { \
          __out.push('change:' + e.matches + ':' + e.media + \
            ':' + (e.target === mql) + ':' + \
            (e instanceof MediaQueryListEvent)); }); \
        mql.onchange = function (e) { \
          __out.push('onchange:' + e.matches); }; \
        window.addEventListener('resize', function () { \
          __out.push('resize:' + window.innerWidth); }); \
        __out.push('initial:' + mql.matches);";
    // QuickJS
    let mut tab = TabJs::new(&RealmConfig::default()).expect("quickjs tab");
    tab.set_dom_host(Box::new(diff_host()));
    tab.set_fetch_backend(std::sync::Arc::new(OriginBackend));
    tab.eval_script(script, "mql.js").expect("quick mql script");
    tab.set_viewport(500.0, 700.0);
    tab.dispatch_window_event("resize");
    let _ = tab.run_until_idle();
    let quick = tab
        .eval_value("__out.join('|')")
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    // tok-js
    tok_setup(&mut realm);
    realm.set_virtual_clock(false);
    realm
        .eval(EvalKind::Classic, script, "mql.js")
        .expect("tok mql script");
    realm.set_viewport(500.0, 700.0);
    let _ = realm.dispatch_host_event("window", "resize");
    let tok = realm
        .eval_expr("__out.join('|')")
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    realm.set_viewport(1024.0, 768.0);
    tok_teardown(&mut realm);
    assert_eq!(format!("{quick:?}"), format!("{tok:?}"));
    let text = format!("{quick:?}");
    assert!(
        text.contains("change:true"),
        "mql change did not fire: {text}"
    );
}

/// Cross-tab storage event shape via each engine's host
/// dispatch entry point.
#[test]
fn css_obs_storage_event_dispatch() {
    let (_g, mut realm) = realm();
    let script = "\
        globalThis.__out = []; \
        window.addEventListener('storage', function (e) { \
          __out.push([e.type, e.key, e.oldValue, e.newValue, \
            e.url, e.storageArea === localStorage, \
            e instanceof StorageEvent, e instanceof Event, \
            e.target === window].join(',')); });";
    let mut tab = TabJs::new(&RealmConfig::default()).expect("quickjs tab");
    tab.set_dom_host(Box::new(diff_host()));
    tab.set_fetch_backend(std::sync::Arc::new(OriginBackend));
    tab.eval_script(script, "storage.js")
        .expect("quick storage script");
    tab.dispatch_storage_event(Some("k"), Some("old"), Some("new"), "https://example.com/")
        .expect("quick dispatch_storage_event");
    let quick = tab
        .eval_value("__out.join('|')")
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));

    tok_setup(&mut realm);
    realm.set_virtual_clock(false);
    realm
        .eval(EvalKind::Classic, script, "storage.js")
        .expect("tok storage script");
    realm
        .dispatch_storage_event(
            true,
            Some("k"),
            Some("old"),
            Some("new"),
            "https://example.com/",
        )
        .expect("tok dispatch_storage_event");
    let tok = realm
        .eval_expr("__out.join('|')")
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    tok_teardown(&mut realm);
    assert_eq!(format!("{quick:?}"), format!("{tok:?}"));
    assert!(format!("{quick:?}").contains("storage,k,old,new"));
}

/// Resource entries from fetch + XHR completions.
#[test]
fn css_obs_resource_entries() {
    let (_g, mut realm) = realm();
    let script = "\
        globalThis.__out = []; \
        fetch('https://example.com/data.txt') \
          .then(function (r) { return r.text(); }) \
          .then(function (text) { \
            __out.push('fetch:' + text); \
            var xhr = new XMLHttpRequest(); \
            xhr.open('GET', 'https://example.com/xhr.txt'); \
            xhr.onload = function () { \
              __out.push('xhr:' + xhr.status + ':' + \
                xhr.responseText); \
              var entries = \
                performance.getEntriesByType('resource'); \
              entries.forEach(function (e) { \
                __out.push('res:' + e.initiatorType + ':' + \
                  e.responseStatus + ':' + \
                  (e instanceof PerformanceResourceTiming) + \
                  ':' + (e.name.indexOf('example.com') >= 0) + \
                  ':' + (e.duration >= 0)); }); \
            }; \
            xhr.send(); \
          });";
    let mut tab = TabJs::new(&RealmConfig::default()).expect("quickjs tab");
    tab.set_dom_host(Box::new(diff_host()));
    tab.set_fetch_backend(std::sync::Arc::new(OkBackend));
    let _ = tab.eval_script(script, "res.js");
    let _ = tab.run_until_idle();
    let quick = tab
        .eval_value("__out.join('|')")
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));

    realm.set_dom_host(Box::new(diff_host()));
    realm.set_fetch_backend(std::sync::Arc::new(OkBackend));
    realm.set_visible(true);
    realm.take_script_errors();
    realm.take_console_lines();
    realm.reset_observers_custom_elements_selection();
    let _ = realm.eval_expr("__plutoResetStageL()");
    realm.set_virtual_clock(true);
    let _ = realm.eval(EvalKind::Classic, script, "res.js");
    let _ = realm.script_task_checkpoint();
    let _ = realm.run_until_idle();
    let tok = realm
        .eval_expr("__out.join('|')")
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    tok_teardown(&mut realm);
    assert_eq!(format!("{quick:?}"), format!("{tok:?}"));
    let text = format!("{quick:?}");
    assert!(text.contains("res:fetch:200:true"), "{text}");
    assert!(text.contains("res:xmlhttprequest:200:true"), "{text}");
}

/// Reset restores shape: perf timeline + mql registry clear,
/// interfaces still installed (domcore precedent).
#[test]
fn css_obs_reset_restores_shape() {
    let (_g, mut realm) = realm();
    tok_setup(&mut realm);
    realm.set_virtual_clock(false);
    let before = realm
        .eval_expr(
            "(function () { performance.mark('x'); \
             matchMedia('(max-width: 600px)') \
               .addEventListener('change', function () {}); \
             return performance.getEntriesByType('mark') \
               .length + ',' + \
               (typeof CSSStyleDeclaration) + ',' + \
               (localStorage instanceof Storage); })()",
        )
        .expect("before reset");
    let _ = realm.eval_expr("__plutoResetStageL()");
    let after = realm
        .eval_expr(
            "(function () { return performance \
               .getEntriesByType('mark').length + ',' + \
               (typeof CSSStyleDeclaration) + ',' + \
               (localStorage instanceof Storage) + ',' + \
               (performance instanceof Performance); })()",
        )
        .expect("after reset");
    tok_teardown(&mut realm);
    assert_eq!(format!("{before:?}"), "String(\"1,function,true\")");
    assert_eq!(format!("{after:?}"), "String(\"0,function,true,true\")");
}

/// Opaque origin (no fetch backend): storage length reads
/// 0, other ops throw SecurityError (house shape).
#[test]
fn css_obs_storage_opaque_origin() {
    let (_g, mut realm) = realm();
    realm.set_dom_host(Box::new(diff_host()));
    realm.clear_fetch_backend();
    realm.set_virtual_clock(false);
    let value = realm
        .eval_expr(
            "(function () { var out = []; \
             try { out.push('len:' + localStorage.length); } \
             catch (e) { out.push('len-throw:' + e.name + ':' + e.message); } \
             try { localStorage.getItem('k'); out.push('no-throw'); } \
             catch (e) { out.push(e.name + ':' + e.message); } \
             return out.join('|'); })()",
        )
        .expect("opaque storage eval");
    realm.clear_dom_host();
    assert_eq!(
        format!("{value:?}"),
        "String(\"len:0|SecurityError:storage is unavailable for an opaque origin\")"
    );
}
