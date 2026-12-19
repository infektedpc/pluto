//! Media + components round R11 differential tests
//! (Erin 2026-12-18 "continue to do rounds and rounds
//! of js api's"; ranking + audit in tok-js/docs/
//! WEB-API-NEXT.md — HTMLMediaElement 59, ShadowRoot
//! 60, CustomElementRegistry 61, Screen 62,
//! MediaSession 87, MSE 96). One shared family file
//! (src/bindings/media_components_family.js, QuickJS
//! via api178.rs, tok-js prelude part 23) is the
//! shape + missing-surface layer over the real
//! pluto-media session/MSE core both engines drive.
//! Scripts are deterministic: no real media decode in
//! the test host (request_media is a no-op), so
//! loadedmetadata/canplay/seek events are proven
//! through MSE append of the real fMP4 fixture, and
//! loadstart/emptied/error through resource
//! selection; ended/timeupdate from a playing clock
//! are not faked. Proto member order is asserted
//! sorted for native-rebuilt protos: tok-js shape
//! tombstones retain deleted-property position, so
//! order cannot be normalised there (family-owned
//! protos keep exact order).

use std::sync::Mutex;

use pluto_js::{EvalKind, JsEngine, JsValue, RealmConfig, TabJs, TokJsRealm};

static LOCK: Mutex<()> = Mutex::new(());

fn realm() -> (std::sync::MutexGuard<'static, ()>, TokJsRealm) {
    let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    (guard, TokJsRealm::new().expect("claim tok-js realm"))
}

const DIFF_DOC: &str = "<!doctype html><html><head><title>Test Page</title></head><body><div id=a>hello <span id=s slot=x>light</span></div><video id=v width=320 height=240 poster=p.png><track kind=subtitles label=English srclang=en src=subs.vtt default></video><audio id=au></audio></body></html>";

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
    realm.reset_media_components();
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
        eprintln!("media-components {label}: {total}/{total} identical");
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
 var names=["HTMLMediaElement","HTMLVideoElement","HTMLAudioElement","Audio","TimeRanges","TextTrack","TextTrackList","TextTrackCue","VTTCue","MediaError","MediaSession","MediaMetadata","MediaSource","SourceBuffer","SourceBufferList","MediaStream","MediaStreamTrack","MediaStreamTrackEvent","ShadowRoot","CustomElementRegistry","Screen","ScreenOrientation","HTMLSlotElement","HTMLTrackElement","ElementInternals","CustomStateSet","ValidityState","TrackEvent","AudioTrack","VideoTrack","AudioTrackList","VideoTrackList","RemotePlayback"];
 var out=[];
 for(var i=0;i<names.length;i++){var c=globalThis[names[i]];
  out.push(names[i]+":"+typeof c+"/"+(c&&c.name)+"/"+(c&&c.length));}
 out.push("absent:"+(typeof MediaCapabilities)+"/"+(typeof MediaKeys));
 out.push("globals:"+Object.getOwnPropertyDescriptor(globalThis,"customElements").enumerable+"/"+Object.getOwnPropertyDescriptor(globalThis,"screen").enumerable);
 return out.join(";");
"##,
    ),
    (
        "media-shape",
        r##"
 function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
 var v=document.getElementById("v"),a=document.getElementById("au");
 var out=[];
 out.push("inst:"+(v instanceof HTMLVideoElement)+"/"+(v instanceof HTMLMediaElement)+"/"+(v instanceof HTMLElement)+"/"+(v instanceof Element)+"/"+Object.prototype.toString.call(v));
 out.push("ainst:"+(a instanceof HTMLAudioElement)+"/"+(a instanceof HTMLMediaElement)+"/"+Object.prototype.toString.call(a));
 out.push("chains:"+(Object.getPrototypeOf(HTMLVideoElement.prototype)===HTMLMediaElement.prototype)+"/"+(Object.getPrototypeOf(HTMLAudioElement.prototype)===HTMLMediaElement.prototype)+"/"+(Object.getPrototypeOf(HTMLMediaElement.prototype)===HTMLElement.prototype)+"/"+(Object.getPrototypeOf(HTMLVideoElement)===HTMLMediaElement)+"/"+(Object.getPrototypeOf(HTMLMediaElement)===HTMLElement));
 out.push("ctorprop:"+(HTMLMediaElement.prototype.constructor===HTMLMediaElement)+"/"+(HTMLVideoElement.prototype.constructor===HTMLVideoElement));
 out.push("mediaKeys:"+keys(HTMLMediaElement.prototype));
 out.push("videoKeys:"+keys(HTMLVideoElement.prototype));
 out.push("audioKeys:"+keys(HTMLAudioElement.prototype));
 out.push("consts:"+[HTMLMediaElement.NETWORK_EMPTY,HTMLMediaElement.NETWORK_IDLE,HTMLMediaElement.NETWORK_LOADING,HTMLMediaElement.NETWORK_NO_SOURCE,HTMLMediaElement.HAVE_NOTHING,HTMLMediaElement.HAVE_METADATA,HTMLMediaElement.HAVE_CURRENT_DATA,HTMLMediaElement.HAVE_FUTURE_DATA,HTMLMediaElement.HAVE_ENOUGH_DATA,v.NETWORK_LOADING,v.HAVE_ENOUGH_DATA].join("/"));
 var d=Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype,"volume");
 out.push("volDesc:"+typeof d.get+"/"+typeof d.set+"/"+d.enumerable+"/"+d.configurable);
 var pd=Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype,"play");
 out.push("playDesc:"+typeof pd.value+"/"+pd.writable+"/"+pd.enumerable+"/"+pd.configurable+"/"+pd.value.name+"/"+pd.value.length);
 var hd=Object.getOwnPropertyDescriptor(HTMLElement.prototype,"onplay");
 out.push("handlerDesc:"+(hd?typeof hd.get+"/"+typeof hd.set:"missing")+"/"+v.onplay);
 out.push("state:"+[v.networkState,v.readyState,v.paused,v.ended,v.seeking,v.duration,v.currentTime,v.volume,v.muted,v.loop,v.autoplay,v.controls,v.defaultMuted,v.playbackRate,v.defaultPlaybackRate,JSON.stringify(v.preload),JSON.stringify(v.src),JSON.stringify(v.currentSrc),v.error,v.srcObject,v.crossOrigin,v.disableRemotePlayback,v.width,v.height,v.videoWidth,v.videoHeight,v.poster,v.playsInline,v.disablePictureInPicture].join("/"));
 out.push("lists:"+Object.prototype.toString.call(v.buffered)+"/"+Object.prototype.toString.call(v.seekable)+"/"+Object.prototype.toString.call(v.played)+"/"+Object.prototype.toString.call(v.textTracks)+"/"+Object.prototype.toString.call(v.audioTracks)+"/"+Object.prototype.toString.call(v.videoTracks)+"/"+v.buffered.length+"/"+v.seekable.length+"/"+v.played.length+"/"+v.audioTracks.length+"/"+v.videoTracks.length);
 out.push("remote:"+Object.prototype.toString.call(v.remote)+"/"+(v.remote instanceof RemotePlayback)+"/"+v.remote.state+"/"+(v.remote===v.remote));
 out.push("capture:"+(typeof v.captureStream));
 return out.join(";");
"##,
    ),
    (
        "media-behaviour",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var v=document.createElement("video");
 var out=[];
 out.push("vol:"+t(function(){v.volume=1.5;})+"|"+t(function(){v.volume=-0.1;})+"|"+t(function(){v.volume=NaN;})+"|"+(v.volume=0.25,v.volume));
 out.push("muted:"+(v.muted=true,v.muted)+"/"+v.hasAttribute("muted"));
 out.push("loop:"+(v.loop=true,v.loop)+"/"+v.getAttribute("loop")+"/"+(v.loop=false,v.hasAttribute("loop")));
 out.push("autoplay:"+(v.autoplay=true,v.getAttribute("autoplay")));
 out.push("controls:"+(v.controls=true,v.getAttribute("controls")));
 out.push("defaultMuted:"+(v.defaultMuted=true,v.defaultMuted)+"/"+v.getAttribute("muted"));
 out.push("preload:"+JSON.stringify(v.preload)+"/"+(v.setAttribute("preload",""),JSON.stringify(v.preload))+"/"+(v.setAttribute("preload","banana"),JSON.stringify(v.preload))+"/"+(v.preload="none",v.getAttribute("preload")+"/"+v.preload));
 out.push("crossOrigin:"+v.crossOrigin+"/"+(v.crossOrigin="anonymous",v.crossOrigin+"/"+v.getAttribute("crossorigin"))+"/"+(v.crossOrigin=null,v.crossOrigin+"/"+v.hasAttribute("crossorigin")));
 out.push("ct:"+(v.currentTime=5,v.currentTime)+"/"+v.seeking+"|"+t(function(){v.currentTime=NaN;})+"|"+t(function(){v.fastSeek(NaN);})+"|"+(v.fastSeek(2),v.currentTime));
 out.push("rate:"+(v.playbackRate=2,v.playbackRate)+"/"+(v.defaultPlaybackRate=0.5,v.defaultPlaybackRate));
 out.push("canPlay:"+[v.canPlayType("video/mp4"),v.canPlayType('video/mp4; codecs="avc1.42E01E"'),v.canPlayType("audio/mpeg"),v.canPlayType("video/webm"),v.canPlayType(""),v.canPlayType("nonsense")].map(JSON.stringify).join("/"));
 out.push("brand:"+t(function(){return HTMLMediaElement.prototype.play.call({});})+"|"+t(function(){return Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype,"volume").get.call({});})+"|"+t(function(){return HTMLMediaElement.prototype.load.call(document.createElement("div"));}) );
 out.push("illegal:"+t(function(){return new HTMLMediaElement();})+"|"+t(function(){return new HTMLVideoElement();})+"|"+t(function(){class S extends HTMLVideoElement{};return new S();}));
 var ac=new Audio();
 out.push("audioCtor:"+ac.tagName+"/"+(ac instanceof HTMLAudioElement)+"/"+ac.preload+"/"+JSON.stringify(ac.src));
 var ac2=new Audio("y.mp3");
 out.push("audioSrc:"+ac2.src+"/"+ac2.currentSrc+"/"+ac2.networkState);
 out.push("poster:"+(v.poster="p.png",v.poster)+"/"+v.getAttribute("poster"));
 out.push("dims:"+(v.width=640,v.width)+"/"+v.getAttribute("width")+"/"+(v.height=-5,v.height));
 out.push("playsInline:"+(v.playsInline=true,v.getAttribute("playsinline")));
 var q=v.getVideoPlaybackQuality();
 out.push("quality:"+typeof q.creationTime+"/"+q.totalVideoFrames+"/"+q.droppedVideoFrames+"/"+q.corruptedVideoFrames);
 return out.join(";");
"##,
    ),
    (
        "media-load-events",
        r##"
 var v=document.createElement("video");
 var events=[];
 ["loadstart","emptied","error","loadedmetadata","canplay","playing"].forEach(function(n){
  v.addEventListener(n,function(e){events.push(n+":"+(e instanceof Event)+"/"+e.target.tagName);});});
 var out=[];
 out.push("initial:"+v.networkState+"/"+v.error);
 v.src="x.mp4";
 out.push("src:"+v.src+"/"+v.currentSrc+"/"+v.networkState+"/"+v.readyState+"/"+v.error);
 v.pause();
 out.push("paused:"+v.paused+"/"+events.join(","));
 v.load();
 out.push("load:"+v.networkState+"/"+v.error+"/"+events.join(","));
 out.push("errorConsts:"+[MediaError.MEDIA_ERR_ABORTED,MediaError.MEDIA_ERR_NETWORK,MediaError.MEDIA_ERR_DECODE,MediaError.MEDIA_ERR_SRC_NOT_SUPPORTED].join("/"));
 var v2=document.createElement("video");
 var ev2=[];
 ["loadstart","error"].forEach(function(n){v2.addEventListener(n,function(){ev2.push(n);});});
 v2.load();
 out.push("emptyLoad:"+v2.networkState+"/"+v2.error.code+"/"+v2.error.message+"/"+Object.prototype.toString.call(v2.error)+"/"+(v2.error instanceof MediaError)+"/"+v2.error.MEDIA_ERR_SRC_NOT_SUPPORTED+"/"+ev2.join(","));
 var v3=document.createElement("video");
 v3.preload="none";v3.src="y.mp4";
 out.push("preloadNone:"+v3.networkState+"/"+v3.currentSrc+"/"+v3.error);
 v3.load();
 out.push("forced:"+v3.networkState+"/"+v3.error);
 return out.join(";");
"##,
    ),
    (
        "timeranges",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var v=document.getElementById("v");
 var out=[];
 out.push("illegal:"+t(function(){return new TimeRanges();}));
 out.push("empty:"+v.buffered.length+"/"+t(function(){return v.buffered.start(0);})+"|"+t(function(){return v.buffered.end(0);})+"|"+t(function(){return v.buffered.start(-1);}));
 out.push("brand:"+t(function(){return TimeRanges.prototype.start.call({},0);})+"|"+t(function(){return Object.getOwnPropertyDescriptor(TimeRanges.prototype,"length").get.call({});}));
 out.push("keys:"+Object.getOwnPropertyNames(TimeRanges.prototype).join(","));
 out.push("same:"+(v.buffered===v.buffered)+"/"+(v.seekable===v.seekable));
 return out.join(";");
"##,
    ),
    (
        "text-tracks",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var v=document.getElementById("v");
 var out=[];
 out.push("list:"+Object.prototype.toString.call(v.textTracks)+"/"+(v.textTracks instanceof TextTrackList)+"/"+v.textTracks.length+"/"+(v.textTracks===v.textTracks));
 var track=v.textTracks[0];
 out.push("track:"+Object.prototype.toString.call(track)+"/"+(track instanceof TextTrack)+"/"+(track instanceof EventTarget)+"/"+track.kind+"/"+track.label+"/"+track.language+"/"+JSON.stringify(track.id)+"/"+track.mode+"/"+track.cues+"/"+track.activeCues);
 out.push("illegal:"+t(function(){return new TextTrack();})+"|"+t(function(){return new TextTrackList();})+"|"+t(function(){return new TextTrackCue(0,1,"x");}));
 track.mode="hidden";
 out.push("hidden:"+track.mode+"/"+Object.prototype.toString.call(track.cues)+"/"+track.cues.length+"/"+track.activeCues.length);
 var cue=new VTTCue(0,1,"hello");
 out.push("cue:"+Object.prototype.toString.call(cue)+"/"+(cue instanceof VTTCue)+"/"+(cue instanceof TextTrackCue)+"/"+(cue instanceof EventTarget)+"/"+cue.startTime+"/"+cue.endTime+"/"+cue.text+"/"+cue.track+"/"+cue.id+"/"+cue.pauseOnExit+"/"+cue.region+"/"+cue.vertical+"/"+cue.snapToLines+"/"+cue.line+"/"+cue.lineAlign+"/"+cue.position+"/"+cue.positionAlign+"/"+cue.size+"/"+cue.align);
 track.addCue(cue);
 out.push("added:"+track.cues.length+"/"+(track.cues[0]===cue)+"/"+(cue.track===track)+"/"+(track.cues.getCueById("")===cue)+"/"+track.cues.getCueById("nope"));
 var cue2=new VTTCue(2,3,"bye");cue2.id="c2";track.addCue(cue2);
 out.push("cueList:"+track.cues.length+"/"+(track.cues.getCueById("c2")===cue2)+"/"+Object.prototype.toString.call(track.cues));
 track.removeCue(cue2);
 out.push("removed:"+track.cues.length+"/"+cue2.track+"|"+t(function(){track.removeCue(cue2);}));
 out.push("cueSetters:"+(cue.startTime=0.25,cue.startTime)+"/"+(cue.align="start",cue.align)+"|"+t(function(){cue.align="banana";})+"|"+t(function(){cue.vertical="sideways";})+"|"+t(function(){cue.size=101;})+"|"+t(function(){new VTTCue(0,1);}));
 out.push("cueHTML:"+cue.getCueAsHTML().textContent+"/"+Object.prototype.toString.call(cue.getCueAsHTML()));
 out.push("modeBad:"+t(function(){track.mode="banana";})+"/"+track.mode);
 var added=v.addTextTrack("captions","Caps","fr");
 out.push("addTextTrack:"+Object.prototype.toString.call(added)+"/"+added.kind+"/"+added.label+"/"+added.language+"/"+added.mode+"/"+v.textTracks.length+"/"+(v.textTracks[1]===added));
 out.push("addBad:"+t(function(){return v.addTextTrack("banana");})+"|"+t(function(){return v.addTextTrack();}));
 out.push("trackKeys:"+Object.getOwnPropertyNames(TextTrack.prototype).sort().join(","));
 out.push("listKeys:"+Object.getOwnPropertyNames(TextTrackList.prototype).sort().join(","));
 out.push("cueKeys:"+Object.getOwnPropertyNames(VTTCue.prototype).sort().join(","));
 out.push("baseCueKeys:"+Object.getOwnPropertyNames(TextTrackCue.prototype).sort().join(","));
 out.push("brand:"+t(function(){return Object.getOwnPropertyDescriptor(TextTrack.prototype,"kind").get.call({});}));
 return out.join(";");
"##,
    ),
    (
        "track-element",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var el=document.querySelector("track");
 var out=[];
 out.push("el:"+el.tagName+"/"+(el instanceof HTMLTrackElement)+"/"+(el instanceof HTMLElement)+"/"+Object.prototype.toString.call(el));
 out.push("members:"+el.kind+"/"+el.label+"/"+el.srclang+"/"+el.src+"/"+el.default+"/"+el.readyState);
 out.push("track:"+Object.prototype.toString.call(el.track)+"/"+(el.track instanceof TextTrack)+"/"+(el.track===document.getElementById("v").textTracks[0]));
 out.push("consts:"+[HTMLTrackElement.NONE,HTMLTrackElement.LOADING,HTMLTrackElement.LOADED,HTMLTrackElement.ERROR,el.LOADED].join("/"));
 out.push("kindSet:"+(el.kind="captions",el.kind+"/"+el.getAttribute("kind"))+"/"+(el.kind="banana",el.kind));
 out.push("srcSet:"+(el.src="other.vtt",el.src));
 var lone=document.createElement("track");
 out.push("lone:"+lone.kind+"/"+lone.readyState+"/"+Object.prototype.toString.call(lone.track)+"/"+lone.track.kind+"/"+lone.track.mode);
 out.push("illegal:"+t(function(){return new HTMLTrackElement();}));
 out.push("keys:"+Object.getOwnPropertyNames(HTMLTrackElement.prototype).sort().join(","));
 return out.join(";");
"##,
    ),
    (
        "media-session",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var ms=navigator.mediaSession;
 var out=[];
 out.push("session:"+Object.prototype.toString.call(ms)+"/"+(ms instanceof MediaSession)+"/"+(navigator.mediaSession===ms)+"/"+ms.metadata+"/"+ms.playbackState);
 out.push("illegal:"+t(function(){return new MediaSession();}));
 var md=new MediaMetadata({title:"Song",artist:"Singer",album:"Record",artwork:[{src:"a.png",sizes:"96x96",type:"image/png"}]});
 out.push("metadata:"+Object.prototype.toString.call(md)+"/"+(md instanceof MediaMetadata)+"/"+md.title+"/"+md.artist+"/"+md.album+"/"+md.artwork.length+"/"+md.artwork[0].src+"/"+md.artwork[0].sizes+"/"+md.artwork[0].type+"/"+Object.isFrozen(md.artwork)+"/"+Object.isFrozen(md.artwork[0]));
 out.push("empty:"+new MediaMetadata().title+"/"+new MediaMetadata().artwork.length);
 out.push("artBad:"+t(function(){return new MediaMetadata({artwork:[{sizes:"1x1"}]});}));
 ms.metadata=md;
 out.push("set:"+(ms.metadata===md)+"/"+(ms.metadata=null,ms.metadata));
 out.push("state:"+(ms.playbackState="playing",ms.playbackState)+"/"+t(function(){ms.playbackState="banana";})+"/"+ms.playbackState);
 out.push("handler:"+t(function(){ms.setActionHandler("play",function(){});return "ok";})+"|"+t(function(){ms.setActionHandler("banana",function(){});})+"|"+t(function(){ms.setActionHandler("pause",42);})+"|"+t(function(){ms.setActionHandler("pause",null);return "cleared";}));
 out.push("position:"+t(function(){ms.setPositionState({duration:10,playbackRate:1,position:5});return "ok";})+"|"+t(function(){ms.setPositionState({duration:-1});})+"|"+t(function(){ms.setPositionState({duration:10,position:11});})+"|"+t(function(){ms.setPositionState();return "cleared";}));
 out.push("brand:"+t(function(){return Object.getOwnPropertyDescriptor(MediaSession.prototype,"metadata").get.call({});})+"|"+t(function(){return MediaSession.prototype.setActionHandler.call({},"play",null);}));
 out.push("keys:"+Object.getOwnPropertyNames(MediaSession.prototype).sort().join(",")+"|"+Object.getOwnPropertyNames(MediaMetadata.prototype).sort().join(","));
 out.push("subclass:"+t(function(){class S extends MediaMetadata{};var s=new S({title:"x"});return (s instanceof MediaMetadata)+"/"+s.title;}));
 return out.join(";");
"##,
    ),
    (
        "media-stream",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 var stream=new MediaStream();
 out.push("empty:"+Object.prototype.toString.call(stream)+"/"+(stream instanceof MediaStream)+"/"+(stream instanceof EventTarget)+"/"+typeof stream.id+"/"+(stream.id.length>0)+"/"+stream.active+"/"+stream.getTracks().length+"/"+stream.getAudioTracks().length+"/"+stream.getVideoTracks().length+"/"+stream.getTrackById("nope"));
 var clone=stream.clone();
 out.push("clone:"+(clone instanceof MediaStream)+"/"+(clone.id!==stream.id)+"/"+clone.getTracks().length);
 out.push("ctorBad:"+t(function(){return new MediaStream([{}]);})+"|"+t(function(){return MediaStream();}));
 out.push("trackIllegal:"+t(function(){return new MediaStreamTrack();}));
 out.push("trackKeys:"+Object.getOwnPropertyNames(MediaStreamTrack.prototype).sort().join(","));
 out.push("streamKeys:"+Object.getOwnPropertyNames(MediaStream.prototype).sort().join(","));
 out.push("brand:"+t(function(){return Object.getOwnPropertyDescriptor(MediaStream.prototype,"active").get.call({});})+"|"+t(function(){return MediaStream.prototype.getTracks.call({});}));
 out.push("event:"+t(function(){return new MediaStreamTrackEvent("addtrack",{track:null});})+"|"+t(function(){return new MediaStreamTrackEvent("addtrack");}));
 var v=document.createElement("video");
 v.srcObject=stream;
 out.push("srcObject:"+(v.srcObject===stream)+"/"+v.networkState+"/"+JSON.stringify(v.currentSrc));
 v.srcObject=null;
 out.push("srcObjectNull:"+v.srcObject);
 out.push("srcObjectBad:"+t(function(){v.srcObject={};})+"|"+t(function(){v.srcObject="x";}));
 return out.join(";");
"##,
    ),
    (
        "mse-shape",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("supported:"+MediaSource.isTypeSupported('video/mp4; codecs="avc1.42E01E"')+"/"+MediaSource.isTypeSupported('video/webm; codecs="vp9"')+"/"+MediaSource.isTypeSupported("")+"/"+MediaSource.isTypeSupported.length);
 var ms=new MediaSource();
 out.push("ms:"+Object.prototype.toString.call(ms)+"/"+(ms instanceof MediaSource)+"/"+(ms instanceof EventTarget)+"/"+ms.readyState+"/"+ms.duration+"/"+ms.sourceBuffers.length+"/"+ms.activeSourceBuffers.length+"/"+Object.prototype.toString.call(ms.sourceBuffers)+"/"+(ms.sourceBuffers instanceof SourceBufferList)+"/"+(ms.sourceBuffers===ms.sourceBuffers));
 out.push("keys:"+Object.getOwnPropertyNames(MediaSource.prototype).sort().join(",")+"|"+Object.getOwnPropertyNames(SourceBuffer.prototype).sort().join(",")+"|"+Object.getOwnPropertyNames(SourceBufferList.prototype).sort().join(","));
 out.push("chains:"+(Object.getPrototypeOf(MediaSource.prototype)===EventTarget.prototype)+"/"+(Object.getPrototypeOf(SourceBuffer.prototype)===EventTarget.prototype)+"/"+(Object.getPrototypeOf(MediaSource)===EventTarget));
 out.push("illegal:"+t(function(){return new SourceBuffer();})+"|"+t(function(){return new SourceBufferList();})+"|"+t(function(){return MediaSource();}));
 out.push("brand:"+t(function(){return MediaSource.prototype.addSourceBuffer.call({},'video/mp4');})+"|"+t(function(){return Object.getOwnPropertyDescriptor(SourceBuffer.prototype,"updating").get.call({});})+"|"+t(function(){return Object.getOwnPropertyDescriptor(MediaSource.prototype,"readyState").get.call({});}));
 out.push("closed:"+t(function(){return ms.addSourceBuffer('video/mp4; codecs="avc1.42E01E"');})+"|"+t(function(){ms.endOfStream();})+"|"+t(function(){ms.duration=10;})+"|"+t(function(){ms.duration=NaN;}));
 out.push("handlers:"+ms.onsourceopen+"/"+ms.onsourceended+"/"+ms.onsourceclose+"/"+ms.sourceBuffers.onaddsourcebuffer);
 var v=document.createElement("video");
 v.srcObject=ms;
 out.push("attach:"+v.networkState+"/"+JSON.stringify(v.currentSrc)+"/"+(v.srcObject===ms)+"/"+ms.readyState);
 return out.join(";");
"##,
    ),
    (
        "shadow-slot",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var host=document.getElementById("a");
 var out=[];
 out.push("before:"+host.shadowRoot);
 var root=host.attachShadow({mode:"open",delegatesFocus:true});
 out.push("root:"+Object.prototype.toString.call(root)+"/"+(root instanceof ShadowRoot)+"/"+(root instanceof DocumentFragment)+"/"+(root instanceof Node)+"/"+root.mode+"/"+root.delegatesFocus+"/"+root.clonable+"/"+root.serializable+"/"+root.slotAssignment+"/"+(root.host===host)+"/"+(host.shadowRoot===root)+"/"+root.activeElement);
 root.innerHTML='<slot name="x"></slot><slot></slot><p id="in">shadow</p>';
 out.push("inner:"+root.innerHTML+"/"+root.getElementById("in").textContent+"/"+root.getElementById("nope"));
 out.push("styleSheets:"+Object.prototype.toString.call(root.styleSheets)+"/"+root.styleSheets.length+"/"+root.adoptedStyleSheets.length);
 out.push("selection:"+typeof root.getSelection+"/"+typeof root.elementFromPoint+"/"+typeof root.elementsFromPoint);
 var slot=root.querySelector("slot");
 out.push("slot:"+Object.prototype.toString.call(slot)+"/"+(slot instanceof HTMLSlotElement)+"/"+(slot instanceof HTMLElement)+"/"+slot.name);
 out.push("assigned:"+slot.assignedNodes().map(function(n){return n.nodeName+":"+(n.textContent||"");}).join(",")+"/"+slot.assignedElements().length+"/"+root.querySelectorAll("slot")[1].assignedNodes().map(function(n){return n.nodeName;}).join(","));
 out.push("flatten:"+slot.assignedNodes({flatten:true}).length+"/"+slot.assignedElements({flatten:true}).length);
 out.push("double:"+t(function(){return host.attachShadow({mode:"open"});}));
 out.push("badHost:"+t(function(){return document.createElement("input").attachShadow({mode:"open"});}));
 out.push("badMode:"+t(function(){return document.createElement("div").attachShadow({mode:"banana"});})+"|"+t(function(){return document.createElement("div").attachShadow();})+"|"+t(function(){return document.createElement("div").attachShadow({});}));
 out.push("brand:"+t(function(){return Element.prototype.attachShadow.call({},{mode:"open"});})+"|"+t(function(){return Object.getOwnPropertyDescriptor(ShadowRoot.prototype,"host").get.call({});})+"|"+t(function(){return HTMLSlotElement.prototype.assignedNodes.call({});}));
 out.push("illegal:"+t(function(){return new ShadowRoot();})+"|"+t(function(){return new HTMLSlotElement();}));
 out.push("keys:"+Object.getOwnPropertyNames(ShadowRoot.prototype).sort().join(",")+"|"+Object.getOwnPropertyNames(HTMLSlotElement.prototype).sort().join(","));
 var closed=document.createElement("div");
 var closedRoot=closed.attachShadow({mode:"closed"});
 out.push("closed:"+closed.shadowRoot+"/"+closedRoot.mode+"/"+(closedRoot.host===closed));
 var manual=document.createElement("div");
 manual.innerHTML="<span>one</span><span>two</span>";
 var mroot=manual.attachShadow({mode:"open",slotAssignment:"manual"});
 mroot.innerHTML="<slot></slot>";
 var mslot=mroot.querySelector("slot");
 out.push("manual:"+mroot.slotAssignment+"/"+mslot.assignedNodes().length);
 mslot.assign(manual.children[1]);
 out.push("assignedManual:"+mslot.assignedNodes().map(function(n){return n.textContent;}).join(",")+"|"+t(function(){mslot.assign({});}));
 return out.join(";");
"##,
    ),
    (
        "custom-elements",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 var reg=customElements;
 out.push("registry:"+Object.prototype.toString.call(reg)+"/"+(reg instanceof CustomElementRegistry)+"/"+Object.getOwnPropertyNames(CustomElementRegistry.prototype).sort().join(","));
 out.push("lengths:"+reg.define.length+"/"+reg.get.length+"/"+reg.getName.length+"/"+reg.whenDefined.length+"/"+reg.upgrade.length);
 out.push("illegal:"+t(function(){return new CustomElementRegistry();}));
 out.push("brand:"+t(function(){return CustomElementRegistry.prototype.define.call({},"x-a",class extends HTMLElement{});})+"|"+t(function(){return CustomElementRegistry.prototype.get.call({},"x-a");}));
 var log=[];
 class XOne extends HTMLElement{
  static get observedAttributes(){return ["data-x"];}
  constructor(){super();log.push("ctor");}
  connectedCallback(){log.push("connected");}
  attributeChangedCallback(n,o,v){log.push("attr:"+n+":"+o+":"+v);}
 }
 var el=document.createElement("x-one");
 el.setAttribute("data-x","1");
 document.body.appendChild(el);
 out.push("pre:"+log.join(",")+"/"+(el instanceof XOne));
 reg.define("x-one",XOne);
 out.push("define:"+log.join(",")+"/"+(document.querySelector("x-one") instanceof XOne)+"/"+(reg.get("x-one")===XOne)+"/"+reg.getName(XOne)+"/"+reg.getName(class extends HTMLElement{}));
 el.setAttribute("data-x","2");
 out.push("live:"+log.join(","));
 out.push("dup:"+t(function(){reg.define("x-one",class extends HTMLElement{});})+"|"+t(function(){reg.define("x-two",XOne);}));
 out.push("bad:"+t(function(){reg.define("foo",class extends HTMLElement{});})+"|"+t(function(){reg.define("font-face",class extends HTMLElement{});})+"|"+t(function(){reg.define("x-three",function(){});return "plain-fn";})+"|"+t(function(){reg.define("x-four",()=>{});})+"|"+t(function(){reg.define("x-five",class extends HTMLElement{},{extends:"div"});}));
 out.push("observedBad:"+t(function(){class B extends HTMLElement{static get observedAttributes(){return 42;}};reg.define("x-bad-obs",B);}));
 var direct=new XOne();
 out.push("direct:"+direct.tagName+"/"+(direct instanceof XOne)+"/"+(document.createElement("x-one") instanceof XOne));
 out.push("upgrade:"+t(function(){reg.upgrade(document.body);return "ok";})+"|"+t(function(){reg.upgrade({});}));
 return out.join(";");
"##,
    ),
    (
        "screen-orientation",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("screen:"+Object.prototype.toString.call(screen)+"/"+(screen instanceof Screen)+"/"+screen.width+"x"+screen.height+"/"+screen.availWidth+"x"+screen.availHeight+"/"+screen.colorDepth+"/"+screen.pixelDepth+"/"+screen.availLeft+"/"+screen.availTop+"/"+screen.isExtended);
 out.push("keys:"+Object.getOwnPropertyNames(Screen.prototype).sort().join(","));
 var o=screen.orientation;
 out.push("orient:"+Object.prototype.toString.call(o)+"/"+(o instanceof ScreenOrientation)+"/"+(o instanceof EventTarget)+"/"+o.type+"/"+o.angle+"/"+(screen.orientation===o)+"/"+o.onchange+"/"+typeof o.lock+"/"+typeof o.unlock+"/"+typeof o.addEventListener);
 out.push("orientKeys:"+Object.getOwnPropertyNames(ScreenOrientation.prototype).sort().join(","));
 out.push("illegal:"+t(function(){return new Screen();})+"|"+t(function(){return new ScreenOrientation();}));
 out.push("brand:"+t(function(){return Object.getOwnPropertyDescriptor(Screen.prototype,"width").get.call({});})+"|"+t(function(){return Object.getOwnPropertyDescriptor(ScreenOrientation.prototype,"type").get.call({});})+"|"+t(function(){return ScreenOrientation.prototype.unlock.call({});}));
 out.push("lockBad:"+t(function(){return o.lock("banana");}));
 return out.join(";");
"##,
    ),
    (
        "element-internals",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 class XForm extends HTMLElement{
  static get formAssociated(){return true;}
  constructor(){super();this.internals=this.attachInternals();}
 }
 customElements.define("x-form",XForm);
 var el=new XForm();
 var internals=el.internals;
 out.push("internals:"+Object.prototype.toString.call(internals)+"/"+(internals instanceof ElementInternals)+"/"+internals.form+"/"+internals.shadowRoot+"/"+Object.prototype.toString.call(internals.labels)+"/"+internals.labels.length);
 out.push("states:"+Object.prototype.toString.call(internals.states)+"/"+(internals.states instanceof CustomStateSet)+"/"+internals.states.size);
 internals.states.add("--ready");
 out.push("stateAdd:"+internals.states.has("--ready")+"/"+internals.states.size+"/"+Array.from(internals.states).join(","));
 out.push("stateBad:"+t(function(){internals.states.add("ready");})+"|"+t(function(){internals.states.add("--");}));
 out.push("stateDelete:"+internals.states.delete("--ready")+"/"+internals.states.has("--ready")+"/"+internals.states.size);
 out.push("formValue:"+t(function(){internals.setFormValue("hello");return "ok";})+"|"+t(function(){internals.setFormValue(null);return "null-ok";}));
 out.push("validity:"+Object.prototype.toString.call(internals.validity)+"/"+(internals.validity instanceof ValidityState)+"/"+internals.validity.valid+"/"+internals.validationMessage+"/"+internals.willValidate+"/"+internals.checkValidity());
 internals.setValidity({valueMissing:true},"Required");
 out.push("invalid:"+internals.validity.valid+"/"+internals.validity.valueMissing+"/"+internals.validationMessage+"/"+internals.checkValidity());
 internals.setValidity({});
 out.push("validAgain:"+internals.validity.valid+"/"+internals.checkValidity());
 out.push("second:"+t(function(){return el.attachInternals();}));
 class XPlain extends HTMLElement{
  constructor(){super();this.internals=this.attachInternals();}
 }
 customElements.define("x-plain",XPlain);
 var plain=new XPlain();
 out.push("plain:"+Object.prototype.toString.call(plain.internals)+"|"+t(function(){plain.internals.setFormValue("x");})+"|"+t(function(){plain.internals.setValidity({valueMissing:true},"x");}));
 out.push("nonCustom:"+t(function(){return document.createElement("div").attachInternals();})+"|"+t(function(){return Element.prototype.attachInternals.call({});}));
 out.push("illegal:"+t(function(){return new ElementInternals();})+"|"+t(function(){return new CustomStateSet();})+"|"+t(function(){return new ValidityState();}));
 out.push("keys:"+Object.getOwnPropertyNames(ElementInternals.prototype).sort().join(",")+"|"+Object.getOwnPropertyNames(CustomStateSet.prototype).sort().join(",")+"|"+Object.getOwnPropertyNames(ValidityState.prototype).sort().join(","));
 return out.join(";");
"##,
    ),
    (
        "track-event-lists",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 var v=document.createElement("video");
 var track=v.addTextTrack("subtitles","S","en");
 var ev=new TrackEvent("addtrack",{track:track});
 out.push("event:"+Object.prototype.toString.call(ev)+"/"+(ev instanceof Event)+"/"+(ev.track===track)+"|"+t(function(){return new TrackEvent("addtrack");}));
 out.push("lists:"+Object.prototype.toString.call(v.audioTracks)+"/"+(v.audioTracks instanceof AudioTrackList)+"/"+v.audioTracks.length+"/"+v.audioTracks.getTrackById("x")+"/"+v.audioTracks.onchange+"/"+Object.prototype.toString.call(v.videoTracks)+"/"+(v.videoTracks instanceof VideoTrackList)+"/"+v.videoTracks.length);
 out.push("listKeys:"+Object.getOwnPropertyNames(AudioTrackList.prototype).sort().join(",")+"|"+Object.getOwnPropertyNames(VideoTrackList.prototype).sort().join(",")+"|"+Object.getOwnPropertyNames(TextTrackList.prototype).sort().join(","));
 out.push("trackKeys:"+Object.getOwnPropertyNames(AudioTrack.prototype).sort().join(",")+"|"+Object.getOwnPropertyNames(VideoTrack.prototype).sort().join(","));
 out.push("illegal:"+t(function(){return new AudioTrack();})+"|"+t(function(){return new VideoTrack();})+"|"+t(function(){return new AudioTrackList();})+"|"+t(function(){return new RemotePlayback();}));
 out.push("textList:"+v.textTracks.length+"/"+v.textTracks.getTrackById("x")+"/"+v.textTracks.onchange+"/"+v.textTracks.onaddtrack);
 return out.join(";");
"##,
    ),
];

#[test]
fn media_components_differential() {
    let (mut _guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, DIFF_SCRIPTS, 0);
    report("sync", DIFF_SCRIPTS.len(), &mismatches);
}

const DIFF_ASYNC_SCRIPTS: &[(&str, &str)] = &[
    (
        "play-rejections",
        r##"
 var out=[];
 var v=document.createElement("video");
 var p=v.play();
 out.push("promise:"+(p instanceof Promise));
 p.then(function(){out.push("resolved");},function(e){out.push("rejected:"+e.name+"/"+e.message);})
 .then(function(){
  var v2=document.createElement("video");
  v2.srcObject=new MediaStream();
  return v2.play().then(function(){out.push("stream-resolved");},
   function(e){out.push("stream-rejected:"+e.name+"/"+e.message);});
 }).then(function(){globalThis.__diffOut.push(out.join(";"));});
 return "started";
"##,
    ),
    (
        "pending-play-interrupt",
        r##"
 var out=[];
 var v=document.createElement("video");
 v.preload="none";v.src="x.mp4";
 out.push("idle:"+v.networkState+"/"+v.currentSrc);
 var events=[];
 ["loadstart","play","pause","error"].forEach(function(n){
  v.addEventListener(n,function(){events.push(n);});});
 var p=v.play();
 out.push("afterPlay:"+v.networkState+"/"+v.paused+"/"+events.join(","));
 p.then(function(){out.push("resolved");},
  function(e){out.push("rejected:"+e.name+"/"+e.message);})
 .then(function(){
  out.push("events:"+events.join(",")+"/"+v.paused);
  globalThis.__diffOut.push(out.join(";"));
 });
 v.pause();
 return "started";
"##,
    ),
    (
        "volume-rate-events",
        r##"
 var v=document.createElement("video");
 var events=[];
 v.addEventListener("volumechange",function(){events.push("volumechange:"+v.volume+"/"+v.muted);});
 v.addEventListener("ratechange",function(){events.push("ratechange:"+v.playbackRate);});
 v.volume=0.5;
 v.volume=0.5;
 v.muted=true;
 v.playbackRate=2;
 v.playbackRate=2;
 Promise.resolve().then(function(){
  globalThis.__diffOut.push(events.join(","));
 });
 return "started";
"##,
    ),
    (
        "addtrack-cuechange",
        r##"
 var v=document.createElement("video");
 var out=[];
 v.textTracks.addEventListener("addtrack",function(e){
  out.push("addtrack:"+Object.prototype.toString.call(e)+"/"+e.track.kind+"/"+e.track.label);
 });
 var track=v.addTextTrack("subtitles","S","en");
 track.mode="showing";
 var cue=new VTTCue(0,1,"hello");
 var cueEvents=[];
 cue.addEventListener("enter",function(){cueEvents.push("enter");});
 cue.addEventListener("exit",function(){cueEvents.push("exit");});
 track.addEventListener("cuechange",function(){cueEvents.push("cuechange:"+track.activeCues.length);});
 track.addCue(cue);
 v.currentTime=0.5;
 v.dispatchEvent(new Event("timeupdate"));
 out.push("active:"+track.activeCues.length+"/"+(track.activeCues[0]===cue));
 v.currentTime=2;
 v.dispatchEvent(new Event("timeupdate"));
 out.push("inactive:"+track.activeCues.length);
 Promise.resolve().then(function(){
  out.push("cueEvents:"+cueEvents.join(","));
  globalThis.__diffOut.push(out.join(";"));
 });
 return "started";
"##,
    ),
    (
        "when-defined",
        r##"
 var out=[];
 var p=customElements.whenDefined("x-later");
 out.push("promise:"+(p instanceof Promise));
 p.then(function(ctor){
  out.push("defined:"+(ctor===customElements.get("x-later")));
  return customElements.whenDefined("x-later");
 }).then(function(ctor){
  out.push("again:"+(ctor===customElements.get("x-later")));
  globalThis.__diffOut.push(out.join(";"));
 });
 class XLater extends HTMLElement{}
 customElements.define("x-later",XLater);
 return "started";
"##,
    ),
    (
        "orientation-remote-pip",
        r##"
 var out=[];
 var v=document.createElement("video");
 screen.orientation.lock("portrait").then(
  function(){out.push("lock-resolved");},
  function(e){out.push("lock-rejected:"+e.name+"/"+e.message);})
 .then(function(){
  return v.remote.prompt().then(
   function(){out.push("remote-resolved");},
   function(e){out.push("remote-rejected:"+e.name+"/"+e.message);});
 }).then(function(){
  return v.requestPictureInPicture().then(
   function(){out.push("pip-resolved");},
   function(e){out.push("pip-rejected:"+e.name+"/"+e.message);});
 }).then(function(){
  return v.remote.watchAvailability(function(){}).then(
   function(){out.push("watch-resolved");},
   function(e){out.push("watch-rejected:"+e.name+"/"+e.message);});
 }).then(function(){globalThis.__diffOut.push(out.join(";"));});
 return "started";
"##,
    ),
];

#[test]
fn media_components_async_differential() {
    let (mut _guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, DIFF_ASYNC_SCRIPTS, 1);
    report("async", DIFF_ASYNC_SCRIPTS.len(), &mismatches);
}

const FMP4_B64: &str = include_str!("../../pluto-media/tests/fixtures/fmp4-av.mp4.b64");

/// MSE end-to-end over the real fMP4 fixture: attach,
/// sourceopen, append init+media, loadedmetadata/
/// canplay, buffered TimeRanges, source-buffer track
/// lists, seek (seeking/seeked/timeupdate), play/pause
/// state, endOfStream. Values are rounded so the two
/// engines must agree exactly.
#[test]
fn media_components_mse_differential() {
    let script = format!(
        r##"
 var b64="{}";
 var bytes=new Uint8Array(Math.floor(b64.length*3/4));
 var offset=0;
 for(var chunk=0;chunk<b64.length;chunk+=4096){{
  var bin=atob(b64.slice(chunk,chunk+4096));
  for(var i=0;i<bin.length;i++)bytes[offset++]=bin.charCodeAt(i);
 }}
 bytes=bytes.slice(0,offset);
 function findBox(name,from){{
  for(var i=from;i+4<bytes.length;i++){{
   if(bytes[i]===name.charCodeAt(0)&&bytes[i+1]===name.charCodeAt(1)&&
      bytes[i+2]===name.charCodeAt(2)&&bytes[i+3]===name.charCodeAt(3))
    return i-4;
  }}
  return -1;
 }}
 var moof=findBox("moof",0);
 var init=bytes.slice(0,moof),media=bytes.slice(moof);
 var v=document.createElement("video");
 var out=[];
 var events=[];
 ["loadstart","loadedmetadata","durationchange","canplay","seeking","seeked","timeupdate","play","playing","pause"].forEach(function(n){{
  v.addEventListener(n,function(){{events.push(n);}});}});
 var ms=new MediaSource();
 ms.addEventListener("sourceopen",function(){{
  out.push("sourceopen:"+ms.readyState+"/"+v.networkState);
  var sb=ms.addSourceBuffer('video/mp4; codecs="avc1.640028,mp4a.40.2"');
  out.push("sb:"+Object.prototype.toString.call(sb)+"/"+(sb instanceof SourceBuffer)+"/"+sb.mode+"/"+sb.updating+"/"+ms.sourceBuffers.length+"/"+(ms.sourceBuffers[0]===sb));
  sb.addEventListener("updateend",function onInit(){{
   sb.removeEventListener("updateend",onInit);
   out.push("initAppended:"+sb.updating+"/"+v.readyState+"/"+v.duration);
   sb.appendBuffer(media);
   sb.addEventListener("updateend",function onMedia(){{
    sb.removeEventListener("updateend",onMedia);
    out.push("mediaAppended:"+v.readyState+"/"+Math.round(v.duration*1000)+"/"+v.videoWidth+"x"+v.videoHeight);
    out.push("sbTracks:"+Object.prototype.toString.call(sb.audioTracks)+"/"+sb.audioTracks.length+"/"+Object.prototype.toString.call(sb.videoTracks)+"/"+sb.videoTracks.length+"/"+Object.prototype.toString.call(sb.textTracks)+"/"+sb.textTracks.length);
    if(sb.audioTracks.length)out.push("audioTrack:"+sb.audioTracks[0].kind+"/"+sb.audioTracks[0].enabled+"/"+sb.audioTracks[0].label+"/"+sb.audioTracks[0].language);
    if(sb.videoTracks.length)out.push("videoTrack:"+sb.videoTracks[0].kind+"/"+sb.videoTracks[0].selected+"/"+sb.videoTracks[0].label);
    out.push("elTracks:"+v.audioTracks.length+"/"+v.videoTracks.length+"/"+(v.audioTracks.length?Object.prototype.toString.call(v.audioTracks[0]):"-"));
    out.push("buffered:"+v.buffered.length+"/"+Math.round(v.buffered.start(0)*1000)+"/"+Math.round(v.buffered.end(0)*1000)+"/"+Object.prototype.toString.call(v.buffered));
    out.push("seekable:"+v.seekable.length+"/"+Math.round(v.seekable.end(0)*1000));
    out.push("sbBuffered:"+sb.buffered.length+"/"+Math.round(sb.buffered.end(0)*1000));
    v.currentTime=0.5;
    out.push("seek:"+v.currentTime+"/"+v.seeking);
    setTimeout(function(){{
     out.push("seeked:"+Math.round(v.currentTime*1000)+"/"+v.seeking+"/"+events.join(","));
     var p=v.play();
     p.then(function(){{
      out.push("playResolved:"+v.paused+"/"+events.join(","));
      v.pause();
      out.push("paused:"+v.paused+"/"+v.played.length+"/"+(v.played.length?(v.played.end(0)>=v.played.start(0)):"-"));
      ms.endOfStream();
      out.push("ended:"+ms.readyState+"/"+Math.round(v.duration*1000));
      globalThis.__diffOut.push(out.join(";"));
     }},function(e){{out.push("playRejected:"+e.name);globalThis.__diffOut.push(out.join(";"));}});
    }},50);
   }});
  }});
  sb.appendBuffer(init);
 }});
 v.srcObject=ms;
 out.push("attached:"+v.networkState+"/"+ms.readyState);
 return "started";
"##,
        FMP4_B64
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
    );
    let (mut _guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, &[("mse-fixture", script.as_str())], 1);
    report("mse", 1, &mismatches);
}

#[test]
fn media_components_reset_restores_shape() {
    let (mut _guard, mut realm) = realm();
    tok_setup(&mut realm);
    let script = "typeof TimeRanges + '/' + \
        typeof VTTCue + '/' + \
        typeof MediaSession + '/' + \
        (navigator.mediaSession instanceof MediaSession) \
        + '/' + (screen instanceof Screen) + '/' + \
        (document.getElementById('v') instanceof \
            HTMLVideoElement) + '/' + \
        document.getElementById('v').textTracks.length";
    let before = realm
        .eval_expr(script)
        .unwrap_or_else(|e| JsValue::String(format!("{e}")));
    let _ = realm.reset();
    tok_setup(&mut realm);
    let after = realm
        .eval_expr(script)
        .unwrap_or_else(|e| JsValue::String(format!("{e}")));
    tok_teardown(&mut realm);
    assert_eq!(format!("{before:?}"), format!("{after:?}"));
    assert!(format!("{after:?}").contains("function/function/function/true/true/true/1"));
}
