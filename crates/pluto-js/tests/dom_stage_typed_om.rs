//! CSS Typed OM + Houdini-ish + CSSOM tail round R18
//! differential tests (Erin 2026-12-18 "continue to do
//! rounds and rounds of js api's"; beyond-100 list in
//! tok-js/docs/WEB-API-NEXT.md). One shared family file
//! (src/bindings/typed_om_family.js, QuickJS via
//! api178.rs, tok-js prelude parts 32/33/34 split for
//! bytecode budget). No paint/layout/animation worklet
//! host exists, so addModule asserts honest rejection;
//! numeric algebra, style maps, registerProperty,
//! CSS.supports/escape and the rule tail assert real
//! behaviour identical in both engines.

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
    realm.reset_typed_om();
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
        eprintln!("typed-om {label}: {total}/{total} identical");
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
 var names=["CSSStyleValue","CSSNumericValue","CSSUnitValue","CSSKeywordValue","CSSMathValue","CSSMathSum","CSSMathProduct","CSSMathNegate","CSSMathInvert","CSSMathMin","CSSMathMax","CSSMathClamp","CSSVariableReferenceValue","CSSUnparsedValue","CSSNumericArray","CSSTransformValue","CSSTransformComponent","CSSTranslate","CSSRotate","CSSScale","CSSSkew","CSSSkewX","CSSSkewY","CSSMatrixComponent","CSSPerspective","CSSImageValue","StylePropertyMap","StylePropertyMapReadOnly","Worklet","CSSGroupingRule","CSSCounterStyleRule","CSSPropertyRule","CSSLayerBlockRule","CSSLayerStatementRule","CSSContainerRule","CSSScopeRule","CSSStartingStyleRule","CSSFontFeatureValuesRule","CSSFontPaletteValuesRule","CSSPositionTryRule","CSSViewTransitionRule","CSSNestedDeclarations","CSSDocumentRule","CSSFontFaceRule","CSSConditionRule","MediaQueryList"];
 var out=[];
 for(var i=0;i<names.length;i++){var c=globalThis[names[i]];out.push(names[i]+":"+typeof c+"/"+(c&&c.name)+"/"+(c&&c.length));}
 out.push("absent:"+typeof PaintWorkletGlobalScope+"/"+typeof LayoutWorkletGlobalScope);
 out.push("css:"+typeof CSS+"/"+Object.prototype.toString.call(CSS)+"/"+typeof CSS.supports+"/"+CSS.supports.length+"/"+typeof CSS.escape+"/"+typeof CSS.registerProperty+"/"+Object.prototype.toString.call(CSS.paintWorklet)+"/"+(CSS.paintWorklet instanceof Worklet)+"/"+typeof CSS.paintWorklet.addModule);
 out.push("factories:"+CSS.px(1)+"/"+CSS.percent(50)+"/"+CSS.number(2)+"/"+CSS.deg(90)+"/"+CSS.s(1)+"/"+CSS.ms(5)+"/"+CSS.hz(2)+"/"+CSS.fr(1)+"/"+CSS.in(1)+"/"+CSS.em(1));
 out.push("chains:"+(CSS.px(1) instanceof CSSUnitValue)+"/"+(CSS.px(1) instanceof CSSNumericValue)+"/"+(CSS.px(1) instanceof CSSStyleValue)+"/"+(new CSSKeywordValue("auto") instanceof CSSStyleValue)+"/"+(new CSSMathSum(CSS.px(1)) instanceof CSSMathValue)+"/"+(new CSSTranslate(CSS.px(1),CSS.px(2)) instanceof CSSTransformComponent));
 out.push("tags:"+Object.prototype.toString.call(CSS.px(1))+"/"+Object.prototype.toString.call(new CSSKeywordValue("auto"))+"/"+Object.prototype.toString.call(new CSSMathMin(CSS.px(1)))+"/"+Object.prototype.toString.call(CSSStyleValue.parse("background-image","url(x.png)")));
 var gd=Object.getOwnPropertyDescriptor(globalThis,"CSSUnitValue");
 out.push("globalDesc:"+gd.enumerable+"/"+gd.writable+"/"+gd.configurable);
 out.push("protoKeys:"+Object.getOwnPropertyNames(CSSNumericValue.prototype).sort().join(","));
 out.push("unitKeys:"+Object.getOwnPropertyNames(CSSUnitValue.prototype).sort().join(","));
 out.push("mapKeys:"+Object.getOwnPropertyNames(StylePropertyMap.prototype).sort().join(",")+"/"+Object.getOwnPropertyNames(StylePropertyMapReadOnly.prototype).sort().join(","));
 out.push("elem:"+typeof Element.prototype.computedStyleMap+"/"+Object.getOwnPropertyNames(Element.prototype).filter(function(n){return n.indexOf("StyleMap")>=0;}).join(","));
 return out.join(";");
"##,
    ),
    (
        "numeric-ctors",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 var u=new CSSUnitValue(10,"px");
 out.push("unit:"+u.value+"/"+u.unit+"/"+String(u)+"/"+Object.keys(u).length);
 u.value=2.5; out.push("set:"+String(u));
 out.push("unitRo:"+t(function(){u.unit="em";return u.unit;}));
 out.push("badUnit:"+t(function(){return new CSSUnitValue(1,"bogus");}));
 out.push("nan:"+t(function(){return new CSSUnitValue(NaN,"px");}));
 out.push("inf:"+t(function(){return CSS.px(Infinity);}));
 out.push("percent:"+new CSSUnitValue(50,"percent")+"/"+new CSSUnitValue(50,"PERCENT").unit);
 out.push("hz:"+new CSSUnitValue(2,"Hz").unit+"/"+String(CSS.khz(1)));
 var k=new CSSKeywordValue("auto");
 out.push("keyword:"+k.value+"/"+String(k));
 k.value="none"; out.push("keywordSet:"+String(k));
 out.push("badKeyword:"+t(function(){return new CSSKeywordValue("two words");}));
 out.push("sum:"+new CSSMathSum(CSS.px(1),CSS.percent(2))+"/"+new CSSMathSum(CSS.px(1),CSS.percent(2)).operator+"/"+new CSSMathSum(CSS.px(1),CSS.percent(2)).values.length+"/"+String(new CSSMathSum(CSS.px(1),CSS.percent(2)).values[1]));
 out.push("product:"+new CSSMathProduct(2,CSS.px(3))+"/"+new CSSMathProduct(2,CSS.px(3)).operator);
 out.push("negate:"+new CSSMathNegate(CSS.px(3))+"/"+String(new CSSMathNegate(CSS.px(3)).value));
 out.push("invert:"+new CSSMathInvert(CSS.px(3))+"/"+new CSSMathInvert(CSS.px(3)).operator);
 out.push("minmax:"+new CSSMathMin(CSS.px(1),CSS.percent(2))+"/"+new CSSMathMax(CSS.px(1),CSS.em(2)));
 var clamp=new CSSMathClamp(CSS.px(1),CSS.vw(2),CSS.px(3));
 out.push("clamp:"+clamp+"/"+clamp.lower+"/"+clamp.value+"/"+clamp.upper+"/"+clamp.operator);
 out.push("emptySum:"+t(function(){return new CSSMathSum();}));
 out.push("badArg:"+t(function(){return new CSSMathSum("1px");}));
 out.push("clampArity:"+t(function(){return new CSSMathClamp(CSS.px(1),CSS.px(2));}));
 var arr=new CSSMathSum(CSS.px(1),CSS.px(2)).values;
 out.push("numericArray:"+Object.prototype.toString.call(arr)+"/"+arr.length+"/"+arr[0]+"/"+Array.from(arr).join("+"));
 return out.join(";");
"##,
    ),
    (
        "numeric-algebra",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("add:"+CSS.px(10).add(CSS.px(5))+"/"+CSS.px(10).add(CSS.percent(5))+"/"+CSS.in(1).add(CSS.px(0))+"/"+CSS.number(1).add(2));
 out.push("sub:"+CSS.px(10).sub(CSS.px(3))+"/"+CSS.percent(50).sub(CSS.px(1)));
 out.push("mul:"+CSS.px(10).mul(2)+"/"+CSS.number(3).mul(CSS.em(2))+"/"+CSS.px(2).mul(CSS.px(3)));
 out.push("div:"+CSS.px(10).div(4)+"/"+CSS.px(96).div(CSS.in(1))+"/"+CSS.px(10).div(CSS.s(2)));
 out.push("divZero:"+t(function(){return CSS.px(1).div(0);}));
 out.push("minmax:"+CSS.px(10).min(CSS.px(3),CSS.px(7))+"/"+CSS.px(10).max(CSS.percent(3))+"/"+CSS.deg(10).min(CSS.turn(1)));
 out.push("equals:"+CSS.in(1).equals(CSS.px(96))+"/"+CSS.px(1).equals(CSS.em(1))+"/"+CSS.px(1).add(CSS.percent(2)).equals(CSS.percent(2).add(CSS.px(1)))+"/"+CSS.number(2).equals(2));
 out.push("to:"+CSS.in(1).to("px")+"/"+CSS.px(96).to("in")+"/"+CSS.turn(1).to("deg")+"/"+CSS.s(1).to("ms")+"/"+CSS.dppx(1).to("dpi")+"/"+CSS.px(1).add(CSS.in(1)).to("px"));
 out.push("toBad:"+t(function(){return CSS.em(1).to("px");})+"|"+t(function(){return CSS.px(1).to("deg");})+"|"+t(function(){return CSS.px(1).to("bogus");}));
 out.push("toSum:"+CSS.px(10).add(CSS.percent(5)).toSum("px","percent")+"/"+CSS.in(1).toSum("px")+"/"+CSS.px(1).toSum());
 out.push("type:"+JSON.stringify(CSS.px(1).type())+"/"+JSON.stringify(CSS.percent(1).type())+"/"+JSON.stringify(CSS.number(1).type())+"/"+JSON.stringify(CSS.px(1).add(CSS.percent(1)).type())+"/"+JSON.stringify(CSS.px(1).mul(CSS.px(1)).type()));
 out.push("negInvert:"+CSS.px(3).neg()+"/"+CSS.number(4).invert()+"/"+CSS.px(2).invert());
 out.push("incompatible:"+t(function(){return CSS.px(1).add(CSS.deg(1));})+"|"+t(function(){return CSS.number(1).add(CSS.px(1));}));
 out.push("mathSimplify:"+CSS.px(1).add(CSS.percent(2)).add(CSS.px(3))+"/"+CSS.px(5).sub(CSS.px(5)));
 return out.join(";");
"##,
    ),
    (
        "numeric-parse",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("parse:"+CSSNumericValue.parse("10px")+"/"+CSSNumericValue.parse("-2.5em")+"/"+CSSNumericValue.parse("50%")+"/"+CSSNumericValue.parse("0")+"/"+Object.prototype.toString.call(CSSNumericValue.parse("10px")));
 out.push("calc:"+CSSNumericValue.parse("calc(1px + 2%)")+"/"+CSSNumericValue.parse("calc(2 * 3px)")+"/"+CSSNumericValue.parse("calc(10px / 2)")+"/"+CSSNumericValue.parse("calc((1px + 2px) * 3)")+"/"+CSSNumericValue.parse("calc(-1px)"));
 out.push("minmaxclamp:"+CSSNumericValue.parse("min(1px, 2%)")+"/"+CSSNumericValue.parse("max(1px, 2px)")+"/"+CSSNumericValue.parse("clamp(1px, 2vw, 3px)"));
 out.push("nested:"+CSSNumericValue.parse("calc(min(10px, 5%) + 1px)"));
 out.push("bad:"+t(function(){return CSSNumericValue.parse("red");})+"|"+t(function(){return CSSNumericValue.parse("10bogus");})+"|"+t(function(){return CSSNumericValue.parse("calc(1px+2px)");})+"|"+t(function(){return CSSNumericValue.parse("");}));
 out.push("styleParse:"+CSSStyleValue.parse("width","10px")+"/"+Object.prototype.toString.call(CSSStyleValue.parse("width","10px"))+"/"+CSSStyleValue.parse("display","flex")+"/"+Object.prototype.toString.call(CSSStyleValue.parse("display","flex"))+"/"+CSSStyleValue.parse("opacity","0.5")+"/"+CSSStyleValue.parse("color","red")+"/"+CSSStyleValue.parse("color","rgb(1, 2, 3)"));
 out.push("parseAll:"+CSSStyleValue.parseAll("margin","1px 2px").join("+")+"/"+CSSStyleValue.parseAll("width","10px").length);
 out.push("parseBad:"+t(function(){return CSSStyleValue.parse("width","red");})+"|"+t(function(){return CSSStyleValue.parse("display","bogus");})+"|"+t(function(){return CSSStyleValue.parse("nope-prop","1px");})+"|"+t(function(){return CSSStyleValue.parse("width","");}));
 out.push("varParse:"+Object.prototype.toString.call(CSSStyleValue.parse("width","var(--x)"))+"/"+CSSStyleValue.parse("width","var(--x, 1px)"));
 out.push("customParse:"+Object.prototype.toString.call(CSSStyleValue.parse("--x","1px solid red"))+"/"+CSSStyleValue.parse("--x","1px solid red"));
 out.push("imageParse:"+Object.prototype.toString.call(CSSStyleValue.parse("background-image","url(x.png)"))+"/"+CSSStyleValue.parse("background-image","linear-gradient(red, blue)"));
 out.push("wide:"+CSSStyleValue.parse("width","inherit")+"/"+Object.prototype.toString.call(CSSStyleValue.parse("width","inherit")));
 return out.join(";");
"##,
    ),
    (
        "keyword-unparsed-varref",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 var ref=new CSSVariableReferenceValue("--x");
 out.push("varref:"+ref+"/"+ref.variable+"/"+ref.fallback+"/"+Object.prototype.toString.call(ref));
 var ref2=new CSSVariableReferenceValue("--y",new CSSUnparsedValue("1px"));
 out.push("varrefFb:"+ref2+"/"+String(ref2.fallback));
 ref.variable="--z"; out.push("varrefSet:"+ref);
 out.push("varrefBad:"+t(function(){return new CSSVariableReferenceValue("x");}));
 var un=new CSSUnparsedValue("1px ",new CSSVariableReferenceValue("--x")," solid");
 out.push("unparsed:"+un+"/"+un.length+"/"+un[0]+"/"+Object.prototype.toString.call(un[1])+"/"+Array.from(un).length);
 out.push("unparsedBad:"+t(function(){return new CSSUnparsedValue(3);}));
 out.push("unparsedEmpty:"+new CSSUnparsedValue().length+"/"+String(new CSSUnparsedValue()));
 return out.join(";");
"##,
    ),
    (
        "transform",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 var tr=new CSSTranslate(CSS.px(10),CSS.percent(50));
 out.push("translate:"+tr+"/"+tr.x+"/"+tr.y+"/"+tr.z+"/"+tr.is2D);
 var tr3=new CSSTranslate(CSS.px(1),CSS.px(2),CSS.px(3));
 out.push("translate3d:"+tr3+"/"+tr3.is2D);
 tr.x=CSS.em(2); out.push("translateSet:"+tr);
 var rot=new CSSRotate(CSS.deg(45));
 out.push("rotate:"+rot+"/"+rot.angle+"/"+rot.x+"/"+rot.y+"/"+rot.z+"/"+rot.is2D);
 var rot3=new CSSRotate(1,0,0,CSS.deg(45));
 out.push("rotate3d:"+rot3+"/"+rot3.is2D);
 var sc=new CSSScale(2);
 out.push("scale:"+sc+"/"+sc.x+"/"+sc.y+"/"+sc.z+"/"+sc.is2D);
 out.push("scale3d:"+new CSSScale(1,2,3)+"/"+new CSSScale(1,2,3).is2D);
 out.push("skew:"+new CSSSkew(CSS.deg(10),CSS.deg(20))+"/"+new CSSSkewX(CSS.deg(10))+"/"+new CSSSkewY(CSS.deg(10)));
 out.push("matrixComp:"+new CSSMatrixComponent([1,0,0,1,10,20])+"/"+new CSSMatrixComponent([1,0,0,1,10,20]).is2D+"/"+Object.prototype.toString.call(new CSSMatrixComponent([1,0,0,1,10,20]).matrix));
 out.push("perspective:"+new CSSPerspective(CSS.px(500))+"/"+new CSSPerspective(CSS.px(500)).is2D+"/"+new CSSPerspective(new CSSKeywordValue("none")));
 var tv=new CSSTransformValue([new CSSTranslate(CSS.px(10),CSS.px(20)),new CSSRotate(CSS.deg(90))]);
 out.push("transformValue:"+tv+"/"+tv.length+"/"+tv.is2D+"/"+Object.prototype.toString.call(tv[0])+"/"+Array.from(tv).length);
 var m=tv.toMatrix();
 out.push("toMatrix:"+Object.prototype.toString.call(m)+"/"+Math.round(m.m41)+"/"+Math.round(m.m42)+"/"+Math.round(m.m11)+"/"+Math.round(m.m12));
 out.push("componentMatrix:"+Math.round(new CSSTranslate(CSS.px(5),CSS.px(6)).toMatrix().m41));
 out.push("badComponent:"+t(function(){return new CSSTransformValue([CSS.px(1)]);})+"|"+t(function(){return new CSSTranslate(CSS.deg(1),CSS.px(1));}));
 out.push("parseTransform:"+CSSStyleValue.parse("transform","translate(10px, 20px) rotate(45deg)")+"/"+Object.prototype.toString.call(CSSStyleValue.parse("transform","scale(2)"))+"/"+CSSStyleValue.parse("transform","none"));
 out.push("parseTransformFns:"+CSSStyleValue.parse("transform","translateX(1px) skewY(10deg) matrix(1, 0, 0, 1, 5, 6) perspective(500px)"));
 return out.join(";");
"##,
    ),
    (
        "css-namespace",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("supports:"+CSS.supports("display","flex")+","+CSS.supports("display","bogus")+","+CSS.supports("width","10px")+","+CSS.supports("width","bogus")+","+CSS.supports("color","red")+","+CSS.supports("color","bogus")+","+CSS.supports("nope-prop","x")+","+CSS.supports("--x","anything")+","+CSS.supports("opacity","0.5"));
 out.push("supportsCond:"+CSS.supports("(display: flex)")+","+CSS.supports("display:flex")+","+CSS.supports("(display: flex) and (width: 1px)")+","+CSS.supports("(display: bogus) or (display: flex)")+","+CSS.supports("not (display: bogus)")+","+CSS.supports("(foo: bar)"));
 out.push("supportsSelector:"+CSS.supports("selector(a)")+","+CSS.supports("selector(a b)")+","+CSS.supports("selector(a>b)")+","+CSS.supports("selector(a > b)")+","+CSS.supports("selector(>>>)"));
 out.push("supportsWide:"+CSS.supports("border-left-style","initial")+","+CSS.supports("color","revert-rule")+","+CSS.supports("display","flex !important"));
 out.push("escape:"+CSS.escape("hello")+"|"+CSS.escape("1abc")+"|"+CSS.escape("-1")+"|"+CSS.escape("-")+"|"+CSS.escape("foo bar")+"|"+CSS.escape("a.b")+"|"+CSS.escape("")+"|"+CSS.escape("--x"));
 out.push("worklets:"+Object.prototype.toString.call(CSS.paintWorklet)+"/"+Object.prototype.toString.call(CSS.layoutWorklet)+"/"+Object.prototype.toString.call(CSS.animationWorklet)+"/"+(CSS.layoutWorklet instanceof Worklet));
 out.push("illegalWorklet:"+t(function(){return new Worklet();}));
 return out.join(";");
"##,
    ),
    (
        "stylemap-attribute",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var el=document.getElementById("a");
 var out=[];
 var map=el.attributeStyleMap;
 out.push("identity:"+(map===el.attributeStyleMap)+"/"+Object.prototype.toString.call(map)+"/"+(map instanceof StylePropertyMap)+"/"+(map instanceof StylePropertyMapReadOnly)+"/"+map.size);
 map.set("width",CSS.px(10));
 map.set("color","red");
 map.set("--x","5px");
 out.push("set:"+el.style.cssText+"|"+map.get("width")+"/"+Object.prototype.toString.call(map.get("width"))+"/"+map.get("color")+"/"+map.get("--x")+"/"+map.size+"/"+map.has("width")+"/"+map.has("height")+"/"+map.get("height"));
 map.set("margin","1px 2px");
 out.push("getAll:"+map.getAll("margin").join("+")+"/"+map.get("margin"));
 map.append("transform",new CSSTranslate(CSS.px(1),CSS.px(2)));
 map.append("transform",new CSSRotate(CSS.deg(45)));
 out.push("append:"+el.style.getPropertyValue("transform")+"|"+map.get("transform"));
 out.push("entries:"+Array.from(map.entries()).map(function(e){return e[0]+"="+e[1].join("+");}).join(";"));
 out.push("keys:"+Array.from(map.keys()).join(","));
 var seen=[];map.forEach(function(v,k,m){seen.push(k+"="+(m===map));});
 out.push("forEach:"+seen.join(","));
 out.push("iterator:"+Array.from(map).length);
 map.delete("color");
 out.push("delete:"+el.style.cssText+"|"+map.has("color"));
 out.push("setBad:"+t(function(){map.set("width","red");})+"|"+t(function(){map.set("nope-prop","1px");})+"|"+t(function(){map.set("width");}));
 map.clear();
 out.push("clear:"+map.size+"/"+el.getAttribute("style"));
 return out.join(";");
"##,
    ),
    (
        "stylemap-computed",
        r##"
 var el=document.getElementById("a");
 var out=[];
 el.style.width="10px";
 el.style.color="red";
 el.style.setProperty("--x","5px");
 var parent=el.parentElement;
 parent.style.setProperty("--inherited","7px");
 var computed=el.computedStyleMap();
 out.push("computed:"+Object.prototype.toString.call(computed)+"/"+(computed instanceof StylePropertyMapReadOnly)+"/"+(computed instanceof StylePropertyMap)+"/"+computed.get("width")+"/"+computed.get("color")+"/"+computed.get("--x")+"/"+computed.get("--inherited")+"/"+computed.has("width"));
 out.push("computedNew:"+(el.computedStyleMap()!==computed));
 out.push("computedKeys:"+Array.from(computed.keys()).sort().join(","));
 out.push("mql:"+Object.prototype.toString.call(matchMedia("(min-width: 1px)"))+"/"+matchMedia("(min-width: 1px)").matches+"/"+matchMedia("(min-width: 99999px)").matches);
 return out.join(";");
"##,
    ),
    (
        "register-property",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var el=document.getElementById("a");
 var out=[];
 out.push("register:"+CSS.registerProperty({name:"--size",syntax:"<length>",inherits:false,initialValue:"0px"}));
 out.push("computedFallback:"+el.computedStyleMap().get("--size")+"/"+Object.prototype.toString.call(el.computedStyleMap().get("--size")));
 el.attributeStyleMap.set("--size",CSS.px(12));
 out.push("setTyped:"+el.style.cssText+"|"+el.attributeStyleMap.get("--size")+"/"+Object.prototype.toString.call(el.attributeStyleMap.get("--size"))+"/"+el.computedStyleMap().get("--size"));
 out.push("setInvalid:"+t(function(){el.attributeStyleMap.set("--size","red");}));
 out.push("parseRegistered:"+CSSStyleValue.parse("--size","3em")+"/"+t(function(){return CSSStyleValue.parse("--size","red");}));
 out.push("duplicate:"+t(function(){return CSS.registerProperty({name:"--size",syntax:"<length>",inherits:false,initialValue:"0px"});}));
 out.push("badName:"+t(function(){return CSS.registerProperty({name:"size",syntax:"<length>",inherits:false,initialValue:"0px"});}));
 out.push("badSyntax:"+t(function(){return CSS.registerProperty({name:"--a",syntax:"<bogus>",inherits:false,initialValue:"0px"});}));
 out.push("badInitial:"+t(function(){return CSS.registerProperty({name:"--b",syntax:"<length>",inherits:false,initialValue:"red"});}));
 out.push("missingInitial:"+t(function(){return CSS.registerProperty({name:"--c",syntax:"<length>",inherits:false});}));
 out.push("missingInherits:"+t(function(){return CSS.registerProperty({name:"--d",syntax:"*",initialValue:"x"});}));
 CSS.registerProperty({name:"--mode",syntax:"auto | <length>",inherits:true,initialValue:"auto"});
 out.push("altSyntax:"+el.computedStyleMap().get("--mode")+"/"+CSSStyleValue.parse("--mode","2px"));
 CSS.registerProperty({name:"--any",syntax:"*",inherits:false});
 out.push("universal:"+el.computedStyleMap().get("--any")+"/"+CSSStyleValue.parse("--any","1px solid"));
 return out.join(";");
"##,
    ),
    (
        "rules-tail",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 var sh=new CSSStyleSheet();
 sh.replaceSync("@font-face { font-family: X; src: url(x.woff2); } @counter-style thumbs { system: cyclic; symbols: 'x'; suffix: ' '; } @property --x { syntax: '<length>'; inherits: false; initial-value: 0px; } @layer base { a { color: green; } } @layer reset, base; @container sidebar (min-width: 400px) { a { color: pink; } } @scope (.card) to (.inner) { a { color: red; } } @starting-style { a { opacity: 0; } } @font-palette-values --pal { font-family: X; base-palette: 1; } @position-try --try { top: 0; } @view-transition { navigation: auto; } a { color: red; }");
 var kinds=[];
 for(var i=0;i<sh.cssRules.length;i++){var r=sh.cssRules[i];kinds.push(Object.prototype.toString.call(r)+"/"+r.type);}
 out.push("kinds:"+kinds.join(","));
 var counter=sh.cssRules[1];
 out.push("counter:"+counter.name+"/"+counter.system+"/"+counter.symbols+"/"+counter.suffix+"/"+(counter instanceof CSSRule));
 counter.system="fixed";
 out.push("counterSet:"+counter.cssText);
 var prop=sh.cssRules[2];
 out.push("property:"+prop.name+"/"+prop.syntax+"/"+prop.inherits+"/"+prop.initialValue);
 var layer=sh.cssRules[3];
 out.push("layer:"+layer.name+"/"+(layer instanceof CSSGroupingRule)+"/"+layer.cssRules.length+"/"+layer.cssRules[0].selectorText);
 var stmt=sh.cssRules[4];
 out.push("layerStmt:"+stmt.nameList.join("+")+"/"+Object.isFrozen(stmt.nameList)+"/"+stmt.cssText);
 var container=sh.cssRules[5];
 out.push("container:"+container.containerName+"/"+container.containerQuery+"/"+container.conditionText+"/"+(container instanceof CSSConditionRule)+"/"+(container instanceof CSSGroupingRule)+"/"+container.cssRules.length);
 var scope=sh.cssRules[6];
 out.push("scope:"+scope.start+"/"+scope.end+"/"+scope.cssRules.length);
 out.push("starting:"+sh.cssRules[7].cssRules.length+"/"+(sh.cssRules[7] instanceof CSSGroupingRule));
 var palette=sh.cssRules[8];
 out.push("palette:"+palette.name+"/"+palette.fontFamily+"/"+palette.basePalette);
 var posTry=sh.cssRules[9];
 out.push("positionTry:"+posTry.name+"/"+posTry.style.top);
 out.push("viewTransition:"+sh.cssRules[10].navigation);
 out.push("fontFace:"+sh.cssRules[0].style.fontFamily+"/"+(sh.cssRules[0] instanceof CSSFontFaceRule));
 out.push("illegal:"+t(function(){return new CSSPropertyRule();})+"|"+t(function(){return new CSSGroupingRule();})+"|"+t(function(){return new CSSCounterStyleRule();}));
 return out.join(";");
"##,
    ),
    (
        "rules-grouping-stylemap",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 var sh=new CSSStyleSheet();
 sh.replaceSync("@media (min-width: 1px) { a { color: red; } } @supports (display: flex) { a { display: flex; } } a { width: 1px; }");
 var media=sh.cssRules[0];
 out.push("mediaChain:"+(media instanceof CSSMediaRule)+"/"+(media instanceof CSSConditionRule)+"/"+(media instanceof CSSGroupingRule)+"/"+(media instanceof CSSRule)+"/"+media.conditionText+"/"+media.cssRules.length);
 out.push("supportsChain:"+(sh.cssRules[1] instanceof CSSGroupingRule)+"/"+sh.cssRules[1].conditionText);
 var at=media.insertRule("b { color: blue; }",1);
 out.push("insert:"+at+"/"+media.cssRules.length+"/"+media.cssRules[1].selectorText+"/"+media.cssText);
 media.deleteRule(0);
 out.push("delete:"+media.cssRules.length+"/"+media.cssRules[0].selectorText);
 out.push("insertBad:"+t(function(){return media.insertRule("c { color: red; }",9);}));
 var styleRule=sh.cssRules[2];
 out.push("styleMap:"+Object.prototype.toString.call(styleRule.styleMap)+"/"+styleRule.styleMap.get("width")+"/"+(styleRule.styleMap===styleRule.styleMap));
 styleRule.styleMap.set("width",CSS.px(9));
 styleRule.styleMap.set("color","blue");
 out.push("styleMapSet:"+styleRule.cssText+"|"+styleRule.style.width);
 styleRule.styleMap.delete("color");
 out.push("styleMapDelete:"+styleRule.cssText);
 return out.join(";");
"##,
    ),
    (
        "illegal-brand-subclass",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("illegal:"+["CSSStyleValue","CSSNumericValue","CSSMathValue","CSSImageValue","CSSTransformComponent","StylePropertyMap","StylePropertyMapReadOnly","CSSNumericArray","Worklet"].map(function(n){return n+"="+t(function(){return new globalThis[n]();});}).join("|"));
 out.push("brand:"+t(function(){return CSSUnitValue.prototype.value;})+"|"+t(function(){return Object.getOwnPropertyDescriptor(CSSUnitValue.prototype,"value").get.call({});})+"|"+t(function(){return CSSNumericValue.prototype.add.call({},CSS.px(1));})+"|"+t(function(){return StylePropertyMapReadOnly.prototype.get.call({},"width");}));
 out.push("noNew:"+t(function(){return CSSUnitValue(1,"px");})+"|"+t(function(){return CSSKeywordValue("auto");}));
 class MyUnit extends CSSUnitValue {}
 var mine=new MyUnit(3,"px");
 out.push("subclassUnit:"+(mine instanceof MyUnit)+"/"+(mine instanceof CSSUnitValue)+"/"+String(mine)+"/"+mine.add(CSS.px(1)));
 class MyKeyword extends CSSKeywordValue {}
 out.push("subclassKeyword:"+String(new MyKeyword("auto")));
 class MySum extends CSSMathSum {}
 out.push("subclassSum:"+String(new MySum(CSS.px(1),CSS.percent(2))));
 class MyTranslate extends CSSTranslate {}
 out.push("subclassTranslate:"+String(new MyTranslate(CSS.px(1),CSS.px(2))));
 return out.join(";");
"##,
    ),
];

const DIFF_ASYNC_SCRIPTS: &[(&str, &str)] = &[(
    "worklet-honest",
    r##"
 CSS.paintWorklet.addModule("paint.js").then(function(){out.push("paint:resolved");},function(e){out.push("paint:"+e.name+":"+e.message);});
 CSS.layoutWorklet.addModule("layout.js").then(function(){out.push("layout:resolved");},function(e){out.push("layout:"+e.name);});
 CSS.animationWorklet.addModule("anim.js").then(function(){out.push("animation:resolved");},function(e){out.push("animation:"+e.name);});
 out.push("sync:"+typeof CSS.paintWorklet.addModule);
"##,
)];

const WORKER_SCRIPT: &str = r##"
onmessage = function (e) {
  var out = [];
  var names = ["CSSStyleValue","CSSNumericValue","CSSUnitValue","CSSKeywordValue","CSSMathSum","CSSUnparsedValue","CSSTransformValue","CSSTranslate","CSSImageValue","StylePropertyMap","StylePropertyMapReadOnly","Worklet","CSSGroupingRule","CSSCounterStyleRule","CSSPropertyRule","CSSRule","CSSStyleRule","CSSStyleSheet","CSSStyleDeclaration","MediaQueryList"];
  for (var i = 0; i < names.length; i++) {
    out.push(names[i] + "=" + typeof globalThis[names[i]]);
  }
  out.push("css=" + typeof CSS + "/" + CSS.supports("display","flex") + "/" + CSS.escape("1a") + "/" + typeof CSS.paintWorklet + "/" + CSS.px(1).add(CSS.percent(2)));
  out.push("numeric=" + CSSNumericValue.parse("calc(1px + 2%)"));
  out.push("transform=" + new CSSTransformValue([new CSSTranslate(CSS.px(1),CSS.px(2))]));
  CSS.registerProperty({name:"--w",syntax:"<length>",inherits:false,initialValue:"0px"});
  out.push("register=" + CSSStyleValue.parse("--w","3px"));
  postMessage(out.join("\n"));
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
fn typed_om_differential() {
    let (_guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, DIFF_SCRIPTS, 0);
    report("sync", DIFF_SCRIPTS.len(), &mismatches);
}

#[test]
fn typed_om_async_differential() {
    let (_guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, DIFF_ASYNC_SCRIPTS, 1);
    report("async", DIFF_ASYNC_SCRIPTS.len(), &mismatches);
}

#[test]
fn typed_om_worker_differential() {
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
    eprintln!("typed-om worker: 1/1 identical");
}

#[test]
fn typed_om_reset_restores_shape() {
    let (_guard, mut realm) = realm();
    // First run registers a custom property; reset
    // (tok) / fresh tab (QuickJS) must allow the same
    // registration again with identical shape.
    let script = r##"
 var out=[];
 CSS.registerProperty({name:"--resettable",syntax:"<length>",inherits:false,initialValue:"0px"});
 var el=document.getElementById("a");
 out.push(String(el.computedStyleMap().get("--resettable")));
 out.push(typeof CSSUnitValue+"/"+typeof StylePropertyMap+"/"+typeof CSS.paintWorklet.addModule);
 return out.join(";");
"##;
    let quick = diff_quick(script);
    let tok = diff_tok(&mut realm, script);
    assert_eq!(quick, tok);
    let tok2 = diff_tok(&mut realm, script);
    assert_eq!(quick, tok2);
    eprintln!("typed-om reset: 1/1 identical");
}
