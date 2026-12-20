//! File/payment/identity/speech round R16 differential tests (Erin
//! 2026-12-18 "continue to do rounds and rounds of
//! js api's"; ranking + audit in tok-js/docs/
//! WEB-API-NEXT.md — RTCPeerConnection 66,
//! MediaStream/Track depth from R11/R12). One shared
//! family file (src/bindings/webrtc_family.js,
//! QuickJS via api178.rs, tok-js prelude part 25).
//! Pluto has no ICE/DTLS/SRTP host, so the asserted
//! connectivity is same-realm loopback only: two peer
//! connections exchange generated SDP + host
//! candidates through page signalling and data really
//! flows; a foreign peer fails ICE honestly and no
//! connected state is asserted without delivery.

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
        eprintln!("file_payment {label}: {total}/{total} identical");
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
 var names=["FileSystemHandle","FileSystemFileHandle","FileSystemDirectoryHandle","FileSystemWritableFileStream","showOpenFilePicker","showSaveFilePicker","showDirectoryPicker","PaymentRequest","PaymentResponse","PaymentMethodChangeEvent","PaymentRequestUpdateEvent","MerchantValidationEvent","AuthenticatorResponse","AuthenticatorAttestationResponse","AuthenticatorAssertionResponse","SpeechSynthesis","SpeechSynthesisUtterance","SpeechSynthesisVoice","SpeechSynthesisEvent","SpeechSynthesisErrorEvent","SpeechRecognition","webkitSpeechRecognition","SpeechRecognitionEvent","SpeechRecognitionErrorEvent","SpeechGrammar","SpeechGrammarList","ImageBitmap","createImageBitmap","OffscreenCanvas","OffscreenCanvasRenderingContext2D","VideoFrame","AudioData"];
 var out=[];
 for(var i=0;i<names.length;i++){var c=globalThis[names[i]];
  out.push(names[i]+":"+typeof c+"/"+(c&&c.name)+"/"+(c&&c.length));}
 out.push("absent:"+typeof FileSystemSyncAccessHandle+"/"+typeof EncodedVideoChunk); // R19: chunk present now
 out.push("speechSynthesis:"+typeof speechSynthesis+"/"+Object.prototype.toString.call(speechSynthesis)+"/"+(speechSynthesis instanceof SpeechSynthesis));
 // Stage 1C: pickers + webkit alias hidden (names
 // list above pins them undefined); unprefixed
 // SpeechRecognition stays.
 out.push("webkitHidden:"+typeof webkitSpeechRecognition+"/"+typeof SpeechRecognition);
 var gd=Object.getOwnPropertyDescriptor(globalThis,"OffscreenCanvas");
 out.push("globalDesc:"+gd.enumerable+"/"+gd.writable+"/"+gd.configurable);
 out.push("getDirectory:"+typeof navigator.storage.getDirectory+"/"+navigator.storage.getDirectory.length);
 out.push("transfer:"+typeof HTMLCanvasElement.prototype.transferControlToOffscreen);
 var ocx=new OffscreenCanvas(2,2).getContext("2d");
 out.push("offscreenHidden:"+("filter" in ocx)+"/"+typeof ocx.createConicGradient+"/"+typeof ocx.createLinearGradient+"/"+ocx.globalAlpha);
 return out.join(";");
"##,
    ),
    (
        "handle-shape",
        r##"
 function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("handleProto:"+keys(FileSystemHandle.prototype));
 out.push("fileProto:"+keys(FileSystemFileHandle.prototype));
 out.push("dirProto:"+keys(FileSystemDirectoryHandle.prototype));
 out.push("writableProto:"+keys(FileSystemWritableFileStream.prototype));
 out.push("chains:"+(Object.getPrototypeOf(FileSystemFileHandle.prototype)===FileSystemHandle.prototype)+"/"+(Object.getPrototypeOf(FileSystemDirectoryHandle.prototype)===FileSystemHandle.prototype)+"/"+(Object.getPrototypeOf(FileSystemWritableFileStream.prototype)===WritableStream.prototype)+"/"+(Object.getPrototypeOf(FileSystemFileHandle)===FileSystemHandle));
 out.push("illegal:"+t(function(){return new FileSystemHandle();})+"|"+t(function(){return new FileSystemFileHandle();})+"|"+t(function(){return new FileSystemDirectoryHandle();})+"|"+t(function(){return new FileSystemWritableFileStream();}));
 out.push("brand:"+t(function(){return FileSystemHandle.prototype.isSameEntry.call({});})+"|"+t(function(){return Object.getOwnPropertyDescriptor(FileSystemHandle.prototype,"kind").get.call({});})+"|"+t(function(){return FileSystemDirectoryHandle.prototype.getFileHandle.call({}, "x");})+"|"+t(function(){return FileSystemFileHandle.prototype.getFile.call({});}));
 var d=Object.getOwnPropertyDescriptor(FileSystemHandle.prototype,"kind");
 out.push("desc:"+typeof d.get+"/"+typeof d.set+"/"+d.enumerable+"/"+d.configurable+"/"+d.get.name);
 return out.join(";");
"##,
    ),
    (
        "payment-shape-validate",
        r##"
 function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("proto:"+keys(PaymentRequest.prototype)+"/"+keys(PaymentResponse.prototype));
 out.push("chain:"+(Object.getPrototypeOf(PaymentRequest.prototype)===EventTarget.prototype)+"/"+(Object.getPrototypeOf(PaymentMethodChangeEvent.prototype)===PaymentRequestUpdateEvent.prototype)+"/"+(Object.getPrototypeOf(PaymentRequestUpdateEvent.prototype)===Event.prototype));
 var pr=new PaymentRequest([{supportedMethods:"basic-card"}],{total:{label:"Total",amount:{currency:"usd",value:"10.00"}},displayItems:[{label:"Item",amount:{currency:"USD",value:"10.00"}}]},{requestPayerEmail:true,shippingType:"delivery"});
 out.push("pr:"+[pr.shippingAddress,pr.shippingOption,pr.shippingType,pr.onmerchantvalidation,pr instanceof PaymentRequest,pr instanceof EventTarget,Object.prototype.toString.call(pr),pr.id.length>0].join("/"));
 out.push("validate:"+t(function(){return new PaymentRequest();})+"|"+t(function(){return new PaymentRequest([],{total:{label:"T",amount:{currency:"USD",value:"1"}}});})+"|"+t(function(){return new PaymentRequest([{}],{total:{label:"T",amount:{currency:"USD",value:"1"}}});})+"|"+t(function(){return new PaymentRequest([{supportedMethods:"basic-card"}],{});})+"|"+t(function(){return new PaymentRequest([{supportedMethods:"basic-card"}],{total:{label:"T",amount:{currency:"US",value:"1"}}});})+"|"+t(function(){return new PaymentRequest([{supportedMethods:"basic-card"}],{total:{label:"T",amount:{currency:"USD",value:"-1"}}});})+"|"+t(function(){return new PaymentRequest([{supportedMethods:"basic-card"}],{total:{label:"T",amount:{currency:"USD",value:"1.2.3"}}});})+"|"+t(function(){return PaymentRequest([{supportedMethods:"basic-card"}],{total:{label:"T",amount:{currency:"USD",value:"1"}}});})+"|"+t(function(){return new PaymentResponse();}));
 class MyPay extends PaymentRequest {}
 var sub=new MyPay([{supportedMethods:"basic-card"}],{total:{label:"T",amount:{currency:"EUR",value:"2"}}});
 out.push("subclass:"+(sub instanceof MyPay)+"/"+(sub instanceof PaymentRequest)+"/"+sub.shippingType);
 out.push("brand:"+t(function(){return PaymentRequest.prototype.show.call({});})+"|"+t(function(){return PaymentResponse.prototype.complete.call({});}));
 return out.join(";");
"##,
    ),
    (
        "webauthn-shape-parse",
        r##"
 function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("proto:"+keys(AuthenticatorResponse.prototype)+"/"+keys(AuthenticatorAttestationResponse.prototype)+"/"+keys(AuthenticatorAssertionResponse.prototype));
 out.push("chains:"+(Object.getPrototypeOf(AuthenticatorAttestationResponse.prototype)===AuthenticatorResponse.prototype)+"/"+(Object.getPrototypeOf(PublicKeyCredential.prototype)===Credential.prototype));
 out.push("illegal:"+t(function(){return new AuthenticatorResponse();})+"|"+t(function(){return new AuthenticatorAttestationResponse();})+"|"+t(function(){return new PublicKeyCredential();}));
 var created=PublicKeyCredential.parseCreationOptionsFromJSON({challenge:"AQID",rp:{name:"Example",id:"example.com"},user:{id:"BAUG",name:"u",displayName:"User"},pubKeyCredParams:[{type:"public-key",alg:-7}],excludeCredentials:[{type:"public-key",id:"Bwg"}]});
 out.push("parseCreate:"+[created.challenge instanceof ArrayBuffer,new Uint8Array(created.challenge).join(","),new Uint8Array(created.user.id).join(","),new Uint8Array(created.excludeCredentials[0].id).join(","),created.rp.name].join("/"));
 var requested=PublicKeyCredential.parseRequestOptionsFromJSON({challenge:"CQk",allowCredentials:[{type:"public-key",id:"Cgs",transports:["usb"]}]});
 out.push("parseRequest:"+[new Uint8Array(requested.challenge).join(","),new Uint8Array(requested.allowCredentials[0].id).join(","),requested.allowCredentials[0].transports.join("+")].join("/"));
 out.push("parseValidate:"+t(function(){return PublicKeyCredential.parseCreationOptionsFromJSON();})+"|"+t(function(){return PublicKeyCredential.parseRequestOptionsFromJSON(null);}));
 out.push("statics:"+typeof PublicKeyCredential.isUserVerifyingPlatformAuthenticatorAvailable+"/"+typeof PublicKeyCredential.signalUnknownCredential+"/"+typeof PublicKeyCredential.prototype.toJSON);
 return out.join(";");
"##,
    ),
    (
        "speech-shape",
        r##"
 function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("proto:"+keys(SpeechSynthesis.prototype)+"/"+keys(SpeechSynthesisUtterance.prototype)+"/"+keys(SpeechRecognition.prototype));
 out.push("synth:"+[speechSynthesis.pending,speechSynthesis.speaking,speechSynthesis.paused,speechSynthesis.getVoices().length,speechSynthesis.onvoiceschanged].join("/"));
 var u=new SpeechSynthesisUtterance("hello");
 out.push("utterance:"+[u.text,u.lang,u.voice,u.volume,u.rate,u.pitch,u instanceof SpeechSynthesisUtterance,u instanceof EventTarget,Object.prototype.toString.call(u)].join("/"));
 u.volume=2;u.rate=100;u.pitch=-1;u.lang="en-US";u.text="hi";
 out.push("clamp:"+[u.volume,u.rate,u.pitch,u.lang,u.text].join("/"));
 out.push("voiceValidate:"+t(function(){u.voice={};})+"|"+t(function(){return SpeechSynthesisUtterance("x");})+"|"+t(function(){return new SpeechSynthesis();})+"|"+t(function(){return new SpeechSynthesisVoice();}));
 class MyUtt extends SpeechSynthesisUtterance {}
 var sub=new MyUtt("sub");
 out.push("subclass:"+(sub instanceof MyUtt)+"/"+sub.text);
 var rec=new SpeechRecognition();
 out.push("recognition:"+[rec.lang,rec.continuous,rec.interimResults,rec.maxAlternatives,rec.grammars.length,rec instanceof EventTarget,Object.prototype.toString.call(rec)].join("/"));
 rec.lang="fr-FR";rec.continuous=true;rec.maxAlternatives=3;
 rec.grammars.addFromString("#JSGF V1.0; grammar x;",0.5);
 rec.grammars.addFromURI("https://example.com/g.jsgf");
 out.push("recSet:"+[rec.lang,rec.continuous,rec.maxAlternatives,rec.grammars.length,rec.grammars.item(1).src,rec.grammars[0].weight].join("/"));
 out.push("brand:"+t(function(){return SpeechSynthesis.prototype.speak.call({},u);})+"|"+t(function(){speechSynthesis.speak({});})+"|"+t(function(){return SpeechRecognition.prototype.start.call({});}));
 return out.join(";");
"##,
    ),
    (
        "bitmap-offscreen-shape",
        r##"
 function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("proto:"+keys(ImageBitmap.prototype)+"/"+keys(OffscreenCanvas.prototype)+"/"+keys(OffscreenCanvasRenderingContext2D.prototype));
 out.push("chain:"+(Object.getPrototypeOf(OffscreenCanvas.prototype)===EventTarget.prototype));
 var oc=new OffscreenCanvas(4,3);
 out.push("oc:"+[oc.width,oc.height,oc instanceof OffscreenCanvas,oc instanceof EventTarget,Object.prototype.toString.call(oc),oc.oncontextlost].join("/"));
 var ctx=oc.getContext("2d");
 out.push("ctx:"+[ctx instanceof OffscreenCanvasRenderingContext2D,ctx.canvas===oc,Object.prototype.toString.call(ctx),oc.getContext("2d")===ctx,oc.getContext("webgl"),oc.getContext("bitmaprenderer")].join("/"));
 out.push("validate:"+t(function(){return new OffscreenCanvas();})+"|"+t(function(){return new OffscreenCanvas(1);})+"|"+t(function(){return OffscreenCanvas(1,1);})+"|"+t(function(){return new ImageBitmap();})+"|"+t(function(){return new OffscreenCanvasRenderingContext2D();}));
 class MyCanvas extends OffscreenCanvas {}
 var sub=new MyCanvas(2,2);
 out.push("subclass:"+(sub instanceof MyCanvas)+"/"+sub.width+"/"+(sub.getContext("2d").canvas===sub));
 out.push("brand:"+t(function(){return OffscreenCanvas.prototype.getContext.call({},"2d");})+"|"+t(function(){return ImageBitmap.prototype.close.call({});})+"|"+t(function(){return OffscreenCanvasRenderingContext2D.prototype.fillRect.call({},0,0,1,1);}));
 return out.join(";");
"##,
    ),
    (
        "videoframe-audiodata",
        r##"
 function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("proto:"+keys(VideoFrame.prototype)+"/"+keys(AudioData.prototype));
 var frame=new VideoFrame(new Uint8Array([255,0,0,255,0,255,0,255]),{format:"RGBA",codedWidth:2,codedHeight:1,timestamp:1000,duration:33333});
 out.push("frame:"+[frame.format,frame.codedWidth,frame.codedHeight,frame.displayWidth,frame.displayHeight,frame.timestamp,frame.duration,frame.allocationSize(),JSON.stringify(frame.visibleRect),Object.prototype.toString.call(frame)].join("/"));
 var copy=frame.clone();
 out.push("clone:"+(copy instanceof VideoFrame)+"/"+copy.codedWidth);
 copy.close();
 out.push("closed:"+[copy.format,copy.codedWidth,copy.visibleRect].join("/")+"|"+t(function(){return copy.clone();}));
 var imgFrame=new VideoFrame(new ImageData(new Uint8ClampedArray([0,0,255,255]),1,1),{timestamp:5});
 out.push("imgFrame:"+[imgFrame.format,imgFrame.codedWidth,imgFrame.timestamp].join("/"));
 out.push("frameValidate:"+t(function(){return new VideoFrame(new Uint8Array(4),{});})+"|"+t(function(){return new VideoFrame(new Uint8Array(4),{format:"XYZ",codedWidth:1,codedHeight:1});})+"|"+t(function(){return VideoFrame(new Uint8Array(4),{format:"RGBA",codedWidth:1,codedHeight:1});}));
 var audio=new AudioData({format:"f32-planar",sampleRate:48000,numberOfFrames:4,numberOfChannels:2,timestamp:0,data:new Float32Array([1,2,3,4,5,6,7,8])});
 out.push("audio:"+[audio.format,audio.sampleRate,audio.numberOfFrames,audio.numberOfChannels,audio.timestamp,audio.duration,audio.allocationSize({planeIndex:1}),Object.prototype.toString.call(audio)].join("/"));
 var dest=new Float32Array(4);
 audio.copyTo(dest,{planeIndex:1});
 out.push("audioCopy:"+Array.prototype.join.call(dest,","));
 var interleaved=new AudioData({format:"s16",sampleRate:8000,numberOfFrames:2,numberOfChannels:2,timestamp:10,data:new Int16Array([10,20,30,40])});
 var dest2=new Int16Array(2);
 interleaved.copyTo(dest2,{planeIndex:1});
 out.push("audioInterleaved:"+Array.prototype.join.call(dest2,","));
 out.push("audioValidate:"+t(function(){return new AudioData({});})+"|"+t(function(){return new AudioData({format:"x",sampleRate:1,numberOfFrames:1,numberOfChannels:1,timestamp:0,data:new Uint8Array(1)});})+"|"+t(function(){return audio.allocationSize({planeIndex:9});}));
 audio.close();
 out.push("audioClosed:"+audio.format+"|"+t(function(){return audio.clone();}));
 return out.join(";");
"##,
    ),
    (
        "event-ctors",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 var ev=new PaymentMethodChangeEvent("paymentmethodchange",{methodName:"basic-card",methodDetails:{x:1}});
 out.push("pmc:"+[ev.type,ev.methodName,ev.methodDetails.x,ev instanceof PaymentMethodChangeEvent,ev instanceof PaymentRequestUpdateEvent,ev instanceof Event,Object.prototype.toString.call(ev)].join("/"));
 out.push("updateWith:"+t(function(){ev.updateWith(Promise.resolve({}));return "ok";})+"|"+t(function(){ev.updateWith({});}));
 var mv=new MerchantValidationEvent("merchantvalidation",{methodName:"https://pay.example",validationURL:"https://example.com/validate"});
 out.push("mv:"+[mv.methodName,mv.validationURL,mv instanceof Event].join("/"));
 var se=new SpeechSynthesisEvent("start",{utterance:null,charIndex:3});
 out.push("speechEvent:"+[se.type,se.charIndex,se.utterance,se instanceof Event].join("/"));
 var see=new SpeechSynthesisErrorEvent("error",{error:"canceled"});
 out.push("speechError:"+see.error+"/"+(see instanceof Event));
 var re=new SpeechRecognitionEvent("result",{resultIndex:0,results:null});
 out.push("recEvent:"+[re.type,re.resultIndex,re.results].join("/"));
 var ree=new SpeechRecognitionErrorEvent("error",{error:"no-speech",message:"none"});
 out.push("recError:"+ree.error+"/"+ree.message);
 out.push("validate:"+t(function(){return PaymentMethodChangeEvent("x");})+"|"+t(function(){return new SpeechSynthesisEvent();}));
 return out.join(";");
"##,
    ),
];

const DIFF_ASYNC_SCRIPTS: &[(&str, &str)] = &[
    (
        "opfs-crud",
        r##"
 var root, dir, file;
 navigator.storage.getDirectory().then(function(r){
   root=r;
   out.push("root:"+[r.kind,JSON.stringify(r.name),r instanceof FileSystemDirectoryHandle,r instanceof FileSystemHandle,Object.prototype.toString.call(r)].join("/"));
   return r.getDirectoryHandle("crud-dir",{create:true});
 }).then(function(d){
   dir=d;
   out.push("dir:"+d.kind+"/"+d.name);
   return d.getFileHandle("hello.txt",{create:true});
 }).then(function(f){
   file=f;
   return f.createWritable();
 }).then(function(w){
   out.push("writable:"+(w instanceof FileSystemWritableFileStream)+"/"+(w instanceof WritableStream)+"/"+Object.prototype.toString.call(w));
   return w.write("hello opfs").then(function(){return w.close();});
 }).then(function(){
   return file.getFile();
 }).then(function(f){
   out.push("file:"+[f.name,f.size,f.type,f.lastModified>0,f instanceof File].join("/"));
   return f.text();
 }).then(function(text){
   out.push("text:"+text);
   return root.resolve(file);
 }).then(function(path){
   out.push("resolve:"+JSON.stringify(path));
   return dir.isSameEntry(file);
 }).then(function(same){
   out.push("same:"+same);
   return file.queryPermission({mode:"readwrite"});
 }).then(function(perm){
   out.push("perm:"+perm);
   return navigator.storage.estimate();
 }).then(function(est){
   out.push("estimate:"+(est.usage>0)+"/"+est.quota);
   return root.removeEntry("crud-dir",{recursive:true});
 }).then(function(){
   out.push("removed:ok");
   return dir.getFileHandle("hello.txt");
 }).then(function(){
   out.push("afterRemove:found");
 },function(e){
   out.push("afterRemove:"+e.name);
 });
"##,
    ),
    (
        "opfs-writable-entries",
        r##"
 var root, dir, file;
 navigator.storage.getDirectory().then(function(r){
   root=r;
   return r.getDirectoryHandle("w-dir",{create:true});
 }).then(function(d){
   dir=d;
   return d.getFileHandle("data.bin",{create:true});
 }).then(function(f){
   file=f;
   return f.createWritable();
 }).then(function(w){
   return w.write(new Uint8Array([1,2,3,4]))
     .then(function(){return w.seek(2);})
     .then(function(){return w.write(new Uint8Array([9,9]));})
     .then(function(){return w.truncate(3);})
     .then(function(){return w.close();});
 }).then(function(){
   return file.getFile();
 }).then(function(f){return f.arrayBuffer();})
 .then(function(buf){
   out.push("bytes:"+new Uint8Array(buf).join(","));
   return file.createWritable({keepExistingData:true});
 }).then(function(w){
   return w.write({type:"write",position:3,data:"!"})
     .then(function(){return w.close();});
 }).then(function(){return file.getFile();})
 .then(function(f){return f.arrayBuffer();})
 .then(function(buf){
   out.push("kept:"+new Uint8Array(buf).join(","));
   return file.createWritable();
 }).then(function(w){
   return file.createWritable().then(function(){
     out.push("lock:second-ok");
     return w.abort();
   },function(e){
     out.push("lock:"+e.name);
     return w.write("discarded").then(function(){
       return w.abort();
     });
   });
 }).then(function(){return file.getFile();})
 .then(function(f){return f.arrayBuffer();})
 .then(function(buf){
   out.push("afterAbort:"+new Uint8Array(buf).join(","));
   return dir.getFileHandle("second.txt",{create:true});
 }).then(function(){
   var names=[];
   var it=dir.keys();
   function step(){
     return it.next().then(function(r){
       if(r.done) return names;
       names.push(r.value);
       return step();
     });
   }
   return step();
 }).then(function(names){
   out.push("keys:"+names.join(","));
   var pairs=[];
   var it=dir.entries();
   function step2(){
     return it.next().then(function(r){
       if(r.done) return pairs;
       pairs.push(r.value[0]+":"+r.value[1].kind);
       return step2();
     });
   }
   return step2();
 }).then(function(pairs){
   out.push("entries:"+pairs.join(","));
   return file.move("renamed.bin");
 }).then(function(){
   out.push("moved:"+file.name);
   return dir.getFileHandle("renamed.bin");
 }).then(function(f){
   out.push("renamedFound:"+f.name);
   return root.removeEntry("w-dir",{recursive:true});
 }).then(function(){out.push("cleanup:ok");});
"##,
    ),
    (
        "opfs-errors",
        r##"
 var root;
 function attempt(label,promise){
   return promise.then(function(){
     out.push(label+":ok");
   },function(e){
     out.push(label+":"+e.name+":"+e.message);
   });
 }
 navigator.storage.getDirectory().then(function(r){
   root=r;
   return r.getDirectoryHandle("err-dir",{create:true});
 }).then(function(dir){
   return attempt("missing",dir.getFileHandle("nope.txt"))
     .then(function(){return attempt("badName",dir.getFileHandle("a/b",{create:true}));})
     .then(function(){return attempt("dotName",dir.getDirectoryHandle("..",{create:true}));})
     .then(function(){return dir.getFileHandle("f.txt",{create:true});})
     .then(function(){return attempt("typeMismatch",dir.getDirectoryHandle("f.txt"));})
     .then(function(){return dir.getDirectoryHandle("sub",{create:true});})
     .then(function(sub){
       return sub.getFileHandle("inner.txt",{create:true});
     })
     .then(function(){return attempt("removeNonEmpty",dir.removeEntry("sub"));})
     .then(function(){return attempt("removeMissing",dir.removeEntry("ghost"));})
     .then(function(){return root.removeEntry("err-dir",{recursive:true});});
 }).then(function(){out.push("cleanup:ok");});
"##,
    ),
    (
        "pickers-hidden-payment",
        r##"
 function attempt(label,promise){
   return promise.then(function(v){
     out.push(label+":ok:"+v);
   },function(e){
     out.push(label+":"+e.name+":"+e.message);
   });
 }
 // Stage 1C: no picker host, so the picker globals
 // are absent (sites fall back to <input type=file>);
 // PaymentRequest honest-null behaviour is untouched.
 out.push("pickers:"+typeof showOpenFilePicker+"/"+typeof showSaveFilePicker+"/"+typeof showDirectoryPicker);
 Promise.resolve().then(function(){
   var pr=new PaymentRequest([{supportedMethods:"basic-card"}],{total:{label:"T",amount:{currency:"USD",value:"1"}}});
   return pr.canMakePayment().then(function(v){
     out.push("canMakePayment:"+v);
     return pr.hasEnrolledInstrument();
   }).then(function(v){
     out.push("hasEnrolled:"+v);
     return attempt("show",pr.show());
   }).then(function(){
     return attempt("showAgain",pr.show());
   }).then(function(){
     return attempt("abort",pr.abort());
   });
 });
"##,
    ),
    (
        "credentials-async",
        r##"
 function attempt(label,promise){
   return promise.then(function(v){
     out.push(label+":ok:"+(v===null?"null":v.type+"/"+v.id));
   },function(e){
     out.push(label+":"+e.name+":"+e.message);
   });
 }
 attempt("getPassword",navigator.credentials.get({password:true}))
 .then(function(){return attempt("getNone",navigator.credentials.get());})
 .then(function(){return attempt("getPublicKey",navigator.credentials.get({publicKey:{challenge:new Uint8Array([1,2]),rpId:"example.com",allowCredentials:[]}}));})
 .then(function(){return attempt("getPublicKeyBad",navigator.credentials.get({publicKey:{}}));})
 .then(function(){return attempt("createPublicKey",navigator.credentials.create({publicKey:{challenge:new Uint8Array([1]),rp:{name:"Example"},user:{id:new Uint8Array([2]),name:"u",displayName:"U"},pubKeyCredParams:[{type:"public-key",alg:-7}]}}));})
 .then(function(){return attempt("createPublicKeyBad",navigator.credentials.create({publicKey:{challenge:new Uint8Array([1])}}));})
 .then(function(){return attempt("createPassword",navigator.credentials.create({password:{id:"u1",password:"pw"}}));})
 .then(function(){
   return navigator.credentials.store(new PasswordCredential({id:"u1",password:"pw"})).then(function(){
     out.push("store:ok");
   });
 })
 .then(function(){
   return PublicKeyCredential.isUserVerifyingPlatformAuthenticatorAvailable().then(function(v){
     out.push("platformAuth:"+v);
     return PublicKeyCredential.isConditionalMediationAvailable();
   }).then(function(v){
     out.push("conditional:"+v);
     return PublicKeyCredential.signalUnknownCredential({rpId:"example.com",credentialId:"AQID"});
   }).then(function(){
     out.push("signal:ok");
     return navigator.credentials.preventSilentAccess();
   }).then(function(){
     out.push("preventSilent:ok");
   });
 });
"##,
    ),
    (
        "speech-async",
        r##"
 var u=new SpeechSynthesisUtterance("hello");
 u.onerror=function(e){
   out.push("utteranceError:"+e.error+"/"+(e.utterance===u)+"/"+speechSynthesis.speaking);
 };
 u.onend=function(){out.push("utteranceEnd");};
 speechSynthesis.speak(u);
 out.push("queued:"+speechSynthesis.pending+"/"+speechSynthesis.speaking);
 var rec=new SpeechRecognition();
 rec.onstart=function(){out.push("recStart");};
 rec.onerror=function(e){out.push("recError:"+e.error);};
 rec.onend=function(){out.push("recEnd");};
 rec.onresult=function(){out.push("recResult");};
 rec.start();
 try{rec.start();out.push("recDouble:ok");}
 catch(e){out.push("recDouble:"+e.name);}
"##,
    ),
    (
        "bitmap-decode",
        r##"
 var canvas=document.createElement("canvas");
 canvas.width=2;canvas.height=2;
 var ctx=canvas.getContext("2d");
 ctx.fillStyle="#ff0000";ctx.fillRect(0,0,1,2);
 ctx.fillStyle="#00ff00";ctx.fillRect(1,0,1,2);
 canvas.toBlob(function(blob){
   out.push("blob:"+blob.type+"/"+(blob.size>0));
   createImageBitmap(blob).then(function(bitmap){
     out.push("bitmap:"+[bitmap.width,bitmap.height,bitmap instanceof ImageBitmap,Object.prototype.toString.call(bitmap)].join("/"));
     var oc=new OffscreenCanvas(2,2);
     var octx=oc.getContext("2d");
     octx.drawImage(bitmap,0,0);
     var data=octx.getImageData(0,0,2,2);
     out.push("pixels:"+Array.prototype.slice.call(data.data).join(","));
     return createImageBitmap(bitmap,1,0,1,2,{resizeWidth:2});
   }).then(function(cropped){
     out.push("cropped:"+cropped.width+"x"+cropped.height);
     cropped.close();
     out.push("closed:"+cropped.width+"x"+cropped.height);
     return createImageBitmap(new Blob(["not an image"],{type:"image/png"}));
   }).then(function(){
     out.push("badBlob:ok");
   },function(e){
     out.push("badBlob:"+e.name+":"+e.message);
     var bmp=new Uint8Array([66,77,58,0,0,0,0,0,0,0,54,0,0,0,40,0,0,0,1,0,0,0,1,0,0,0,1,0,24,0,0,0,0,0,4,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,255,0]);
     return createImageBitmap(new Blob([bmp],{type:"image/bmp"}));
   }).then(function(bitmap){
     out.push("bmp:"+bitmap.width+"x"+bitmap.height);
     var oc=new OffscreenCanvas(1,1);
     oc.getContext("2d").drawImage(bitmap,0,0);
     out.push("bmpPixel:"+Array.prototype.slice.call(oc.getContext("2d").getImageData(0,0,1,1).data).join(","));
     return createImageBitmap(new ImageData(new Uint8ClampedArray([0,0,255,255]),1,1),{imageOrientation:"flipY"});
   }).then(function(bitmap){
     out.push("fromImageData:"+bitmap.width+"x"+bitmap.height);
     return createImageBitmap(bitmap,{resizeQuality:"bogus"});
   }).then(function(){
     out.push("badOption:ok");
   },function(e){
     out.push("badOption:"+e.name+":"+e.message);
   });
 });
"##,
    ),
    (
        "offscreen-pixels",
        r##"
 var oc=new OffscreenCanvas(4,4);
 var ctx=oc.getContext("2d");
 ctx.fillStyle="#0000ff";
 ctx.fillRect(0,0,4,4);
 ctx.fillStyle="rgb(255, 255, 0)";
 ctx.fillRect(1,1,2,2);
 var data=ctx.getImageData(0,0,4,4);
 out.push("px00:"+Array.prototype.slice.call(data.data.subarray(0,4)).join(","));
 out.push("px11:"+Array.prototype.slice.call(data.data.subarray(20,24)).join(","));
 out.push("fillStyle:"+ctx.fillStyle);
 oc.convertToBlob().then(function(blob){
   out.push("convert:"+blob.type+"/"+(blob.size>0));
   return createImageBitmap(blob);
 }).then(function(bitmap){
   out.push("roundtrip:"+bitmap.width+"x"+bitmap.height);
   var canvas=document.createElement("canvas");
   canvas.width=4;canvas.height=4;
   var cctx=canvas.getContext("2d");
   cctx.drawImage(bitmap,0,0);
   out.push("canvasPx:"+Array.prototype.slice.call(cctx.getImageData(1,1,1,1).data).join(","));
   var transferred=oc.transferToImageBitmap();
   out.push("transferred:"+transferred.width+"x"+transferred.height);
   out.push("cleared:"+Array.prototype.slice.call(ctx.getImageData(1,1,1,1).data).join(","));
   var placeholder=document.createElement("canvas");
   placeholder.width=2;placeholder.height=2;
   var off=placeholder.transferControlToOffscreen();
   out.push("transfer:"+(off instanceof OffscreenCanvas)+"/"+off.width+"x"+off.height);
   try{placeholder.getContext("2d");out.push("placeholderCtx:ok");}
   catch(e){out.push("placeholderCtx:"+e.name);}
   try{placeholder.transferControlToOffscreen();out.push("transferAgain:ok");}
   catch(e){out.push("transferAgain:"+e.name);}
   var octx=off.getContext("2d");
   octx.fillStyle="#ff00ff";
   octx.fillRect(0,0,2,2);
   off.commit();
   out.push("commit:ok");
   var withCtx=document.createElement("canvas");
   withCtx.getContext("2d");
   try{withCtx.transferControlToOffscreen();out.push("transferWithCtx:ok");}
   catch(e){out.push("transferWithCtx:"+e.name);}
 });
"##,
    ),
];

const WORKER_SCRIPT: &str = r##"
onmessage = function (e) {
  var out = [];
  var names = ["FileSystemHandle","FileSystemFileHandle",
    "FileSystemDirectoryHandle",
    "FileSystemWritableFileStream",
    "FileSystemSyncAccessHandle","OffscreenCanvas",
    "OffscreenCanvasRenderingContext2D","ImageBitmap",
    "createImageBitmap","VideoFrame","AudioData"];
  for (var i = 0; i < names.length; i++) {
    out.push(names[i] + "=" + typeof globalThis[names[i]]);
  }
  var absent = ["showOpenFilePicker","PaymentRequest",
    "SpeechSynthesis","SpeechRecognition",
    "speechSynthesis"];
  for (var j = 0; j < absent.length; j++) {
    out.push(absent[j] + "=" + typeof globalThis[absent[j]]);
  }
  var oc = new OffscreenCanvas(3, 3);
  var ctx = oc.getContext("2d");
  ctx.fillStyle = "#ff0000";
  ctx.fillRect(0, 0, 3, 3);
  ctx.fillStyle = "#0000ff";
  ctx.fillRect(1, 1, 1, 1);
  out.push("px=" + Array.prototype.slice.call(
    ctx.getImageData(1, 1, 1, 1).data).join(","));
  out.push("ctxCanvas=" + (ctx.canvas === oc));
  navigator.storage.getDirectory().then(function (root) {
    out.push("root=" + root.kind);
    return root.getFileHandle("worker-proof.txt",
      { create: true });
  }).then(function (file) {
    return file.createSyncAccessHandle();
  }).then(function (handle) {
    out.push("sync=" + (handle instanceof
      FileSystemSyncAccessHandle));
    var written = handle.write(
      new TextEncoder().encode("from worker"));
    handle.flush();
    out.push("written=" + written + "/" +
      handle.getSize());
    var buf = new Uint8Array(11);
    var read = handle.read(buf, { at: 0 });
    out.push("read=" + read + "/" +
      new TextDecoder().decode(buf));
    handle.truncate(4);
    out.push("truncated=" + handle.getSize());
    handle.close();
    try { handle.getSize(); out.push("closed=ok"); }
    catch (err) { out.push("closed=" + err.name); }
    return oc.convertToBlob();
  }).then(function (blob) {
    out.push("blob=" + blob.type + "/" + (blob.size > 0));
    return createImageBitmap(blob);
  }).then(function (bitmap) {
    out.push("bitmap=" + bitmap.width + "x" +
      bitmap.height);
    postMessage(out.join("\n"));
  }).catch(function (err) {
    out.push("error=" + err.name + ":" + err.message);
    postMessage(out.join("\n"));
  });
};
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

const WORKER_PAGE_SCRIPT: &str = r##"
globalThis.__r = 'pending'; globalThis.__err = '';
var w = new Worker('/w.js');
w.onmessage = function (e) {
  var lines = String(e.data);
  navigator.storage.getDirectory().then(function (root) {
    return root.getFileHandle('worker-proof.txt');
  }).then(function (file) {
    return file.getFile();
  }).then(function (f) {
    return f.text();
  }).then(function (text) {
    globalThis.__r = lines + '\npageRead=' + text;
    return navigator.storage.getDirectory();
  }).then(function (root) {
    return root.removeEntry('worker-proof.txt');
  }).then(function () {
    w.terminate();
  }).catch(function (err) {
    globalThis.__r = lines + '\npageReadError=' +
      err.name + ':' + err.message;
    w.terminate();
  });
};
w.onerror = function (e) {
  globalThis.__err = 'worker-error:' + e.message;
};
w.postMessage('go');
"##;

#[test]
fn file_payment_differential() {
    let (_guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, DIFF_SCRIPTS, 0);
    report("sync", DIFF_SCRIPTS.len(), &mismatches);
}

#[test]
fn file_payment_async_differential() {
    let (_guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, DIFF_ASYNC_SCRIPTS, 1);
    report("async", DIFF_ASYNC_SCRIPTS.len(), &mismatches);
}

#[test]
fn file_payment_worker_differential() {
    worker_exe();
    let (_guard, mut realm) = realm();
    // QuickJS worker thread.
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
    // tok-js worker child process (OPFS proxies to the
    // parent store, like IndexedDB).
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
    eprintln!("file_payment worker: 1/1 identical");
}

#[test]
fn file_payment_reset_restores_shape() {
    let (_guard, mut realm) = realm();
    let script = r##"
 var out=[];
 out.push(typeof OffscreenCanvas+"/"+typeof PaymentRequest+"/"+typeof speechSynthesis);
 out.push(speechSynthesis.pending+"/"+speechSynthesis.speaking);
 return out.join(";");
"##;
    let quick = diff_quick(script);
    let tok = diff_tok(&mut realm, script);
    assert_eq!(quick, tok);
    eprintln!("file_payment reset: 1/1 identical");
}
