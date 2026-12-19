//! WebCodecs round R19 differential tests (Erin
//! 2026-12-18 "continue to do rounds and rounds of
//! js api's"; beyond-100 list in
//! tok-js/docs/WEB-API-NEXT.md). One shared family
//! file (src/bindings/webcodecs_family.js, QuickJS
//! via api178.rs, tok-js prelude parts 35/36/37).
//! avc1 encode/decode is real over the openh264 host
//! (bindings/webcodecs.rs; tok op 1105), PCM audio
//! and PNG/BMP/GIF ImageDecoder are real in JS;
//! vp9/av01/opus/aac configs assert honest
//! supported:false + NotSupportedError, never fake
//! frames.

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
    realm.reset_webcodecs();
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
        eprintln!("webcodecs {label}: {total}/{total} identical");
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
 var names=["VideoEncoder","VideoDecoder","AudioEncoder","AudioDecoder","EncodedVideoChunk","EncodedAudioChunk","VideoColorSpace","ImageDecoder","ImageTrack","ImageTrackList","VideoFrame","AudioData"];
 var out=[];
 for(var i=0;i<names.length;i++){var c=globalThis[names[i]];out.push(names[i]+":"+typeof c+"/"+(c&&c.name)+"/"+(c&&c.length));}
 out.push("statics:"+typeof VideoEncoder.isConfigSupported+"/"+VideoEncoder.isConfigSupported.length+"/"+typeof VideoDecoder.isConfigSupported+"/"+typeof AudioEncoder.isConfigSupported+"/"+typeof AudioDecoder.isConfigSupported+"/"+typeof ImageDecoder.isTypeSupported+"/"+ImageDecoder.isTypeSupported.length);
 function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
 out.push("encKeys:"+keys(VideoEncoder.prototype));
 out.push("decKeys:"+keys(VideoDecoder.prototype));
 out.push("aencKeys:"+keys(AudioEncoder.prototype));
 out.push("chunkKeys:"+keys(EncodedVideoChunk.prototype)+"/"+keys(EncodedAudioChunk.prototype));
 out.push("csKeys:"+keys(VideoColorSpace.prototype));
 out.push("imgKeys:"+keys(ImageDecoder.prototype)+"/"+keys(ImageTrack.prototype)+"/"+keys(ImageTrackList.prototype));
 out.push("chains:"+(Object.getPrototypeOf(VideoEncoder.prototype)===EventTarget.prototype)+"/"+(Object.getPrototypeOf(AudioDecoder.prototype)===EventTarget.prototype)+"/"+(Object.getPrototypeOf(ImageTrackList.prototype)===EventTarget.prototype)+"/"+(Object.getPrototypeOf(VideoEncoder)===EventTarget));
 var enc=new VideoEncoder({output:function(){},error:function(){}});
 out.push("enc:"+[enc.state,enc.encodeQueueSize,enc.ondequeue,enc instanceof VideoEncoder,enc instanceof EventTarget,Object.prototype.toString.call(enc)].join("/"));
 var dec=new VideoDecoder({output:function(){},error:function(){}});
 out.push("dec:"+[dec.state,dec.decodeQueueSize,Object.prototype.toString.call(dec)].join("/"));
 var gd=Object.getOwnPropertyDescriptor(globalThis,"VideoEncoder");
 out.push("globalDesc:"+gd.enumerable+"/"+gd.writable+"/"+gd.configurable);
 var d=Object.getOwnPropertyDescriptor(VideoEncoder.prototype,"state");
 out.push("stateDesc:"+typeof d.get+"/"+typeof d.set+"/"+d.enumerable+"/"+d.configurable+"/"+d.get.name);
 return out.join(";");
"##,
    ),
    (
        "chunks-colorspace",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 var chunk=new EncodedVideoChunk({type:"key",timestamp:1000,duration:33333,data:new Uint8Array([1,2,3,4])});
 out.push("chunk:"+[chunk.type,chunk.timestamp,chunk.duration,chunk.byteLength,chunk instanceof EncodedVideoChunk,Object.prototype.toString.call(chunk)].join("/"));
 var dest=new Uint8Array(4);chunk.copyTo(dest);
 out.push("copy:"+dest.join(","));
 out.push("copySmall:"+t(function(){chunk.copyTo(new Uint8Array(2));}));
 out.push("copyBad:"+t(function(){chunk.copyTo({});}));
 var achunk=new EncodedAudioChunk({type:"delta",timestamp:-5,data:new Uint8Array([9])});
 out.push("achunk:"+[achunk.type,achunk.timestamp,achunk.duration,achunk.byteLength].join("/"));
 out.push("validate:"+t(function(){return new EncodedVideoChunk({type:"bogus",timestamp:0,data:new Uint8Array(1)});})+"|"+t(function(){return new EncodedVideoChunk({timestamp:0,data:new Uint8Array(1)});})+"|"+t(function(){return new EncodedVideoChunk({type:"key",data:new Uint8Array(1)});})+"|"+t(function(){return new EncodedVideoChunk({type:"key",timestamp:0});})+"|"+t(function(){return new EncodedVideoChunk({type:"key",timestamp:0,data:{}});})+"|"+t(function(){return EncodedVideoChunk({type:"key",timestamp:0,data:new Uint8Array(1)});}));
 var cs=new VideoColorSpace({primaries:"bt709",transfer:"pq",matrix:"bt2020-ncl",fullRange:true});
 out.push("cs:"+[cs.primaries,cs.transfer,cs.matrix,cs.fullRange,cs instanceof VideoColorSpace,Object.prototype.toString.call(cs),JSON.stringify(cs.toJSON())].join("/"));
 var empty=new VideoColorSpace();
 out.push("csEmpty:"+[empty.primaries,empty.transfer,empty.matrix,empty.fullRange].join("/"));
 out.push("csValidate:"+t(function(){return new VideoColorSpace({primaries:"bogus"});})+"|"+t(function(){return new VideoColorSpace({fullRange:"yes"});return "ok";})+"|"+t(function(){return VideoColorSpace();}));
 return out.join(";");
"##,
    ),
    (
        "config-state-sync",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 var errors=[];
 var enc=new VideoEncoder({output:function(){},error:function(e){errors.push(e.name);}});
 out.push("encodeUnconfigured:"+t(function(){enc.encode(new VideoFrame(new Uint8Array(64*48*4),{format:"RGBA",codedWidth:64,codedHeight:48,timestamp:0}));}));
 out.push("configureBad:"+t(function(){enc.configure({codec:"avc1.42001f"});})+"|"+t(function(){enc.configure({width:64,height:48});})+"|"+t(function(){enc.configure({codec:"avc1.42001f",width:0,height:48});})+"|"+t(function(){enc.configure({codec:"avc1.42001f",width:64,height:48,hardwareAcceleration:"bogus"});})+"|"+t(function(){enc.configure({codec:"avc1.42001f",width:64,height:48,avc:{format:"bogus"}});}));
 out.push("stateAfterBad:"+enc.state+"/"+errors.length);
 enc.configure({codec:"avc1.42001f",width:64,height:48,bitrate:500000,framerate:30});
 out.push("configured:"+enc.state);
 out.push("encodeBadArg:"+t(function(){enc.encode({});})+"|"+t(function(){enc.encode(new AudioData({format:"s16",sampleRate:8000,numberOfFrames:1,numberOfChannels:1,timestamp:0,data:new Int16Array(1)}));}));
 var closedFrame=new VideoFrame(new Uint8Array(64*48*4),{format:"RGBA",codedWidth:64,codedHeight:48,timestamp:0});
 closedFrame.close();
 out.push("encodeClosed:"+t(function(){enc.encode(closedFrame);}));
 enc.reset();
 out.push("afterReset:"+enc.state+"/"+enc.encodeQueueSize);
 out.push("encodeAfterReset:"+t(function(){enc.encode(new VideoFrame(new Uint8Array(64*48*4),{format:"RGBA",codedWidth:64,codedHeight:48,timestamp:0}));}));
 enc.close();
 out.push("afterClose:"+enc.state);
 out.push("closeAgain:"+t(function(){enc.close();})+"|"+t(function(){enc.reset();})+"|"+t(function(){enc.configure({codec:"avc1.42001f",width:64,height:48});}));
 var aenc=new AudioEncoder({output:function(){},error:function(){}});
 out.push("audioConfigureBad:"+t(function(){aenc.configure({codec:"opus"});})+"|"+t(function(){aenc.configure({codec:"opus",sampleRate:0,numberOfChannels:2});})+"|"+t(function(){aenc.configure({codec:"mp4a.40.2",sampleRate:48000,numberOfChannels:2,aac:{format:"bogus"}});}));
 out.push("ctorValidate:"+t(function(){return new VideoEncoder({});})+"|"+t(function(){return new VideoEncoder({output:function(){}});})+"|"+t(function(){return new VideoDecoder({output:1,error:function(){}});})+"|"+t(function(){return VideoEncoder({output:function(){},error:function(){}});}));
 return out.join(";");
"##,
    ),
    (
        "frame-audio-depth",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 var frame=new VideoFrame(new Uint8Array([255,0,0,255,0,255,0,255]),{format:"RGBA",codedWidth:2,codedHeight:1,timestamp:1000,visibleRect:{x:1,y:0,width:1,height:1},colorSpace:{primaries:"bt709",transfer:"iec61966-2-1",matrix:"rgb",fullRange:true}});
 out.push("rects:"+(frame.codedRect instanceof DOMRectReadOnly)+"/"+JSON.stringify(frame.codedRect)+"/"+(frame.visibleRect instanceof DOMRectReadOnly)+"/"+frame.visibleRect.x+"/"+frame.visibleRect.width);
 out.push("colorSpace:"+(frame.colorSpace instanceof VideoColorSpace)+"/"+frame.colorSpace.primaries+"/"+frame.colorSpace.fullRange+"/"+(frame.colorSpace===frame.colorSpace));
 out.push("alloc:"+frame.allocationSize()+"/"+frame.allocationSize({format:"I420"})+"/"+frame.allocationSize({rect:{x:0,y:0,width:1,height:1}}));
 out.push("allocBad:"+t(function(){return frame.allocationSize({format:"XYZ"});})+"|"+t(function(){return frame.allocationSize({rect:{x:1,y:0,width:2,height:1}});}));
 out.push("frameValidate:"+t(function(){return new VideoFrame(new Uint8Array(4),{format:"RGBA",codedWidth:2,codedHeight:2,timestamp:0});})+"|"+t(function(){return new VideoFrame(new Uint8Array(16),{format:"RGBA",codedWidth:0,codedHeight:2,timestamp:0});})+"|"+t(function(){return new VideoFrame(new Uint8Array(16),{format:"RGBA",codedWidth:2,codedHeight:2,timestamp:0,visibleRect:{x:0,y:0,width:3,height:1}});}));
 var copy=frame.clone();
 copy.close();
 out.push("closedRects:"+copy.codedRect+"/"+copy.visibleRect+"/"+copy.format);
 var audio=new AudioData({format:"f32-planar",sampleRate:48000,numberOfFrames:2,numberOfChannels:2,timestamp:0,data:new Float32Array([0.5,-0.5,0.25,-0.25])});
 var dest=new Int16Array(2);
 audio.copyTo(dest,{planeIndex:0,format:"s16"});
 out.push("audioConvert:"+dest.join(","));
 var dest2=new Uint8Array(2);
 audio.copyTo(dest2,{planeIndex:1,format:"u8"});
 out.push("audioConvertU8:"+dest2.join(","));
 out.push("audioCopyBad:"+t(function(){audio.copyTo(new Int16Array(2),{planeIndex:5});})+"|"+t(function(){audio.copyTo(new Int16Array(2),{frameOffset:1,frameCount:5});})+"|"+t(function(){audio.copyTo(new Int16Array(2),{format:"bogus"});}));
 out.push("audioValidate:"+t(function(){return new AudioData({format:"s16",sampleRate:0,numberOfFrames:1,numberOfChannels:1,timestamp:0,data:new Int16Array(1)});})+"|"+t(function(){return new AudioData({format:"s16",sampleRate:8000,numberOfFrames:4,numberOfChannels:2,timestamp:0,data:new Int16Array(1)});}));
 return out.join(";");
"##,
    ),
    (
        "illegal-brand-subclass",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("illegal:"+t(function(){return new ImageTrack();})+"|"+t(function(){return new ImageTrackList();}));
 out.push("brand:"+t(function(){return Object.getOwnPropertyDescriptor(VideoEncoder.prototype,"state").get.call({});})+"|"+t(function(){return VideoDecoder.prototype.decode.call({},new EncodedVideoChunk({type:"key",timestamp:0,data:new Uint8Array(1)}));})+"|"+t(function(){return EncodedVideoChunk.prototype.copyTo.call({},new Uint8Array(1));})+"|"+t(function(){return Object.getOwnPropertyDescriptor(VideoColorSpace.prototype,"primaries").get.call({});})+"|"+t(function(){return ImageDecoder.prototype.decode.call({});}));
 class MyEncoder extends VideoEncoder {}
 var mine=new MyEncoder({output:function(){},error:function(){}});
 out.push("subclassEnc:"+(mine instanceof MyEncoder)+"/"+(mine instanceof VideoEncoder)+"/"+mine.state);
 mine.configure({codec:"avc1.42001f",width:64,height:48});
 out.push("subclassConfigured:"+mine.state);
 mine.close();
 class MyChunk extends EncodedVideoChunk {}
 var mc=new MyChunk({type:"key",timestamp:7,data:new Uint8Array([1,2])});
 out.push("subclassChunk:"+(mc instanceof MyChunk)+"/"+(mc instanceof EncodedVideoChunk)+"/"+mc.byteLength+"/"+mc.timestamp);
 class MyColor extends VideoColorSpace {}
 out.push("subclassColor:"+(new MyColor({primaries:"bt2020"}) instanceof VideoColorSpace)+"/"+new MyColor({primaries:"bt2020"}).primaries);
 return out.join(";");
"##,
    ),
];

const DIFF_ASYNC_SCRIPTS: &[(&str, &str)] = &[
    (
        "is-config-supported",
        r##"
 function show(label,p){p.then(function(r){out.push(label+":"+r.supported+"/"+r.config.codec+"/"+(r.config.width||r.config.sampleRate||""));},function(e){out.push(label+":reject:"+e.name+":"+e.message);});}
 show("avcEnc",VideoEncoder.isConfigSupported({codec:"avc1.42001f",width:640,height:480,bitrate:1000000}));
 show("avcEncOdd",VideoEncoder.isConfigSupported({codec:"avc1.42001f",width:641,height:480}));
 show("avcEncHw",VideoEncoder.isConfigSupported({codec:"avc1.42001f",width:640,height:480,hardwareAcceleration:"prefer-hardware"}));
 show("vp9Enc",VideoEncoder.isConfigSupported({codec:"vp09.00.10.08",width:640,height:480}));
 show("av1Enc",VideoEncoder.isConfigSupported({codec:"av01.0.04M.08",width:640,height:480}));
 show("avcDec",VideoDecoder.isConfigSupported({codec:"avc1.640028",codedWidth:640,codedHeight:480}));
 show("hevDec",VideoDecoder.isConfigSupported({codec:"hev1.1.6.L93.B0"}));
 show("opusEnc",AudioEncoder.isConfigSupported({codec:"opus",sampleRate:48000,numberOfChannels:2}));
 show("aacDec",AudioDecoder.isConfigSupported({codec:"mp4a.40.2",sampleRate:48000,numberOfChannels:2}));
 show("pcmEnc",AudioEncoder.isConfigSupported({codec:"pcm-s16",sampleRate:48000,numberOfChannels:2}));
 show("pcmDec",AudioDecoder.isConfigSupported({codec:"pcm-f32",sampleRate:44100,numberOfChannels:1}));
 show("badEnc",VideoEncoder.isConfigSupported({codec:"avc1.42001f"}));
 show("badAudio",AudioEncoder.isConfigSupported({codec:"opus",sampleRate:48000}));
"##,
    ),
    (
        "video-roundtrip-annexb",
        r##"
 var chunks=[];var metas=[];var errors=[];var dequeues=0;
 var enc=new VideoEncoder({output:function(c,m){chunks.push(c);metas.push(m);},error:function(e){errors.push(e.name+":"+e.message);}});
 enc.ondequeue=function(){dequeues++;};
 enc.configure({codec:"avc1.42001f",width:64,height:48,bitrate:500000,framerate:30,avc:{format:"annexb"}});
 function solid(r,g,b,ts){var d=new Uint8Array(64*48*4);for(var i=0;i<64*48;i++){d[i*4]=r;d[i*4+1]=g;d[i*4+2]=b;d[i*4+3]=255;}return new VideoFrame(d,{format:"RGBA",codedWidth:64,codedHeight:48,timestamp:ts,duration:33333});}
 enc.encode(solid(200,30,30,0),{keyFrame:true});
 enc.encode(solid(30,30,200,33333));
 out.push("queue:"+enc.encodeQueueSize);
 enc.flush().then(function(){
   out.push("encoded:"+chunks.length+"/"+chunks[0].type+"/"+chunks[1].type+"/"+(chunks[0].byteLength>0)+"/"+chunks[0].timestamp+"/"+chunks[1].timestamp+"/"+errors.length+"/"+dequeues);
   out.push("meta:"+(metas[0].decoderConfig&&metas[0].decoderConfig.codec)+"/"+(metas[0].decoderConfig&&metas[0].decoderConfig.codedWidth)+"/"+typeof (metas[0].decoderConfig&&metas[0].decoderConfig.description));
   var frames=[];var decErrors=[];
   var dec=new VideoDecoder({output:function(f){frames.push(f);},error:function(e){decErrors.push(e.name+":"+e.message);}});
   dec.configure({codec:"avc1.42001f",codedWidth:64,codedHeight:48});
   dec.decode(chunks[0]);dec.decode(chunks[1]);
   return dec.flush().then(function(){
     out.push("decoded:"+frames.length+"/"+decErrors.length+"/"+frames[0].format+"/"+frames[0].codedWidth+"x"+frames[0].codedHeight+"/"+frames[0].timestamp+"/"+frames[1].timestamp+"/"+frames[0].colorSpace.primaries);
     var dest=new Uint8Array(frames[0].allocationSize({format:"RGBA"}));
     return frames[0].copyTo(dest,{format:"RGBA"}).then(function(layout){
       var center=(24*64+32)*4;
       out.push("pixelApprox:"+(Math.abs(dest[center]-200)<=40)+"/"+(dest[center+1]<90)+"/"+(dest[center+2]<90)+"/"+layout.length+"/"+layout[0].stride);
       enc.close();dec.close();
       out.push("closed:"+enc.state+"/"+dec.state);
     });
   });
 },function(e){out.push("flushReject:"+e.name+":"+e.message);}).then(null,function(e){out.push("roundtripError:"+e.name+":"+e.message);});
"##,
    ),
    (
        "video-avc-format",
        r##"
 var chunks=[];var metas=[];
 var enc=new VideoEncoder({output:function(c,m){chunks.push(c);metas.push(m);},error:function(e){out.push("encError:"+e.name+":"+e.message);}});
 enc.configure({codec:"avc1.42001f",width:64,height:48,bitrate:500000});
 var d=new Uint8Array(64*48*4);
 for(var i=0;i<64*48;i++){d[i*4]=20;d[i*4+1]=180;d[i*4+2]=20;d[i*4+3]=255;}
 enc.encode(new VideoFrame(d,{format:"RGBA",codedWidth:64,codedHeight:48,timestamp:5000}),{keyFrame:true});
 enc.flush().then(function(){
   var desc=metas[0].decoderConfig.description;
   out.push("avcMeta:"+chunks[0].type+"/"+(desc instanceof ArrayBuffer)+"/"+(desc&&desc.byteLength>10)+"/"+(desc&&new Uint8Array(desc)[0]));
   var frames=[];
   var dec=new VideoDecoder({output:function(f){frames.push(f);},error:function(e){out.push("decError:"+e.name+":"+e.message);}});
   dec.configure({codec:"avc1.42001f",description:desc});
   dec.decode(chunks[0]);
   return dec.flush().then(function(){
     out.push("avcDecoded:"+frames.length+"/"+frames[0].timestamp+"/"+frames[0].codedWidth+"x"+frames[0].codedHeight);
     enc.close();dec.close();
   });
 },function(e){out.push("flushReject:"+e.name);});
"##,
    ),
    (
        "unsupported-and-errors",
        r##"
 var enc=new VideoEncoder({output:function(){out.push("encOutput");},error:function(e){out.push("encError:"+e.name+"/"+enc.state);}});
 enc.configure({codec:"vp09.00.10.08",width:640,height:480});
 out.push("vp9StateSync:"+enc.state);
 var aenc=new AudioEncoder({output:function(){out.push("aencOutput");},error:function(e){out.push("aencError:"+e.name+"/"+aenc.state);}});
 aenc.configure({codec:"opus",sampleRate:48000,numberOfChannels:2});
 var dec=new VideoDecoder({output:function(){out.push("decOutput");},error:function(e){out.push("decError:"+e.name+"/"+dec.state);}});
 dec.configure({codec:"avc1.42001f"});
 dec.decode(new EncodedVideoChunk({type:"delta",timestamp:0,data:new Uint8Array([0,0,0,1,65])}));
 dec.flush().then(function(){out.push("decFlushResolved");},function(e){out.push("decFlushReject:"+e.name);});
 var fresh=new VideoDecoder({output:function(){},error:function(){}});
 fresh.flush().then(function(){out.push("freshFlushResolved");},function(e){out.push("freshFlushReject:"+e.name+":"+e.message);});
"##,
    ),
    (
        "pcm-audio-roundtrip",
        r##"
 var chunks=[];var metas=[];
 var enc=new AudioEncoder({output:function(c,m){chunks.push(c);metas.push(m);},error:function(e){out.push("encError:"+e.name+":"+e.message);}});
 enc.configure({codec:"pcm-s16",sampleRate:48000,numberOfChannels:2});
 enc.encode(new AudioData({format:"f32-planar",sampleRate:48000,numberOfFrames:4,numberOfChannels:2,timestamp:1000,data:new Float32Array([0.5,-0.5,0.25,-0.25,1,-1,0,0])}));
 enc.flush().then(function(){
   out.push("pcmChunk:"+chunks.length+"/"+chunks[0].type+"/"+chunks[0].timestamp+"/"+chunks[0].duration+"/"+chunks[0].byteLength+"/"+metas[0].decoderConfig.codec+"/"+metas[0].decoderConfig.sampleRate);
   var datas=[];
   var dec=new AudioDecoder({output:function(a){datas.push(a);},error:function(e){out.push("decError:"+e.name+":"+e.message);}});
   dec.configure({codec:"pcm-s16",sampleRate:48000,numberOfChannels:2});
   dec.decode(chunks[0]);
   return dec.flush().then(function(){
     var dest=new Int16Array(4);
     datas[0].copyTo(dest,{planeIndex:0});
     out.push("pcmDecoded:"+datas.length+"/"+datas[0].format+"/"+datas[0].numberOfFrames+"/"+datas[0].numberOfChannels+"/"+datas[0].timestamp+"/"+dest.join(","));
     enc.close();dec.close();
   });
 },function(e){out.push("flushReject:"+e.name);});
"##,
    ),
    (
        "image-decoder",
        r##"
 function b64(s){var raw=atob(s);var out=new Uint8Array(raw.length);for(var i=0;i<raw.length;i++)out[i]=raw.charCodeAt(i);return out;}
 ImageDecoder.isTypeSupported("image/png").then(function(v){out.push("pngSupported:"+v);});
 ImageDecoder.isTypeSupported("image/gif").then(function(v){out.push("gifSupported:"+v);});
 ImageDecoder.isTypeSupported("image/jpeg").then(function(v){out.push("jpegSupported:"+v);});
 ImageDecoder.isTypeSupported("image/webp").then(function(v){out.push("webpSupported:"+v);});
 try{new ImageDecoder({data:new Uint8Array(4),type:"image/jpeg"});out.push("jpegCtor:ok");}catch(e){out.push("jpegCtor:"+e.name+":"+e.message);}
 var png=new ImageDecoder({data:b64("iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAYAAABytg0kAAAAEklEQVR4nGP4z8DwHwyBNBgAAEnICff5q7YNAAAAAElFTkSuQmCC"),type:"image/png"});
 out.push("pngSync:"+png.type+"/"+png.tracks.length+"/"+png.tracks.selectedIndex+"/"+(png.tracks instanceof ImageTrackList));
 png.tracks.ready.then(function(){
   out.push("pngTracks:"+png.tracks.length+"/"+png.tracks.selectedIndex+"/"+png.tracks.selectedTrack.animated+"/"+png.tracks.selectedTrack.frameCount+"/"+(png.tracks[0]===png.tracks.selectedTrack));
   return png.decode();
 }).then(function(result){
   var dest=new Uint8Array(result.image.allocationSize());
   return result.image.copyTo(dest).then(function(){
     out.push("pngFrame:"+result.complete+"/"+result.image.format+"/"+result.image.codedWidth+"x"+result.image.codedHeight+"/"+dest[0]+","+dest[1]+","+dest[2]+","+dest[3]+"/"+result.image.colorSpace.matrix);
     return png.complete;
   });
 }).then(function(){out.push("pngComplete:resolved");startGif();},function(e){out.push("pngError:"+e.name+":"+e.message);});
 function startGif(){
 var gif=new ImageDecoder({data:b64("R0lGODlhBAADAIEAAP8AAAAAAAAAAAAAACH/C05FVFNDQVBFMi4wAwEAAAAh+QQACgAAACwAAAAABAADAAAICAABCBxIUGBAACH5BAEKAAEALAAAAAAEAAMAgQAA/wAAAAAAAAAAAAgIAAEIHEhQYEAAOw=="),type:"image/gif",preferAnimation:true});
 gif.complete.then(function(){out.push("gifComplete:resolved");},function(e){out.push("gifComplete:"+e.name+":"+e.message);});
 gif.tracks.ready.then(function(){
   var track=gif.tracks.selectedTrack;
   out.push("gifTracks:"+track.animated+"/"+track.frameCount+"/"+track.repetitionCount+"/"+track.selected);
   return gif.decode({frameIndex:0}).then(function(r0){
     return gif.decode({frameIndex:1}).then(function(r1){
       var d0=new Uint8Array(r0.image.allocationSize());
       var d1=new Uint8Array(r1.image.allocationSize());
       return r0.image.copyTo(d0).then(function(){return r1.image.copyTo(d1);}).then(function(){
         out.push("gifFrames:"+r0.image.codedWidth+"x"+r0.image.codedHeight+"/"+r0.image.timestamp+"/"+r0.image.duration+"/"+r1.image.timestamp+"/"+d0[0]+","+d0[2]+"/"+d1[0]+","+d1[2]);
         return gif.decode({frameIndex:2}).then(function(){out.push("gifRange:resolved");},function(e){out.push("gifRange:"+e.name+":"+e.message);});
       });
     });
   });
 }).then(function(){gif.close();out.push("gifClosedDecode:pending");
   gif.decode().then(function(){out.push("gifClosedDecode:resolved");},function(e){out.push("gifClosedDecode:"+e.name);});
 },function(e){out.push("gifError:"+e.name+":"+e.message);});
 var bad=new ImageDecoder({data:new Uint8Array([1,2,3,4]),type:"image/png"});
 bad.complete.then(function(){out.push("badComplete:resolved");},function(e){out.push("badComplete:"+e.name+":"+e.message);});
 bad.decode().then(function(){out.push("badDecode:resolved");},function(e){out.push("badDecode:"+e.name);});
 }
"##,
    ),
    (
        "frame-copyto-convert",
        r##"
 var i420=new Uint8Array(2*2+1+1);
 i420[0]=76;i420[1]=76;i420[2]=76;i420[3]=76;i420[4]=85;i420[5]=255;
 var frame=new VideoFrame(i420,{format:"I420",codedWidth:2,codedHeight:2,timestamp:0});
 var dest=new Uint8Array(frame.allocationSize({format:"RGBA"}));
 frame.copyTo(dest,{format:"RGBA"}).then(function(layout){
   out.push("i420ToRgba:"+dest[0]+","+dest[1]+","+dest[2]+","+dest[3]+"/"+layout.length);
   var bgra=new Uint8Array(16);
   return frame.copyTo(bgra,{format:"BGRA"}).then(function(){
     out.push("i420ToBgra:"+bgra[0]+","+bgra[1]+","+bgra[2]);
     var small=new Uint8Array(4);
     return frame.copyTo(small,{format:"RGBA"}).then(function(){out.push("small:resolved");},function(e){out.push("small:"+e.name+":"+e.message);});
   });
 }).then(function(){
   var rgba=new VideoFrame(new Uint8Array([255,0,0,255]),{format:"RGBA",codedWidth:1,codedHeight:1,timestamp:0});
   var nv12=new Uint8Array(rgba.allocationSize({format:"NV12"}));
   return rgba.copyTo(nv12,{format:"NV12"}).then(function(layout){
     out.push("rgbaToNv12:"+nv12.join(",")+"/"+layout.length+"/"+layout[1].stride);
   });
 },function(e){out.push("copyError:"+e.name+":"+e.message);});
"##,
    ),
    (
        "flush-reset-close",
        r##"
 var enc=new VideoEncoder({output:function(){},error:function(e){out.push("encError:"+e.name);}});
 enc.configure({codec:"avc1.42001f",width:64,height:48});
 var d=new Uint8Array(64*48*4);
 enc.encode(new VideoFrame(d,{format:"RGBA",codedWidth:64,codedHeight:48,timestamp:0}),{keyFrame:true});
 var flushed=enc.flush();
 enc.reset();
 out.push("afterReset:"+enc.state+"/"+enc.encodeQueueSize);
 flushed.then(function(){out.push("flushAfterReset:resolved");},function(e){out.push("flushAfterReset:"+e.name);});
 enc.configure({codec:"avc1.42001f",width:64,height:48});
 enc.encode(new VideoFrame(d,{format:"RGBA",codedWidth:64,codedHeight:48,timestamp:0}),{keyFrame:true});
 enc.flush().then(function(){out.push("secondFlush:resolved/"+enc.state);enc.close();out.push("closed:"+enc.state);},function(e){out.push("secondFlush:"+e.name);});
"##,
    ),
];

const WORKER_SCRIPT: &str = r##"
onmessage = function (e) {
  var out = [];
  var names = ["VideoEncoder","VideoDecoder","AudioEncoder","AudioDecoder","EncodedVideoChunk","EncodedAudioChunk","VideoColorSpace","ImageDecoder","ImageTrack","ImageTrackList","VideoFrame","AudioData"];
  for (var i = 0; i < names.length; i++) {
    out.push(names[i] + "=" + typeof globalThis[names[i]]);
  }
  var chunks = [];
  var enc = new VideoEncoder({
    output: function (c) { chunks.push(c); },
    error: function (err) { out.push("encError=" + err.name); }
  });
  enc.configure({codec:"avc1.42001f",width:64,height:48,avc:{format:"annexb"}});
  var d = new Uint8Array(64*48*4);
  for (var j = 0; j < 64*48; j++) { d[j*4]=200; d[j*4+3]=255; }
  enc.encode(new VideoFrame(d,{format:"RGBA",codedWidth:64,codedHeight:48,timestamp:0}),{keyFrame:true});
  enc.flush().then(function () {
    out.push("workerEncoded=" + chunks.length + "/" + chunks[0].type + "/" + (chunks[0].byteLength > 0));
    enc.close();
    postMessage(out.join("\n"));
  }, function (err) {
    out.push("workerFlush=" + err.name);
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
fn webcodecs_differential() {
    let (_guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, DIFF_SCRIPTS, 0);
    report("sync", DIFF_SCRIPTS.len(), &mismatches);
}

#[test]
fn webcodecs_async_differential() {
    let (_guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, DIFF_ASYNC_SCRIPTS, 1);
    report("async", DIFF_ASYNC_SCRIPTS.len(), &mismatches);
}

#[test]
fn webcodecs_worker_differential() {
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
    eprintln!("webcodecs worker: 1/1 identical");
}

#[test]
fn webcodecs_reset_restores_shape() {
    let (_guard, mut realm) = realm();
    // First run configures a codec; reset (tok) /
    // fresh tab (QuickJS) must give identical shape
    // and a fresh unconfigured codec again.
    let script = r##"
 var out=[];
 var enc=new VideoEncoder({output:function(){},error:function(){}});
 enc.configure({codec:"avc1.42001f",width:64,height:48});
 out.push(enc.state+"/"+typeof EncodedVideoChunk+"/"+typeof ImageDecoder);
 return out.join(";");
"##;
    let quick = diff_quick(script);
    let tok = diff_tok(&mut realm, script);
    assert_eq!(quick, tok);
    let tok2 = diff_tok(&mut realm, script);
    assert_eq!(quick, tok2);
    eprintln!("webcodecs reset: 1/1 identical");
}
