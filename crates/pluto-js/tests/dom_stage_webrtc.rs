//! WebRTC round R13 differential tests (Erin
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
    realm.reset_webrtc();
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
        eprintln!("webrtc {label}: {total}/{total} identical");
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
 var names=["RTCPeerConnection","RTCSessionDescription","RTCIceCandidate","RTCDataChannel","RTCDataChannelEvent","RTCRtpSender","RTCRtpReceiver","RTCRtpTransceiver","RTCStatsReport","RTCCertificate","RTCError","RTCErrorEvent","RTCDTMFSender","RTCDTMFToneChangeEvent","RTCIceTransport","RTCDtlsTransport","RTCSctpTransport","RTCPeerConnectionIceEvent","RTCPeerConnectionIceErrorEvent","RTCTrackEvent","OverconstrainedError"];
 var out=[];
 for(var i=0;i<names.length;i++){var c=globalThis[names[i]];
  out.push(names[i]+":"+typeof c+"/"+(c&&c.name)+"/"+(c&&c.length));}
 out.push("absent:"+(typeof RTCRtpScriptTransform)+"/"+(typeof webkitRTCPeerConnection)+"/"+(typeof mozRTCPeerConnection));
 var gd=Object.getOwnPropertyDescriptor(globalThis,"RTCPeerConnection");
 out.push("globalDesc:"+gd.enumerable+"/"+gd.writable+"/"+gd.configurable);
 out.push("genCert:"+typeof RTCPeerConnection.generateCertificate+"/"+RTCPeerConnection.generateCertificate.length);
 return out.join(";");
"##,
    ),
    (
        "pc-shape-config",
        r##"
 function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("proto:"+keys(RTCPeerConnection.prototype));
 out.push("chain:"+(Object.getPrototypeOf(RTCPeerConnection.prototype)===EventTarget.prototype)+"/"+(Object.getPrototypeOf(RTCPeerConnection)===EventTarget));
 var pc=new RTCPeerConnection();
 out.push("defaults:"+[pc.signalingState,pc.iceGatheringState,pc.iceConnectionState,pc.connectionState,pc.localDescription,pc.currentLocalDescription,pc.pendingLocalDescription,pc.remoteDescription,pc.currentRemoteDescription,pc.pendingRemoteDescription,pc.canTrickleIceCandidates,pc.sctp,pc.idpLoginUrl,pc.idpErrorInfo,pc.onicecandidate,pc.ontrack,pc instanceof RTCPeerConnection,pc instanceof EventTarget,Object.prototype.toString.call(pc)].join("/"));
 out.push("config:"+JSON.stringify(pc.getConfiguration()));
 out.push("senders:"+pc.getSenders().length+"/"+pc.getReceivers().length+"/"+pc.getTransceivers().length);
 var pc2=new RTCPeerConnection({iceServers:[{urls:"stun:stun.example.com:3478"},{urls:["turn:turn.example.com"],username:"u",credential:"p"}],iceTransportPolicy:"relay",bundlePolicy:"max-bundle",iceCandidatePoolSize:4});
 out.push("config2:"+JSON.stringify(pc2.getConfiguration()));
 out.push("validate:"+t(function(){return new RTCPeerConnection({iceServers:[{}]});})+"|"+t(function(){return new RTCPeerConnection({iceServers:[{urls:"http://x"}]});})+"|"+t(function(){return new RTCPeerConnection({iceServers:[{urls:"turn:x"}]});})+"|"+t(function(){return new RTCPeerConnection({iceTransportPolicy:"none"});})+"|"+t(function(){return new RTCPeerConnection({bundlePolicy:"all"});})+"|"+t(function(){return new RTCPeerConnection({certificates:[{}]});})+"|"+t(function(){return RTCPeerConnection();}));
 out.push("setConfig:"+t(function(){pc.setConfiguration({bundlePolicy:"max-compat"});return "ok";})+"|"+t(function(){pc.setConfiguration({iceTransportPolicy:"relay"});return pc.getConfiguration().iceTransportPolicy;}));
 var d=Object.getOwnPropertyDescriptor(RTCPeerConnection.prototype,"signalingState");
 out.push("desc:"+typeof d.get+"/"+typeof d.set+"/"+d.enumerable+"/"+d.configurable+"/"+d.get.name);
 var md=Object.getOwnPropertyDescriptor(RTCPeerConnection.prototype,"createOffer");
 out.push("methodDesc:"+typeof md.value+"/"+md.writable+"/"+md.enumerable+"/"+md.configurable+"/"+md.value.name+"/"+md.value.length);
 out.push("brand:"+t(function(){return RTCPeerConnection.prototype.createOffer.call({});})+"|"+t(function(){return Object.getOwnPropertyDescriptor(RTCPeerConnection.prototype,"signalingState").get.call({});})+"|"+t(function(){return Object.create(RTCPeerConnection.prototype).close();}));
 pc.close();pc2.close();
 out.push("closed:"+pc.signalingState+"/"+pc.iceConnectionState+"/"+pc.connectionState);
 return out.join(";");
"##,
    ),
    (
        "description-candidate",
        r##"
 function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("proto:"+keys(RTCSessionDescription.prototype)+"/"+keys(RTCIceCandidate.prototype));
 var desc=new RTCSessionDescription({type:"offer",sdp:"v=0\r\n"});
 out.push("desc:"+desc.type+"/"+JSON.stringify(desc.sdp)+"/"+JSON.stringify(desc.toJSON())+"/"+Object.prototype.toString.call(desc)+"/"+(desc instanceof RTCSessionDescription));
 out.push("descValidate:"+t(function(){return new RTCSessionDescription();})+"|"+t(function(){return new RTCSessionDescription({});})+"|"+t(function(){return new RTCSessionDescription({type:"bogus"});})+"|"+t(function(){return RTCSessionDescription({type:"offer"});}));
 var cand=new RTCIceCandidate({candidate:"candidate:1 1 udp 2122260223 127.0.0.1 54321 typ host generation 0 ufrag AbC1 network-id 1",sdpMid:"0",sdpMLineIndex:0});
 out.push("cand:"+[cand.foundation,cand.component,cand.protocol,cand.priority,cand.address,cand.port,cand.type,cand.relatedAddress,cand.relatedPort,cand.tcpType,cand.usernameFragment,cand.sdpMid,cand.sdpMLineIndex,Object.prototype.toString.call(cand)].join("/"));
 out.push("candJson:"+JSON.stringify(cand.toJSON()));
 var srflx=new RTCIceCandidate({candidate:"candidate:2 1 udp 1686052607 203.0.113.5 62000 typ srflx raddr 192.168.1.2 rport 54321 ufrag XyZ9"});
 out.push("srflx:"+[srflx.type,srflx.relatedAddress,srflx.relatedPort,srflx.usernameFragment,srflx.sdpMid,srflx.sdpMLineIndex].join("/"));
 var empty=new RTCIceCandidate({});
 out.push("emptyCand:"+JSON.stringify(empty.candidate)+"/"+empty.foundation+"/"+empty.address);
 out.push("candValidate:"+t(function(){return new RTCIceCandidate();})+"|"+t(function(){return RTCIceCandidate({});}));
 return out.join(";");
"##,
    ),
    (
        "channel-shape",
        r##"
 function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("proto:"+keys(RTCDataChannel.prototype));
 out.push("chain:"+(Object.getPrototypeOf(RTCDataChannel.prototype)===EventTarget.prototype)+"/"+(Object.getPrototypeOf(RTCDataChannel)===EventTarget));
 var pc=new RTCPeerConnection();
 var ch=pc.createDataChannel("chat");
 out.push("channel:"+[ch.label,ch.ordered,ch.maxPacketLifeTime,ch.maxRetransmits,ch.protocol,ch.negotiated,ch.id,ch.readyState,ch.bufferedAmount,ch.bufferedAmountLowThreshold,ch.binaryType,ch.onopen,ch.onmessage,Object.prototype.toString.call(ch),ch instanceof RTCDataChannel,ch instanceof EventTarget].join("/"));
 out.push("sctp:"+(pc.sctp instanceof RTCSctpTransport)+"/"+pc.sctp.state+"/"+pc.sctp.maxMessageSize+"/"+pc.sctp.maxChannels+"/"+(pc.sctp.transport instanceof RTCDtlsTransport)+"/"+(pc.sctp.transport.iceTransport instanceof RTCIceTransport));
 var ch2=pc.createDataChannel("game",{ordered:false,maxRetransmits:3,protocol:"v1",negotiated:true,id:42});
 out.push("channel2:"+[ch2.ordered,ch2.maxRetransmits,ch2.protocol,ch2.negotiated,ch2.id].join("/"));
 ch.binaryType="arraybuffer";ch.bufferedAmountLowThreshold=128;
 out.push("setters:"+ch.binaryType+"/"+ch.bufferedAmountLowThreshold+"|"+t(function(){ch.binaryType="text";}));
 out.push("validate:"+t(function(){return pc.createDataChannel();})+"|"+t(function(){return pc.createDataChannel("x",{maxPacketLifeTime:1,maxRetransmits:1});})+"|"+t(function(){return pc.createDataChannel("x",{negotiated:true,id:70000});})+"|"+t(function(){return pc.createDataChannel("y",{negotiated:true,id:42});})+"|"+t(function(){ch.send("early");})+"|"+t(function(){return new RTCDataChannel();}));
 ch.close();
 out.push("closing:"+ch.readyState);
 pc.close();
 out.push("validateClosed:"+t(function(){return pc.createDataChannel("z");}));
 return out.join(";");
"##,
    ),
    (
        "transceiver-shape",
        r##"
 function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("proto:"+keys(RTCRtpTransceiver.prototype)+"/"+keys(RTCRtpSender.prototype)+"/"+keys(RTCRtpReceiver.prototype));
 var pc=new RTCPeerConnection();
 var tr=pc.addTransceiver("audio");
 out.push("tr:"+[tr.mid,tr.direction,tr.currentDirection,tr.stopped,tr.sender.track,tr.receiver.track.kind,tr.receiver.track.muted,tr.receiver.track.readyState,Object.prototype.toString.call(tr),tr instanceof RTCRtpTransceiver].join("/"));
 out.push("sender:"+[Object.prototype.toString.call(tr.sender),tr.sender.transport instanceof RTCDtlsTransport,tr.sender.rtcpTransport,tr.sender.dtmf instanceof RTCDTMFSender,tr.sender.dtmf.canInsertDTMF,JSON.stringify(tr.sender.dtmf.toneBuffer)].join("/"));
 out.push("receiver:"+[Object.prototype.toString.call(tr.receiver),tr.receiver.transport===tr.sender.transport,tr.receiver.jitterBufferTarget,tr.receiver.getContributingSources().length,tr.receiver.getSynchronizationSources().length].join("/"));
 var params=tr.sender.getParameters();
 out.push("sendParams:"+[params.transactionId.length>0,params.encodings.length,params.encodings[0].active,params.headerExtensions.length,params.rtcp.reducedSize,params.codecs.map(function(c){return c.mimeType;}).join("+")].join("/"));
 var rparams=tr.receiver.getParameters();
 out.push("recvParams:"+rparams.codecs.map(function(c){return c.mimeType;}).join("+"));
 var vtr=pc.addTransceiver("video",{direction:"sendonly"});
 out.push("vtr:"+vtr.direction+"/"+(vtr.sender.dtmf)+"/"+vtr.receiver.getParameters().codecs.map(function(c){return c.mimeType;}).join("+"));
 out.push("lists:"+pc.getSenders().length+"/"+pc.getReceivers().length+"/"+pc.getTransceivers().length+"/"+(pc.getTransceivers()[0]===tr));
 tr.direction="recvonly";
 out.push("direction:"+tr.direction+"|"+t(function(){tr.direction="sideways";})+"|"+t(function(){tr.direction="stopped";}));
 out.push("codecs:"+t(function(){tr.setCodecPreferences([{mimeType:"audio/opus",clockRate:48000}]);return "ok";})+"|"+t(function(){tr.setCodecPreferences([{mimeType:"audio/unknown"}]);})+"|"+t(function(){tr.setCodecPreferences(null);return "null-ok";}));
 tr.receiver.jitterBufferTarget=200;
 out.push("jitter:"+tr.receiver.jitterBufferTarget+"|"+t(function(){tr.receiver.jitterBufferTarget=9999;}));
 out.push("dtmf:"+t(function(){tr.sender.dtmf.insertDTMF("123");})+"|"+t(function(){tr.sender.dtmf.insertDTMF("12Z");})+"|"+t(function(){tr.sender.dtmf.insertDTMF("1",10);}));
 out.push("validate:"+t(function(){return pc.addTransceiver("text");})+"|"+t(function(){return pc.addTransceiver({});})+"|"+t(function(){return pc.addTrack({});})+"|"+t(function(){return pc.removeTrack({});})+"|"+t(function(){return new RTCRtpSender();})+"|"+t(function(){return new RTCRtpTransceiver();}));
 tr.stop();
 out.push("stopped:"+tr.stopped+"/"+tr.direction+"|"+t(function(){tr.direction="sendrecv";}));
 pc.close();
 return out.join(";");
"##,
    ),
    (
        "error-cert-stats-shape",
        r##"
 function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("proto:"+keys(RTCError.prototype)+"/"+keys(RTCCertificate.prototype)+"/"+keys(RTCStatsReport.prototype)+"/"+keys(OverconstrainedError.prototype));
 out.push("chains:"+(Object.getPrototypeOf(RTCError.prototype)===DOMException.prototype)+"/"+(Object.getPrototypeOf(RTCError)===DOMException)+"/"+(Object.getPrototypeOf(OverconstrainedError.prototype)===DOMException.prototype));
 var err=new RTCError({errorDetail:"dtls-failure",receivedAlert:40},"boom");
 out.push("rtcError:"+[err.errorDetail,err.receivedAlert,err.sentAlert,err.sdpLineNumber,err.httpRequestStatusCode,err.name,err.message,err instanceof RTCError,err instanceof DOMException,Object.prototype.toString.call(err)].join("/"));
 out.push("validate:"+t(function(){return new RTCError();})+"|"+t(function(){return new RTCError({});})+"|"+t(function(){return new RTCError({errorDetail:"nope"});})+"|"+t(function(){return new RTCCertificate();})+"|"+t(function(){return new RTCStatsReport();})+"|"+t(function(){return new OverconstrainedError();})+"|"+t(function(){return new RTCIceTransport();})+"|"+t(function(){return new RTCDtlsTransport();})+"|"+t(function(){return new RTCSctpTransport();})+"|"+t(function(){return new RTCDTMFSender();}));
 return out.join(";");
"##,
    ),
    (
        "event-ctors",
        r##"
 function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 var pc=new RTCPeerConnection();
 var ch=pc.createDataChannel("x");
 var ev=new RTCDataChannelEvent("datachannel",{channel:ch});
 out.push("dcEvent:"+[ev.type,ev.channel===ch,ev instanceof RTCDataChannelEvent,ev instanceof Event,Object.prototype.toString.call(ev)].join("/"));
 var tr=pc.addTransceiver("audio");
 var tev=new RTCTrackEvent("track",{receiver:tr.receiver,track:tr.receiver.track,streams:[],transceiver:tr});
 out.push("trackEvent:"+[tev.receiver===tr.receiver,tev.track===tr.receiver.track,tev.streams.length,tev.transceiver===tr,tev instanceof RTCTrackEvent].join("/"));
 var cand=new RTCIceCandidate({candidate:"candidate:1 1 udp 1 127.0.0.1 9 typ host ufrag Ab1"});
 var iev=new RTCPeerConnectionIceEvent("icecandidate",{candidate:cand,url:"stun:x"});
 out.push("iceEvent:"+[iev.candidate===cand,iev.url,iev instanceof RTCPeerConnectionIceEvent].join("/"));
 var eev=new RTCPeerConnectionIceErrorEvent("icecandidateerror",{address:"127.0.0.1",port:9,url:"stun:x",errorCode:701,errorText:"nope"});
 out.push("iceErrorEvent:"+[eev.address,eev.port,eev.url,eev.errorCode,eev.errorText].join("/"));
 var rev=new RTCErrorEvent("error",{error:new RTCError({errorDetail:"sctp-failure"})});
 out.push("errorEvent:"+rev.error.errorDetail+"/"+(rev instanceof RTCErrorEvent));
 var tone=new RTCDTMFToneChangeEvent("tonechange",{tone:"5"});
 out.push("toneEvent:"+tone.tone+"/"+(tone instanceof RTCDTMFToneChangeEvent));
 out.push("proto:"+keys(RTCDataChannelEvent.prototype)+"/"+keys(RTCTrackEvent.prototype)+"/"+keys(RTCPeerConnectionIceEvent.prototype));
 out.push("validate:"+t(function(){return new RTCDataChannelEvent("datachannel",{});})+"|"+t(function(){return new RTCTrackEvent("track",{});})+"|"+t(function(){return new RTCPeerConnectionIceEvent("icecandidate",{candidate:{}});})+"|"+t(function(){return new RTCErrorEvent("error",{});})+"|"+t(function(){return new RTCDataChannelEvent();}));
 pc.close();
 return out.join(";");
"##,
    ),
    (
        "track-stream-depth",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 var pc=new RTCPeerConnection();
 var tr=pc.addTransceiver("video");
 var track=tr.receiver.track;
 out.push("track:"+[track.kind,track.id.length>0,track.label,track.muted,track.readyState,track.enabled,track.contentHint,Object.prototype.toString.call(track),track instanceof MediaStreamTrack,track instanceof EventTarget].join("/"));
 out.push("settings:"+JSON.stringify(track.getSettings())+"/"+JSON.stringify(track.getCapabilities())+"/"+JSON.stringify(track.getConstraints()));
 track.contentHint="motion";track.enabled=false;
 out.push("setters:"+track.contentHint+"/"+track.enabled+"|"+t(function(){track.contentHint="bogus";}));
 var clone=track.clone();
 out.push("clone:"+[clone.kind,clone.id!==track.id,clone.contentHint,clone.enabled,clone.readyState,clone instanceof MediaStreamTrack].join("/"));
 var stream=new MediaStream([track]);
 out.push("stream:"+[stream.active,stream.getTracks().length,stream.getVideoTracks().length,stream.getAudioTracks().length,stream.getTrackById(track.id)===track,stream.getTrackById("nope")].join("/"));
 var events=[];
 stream.onaddtrack=function(e){events.push("add:"+e.track.kind);};
 stream.onremovetrack=function(e){events.push("remove:"+e.track.kind);};
 stream.addTrack(clone);
 stream.addTrack(clone);
 stream.removeTrack(clone);
 out.push("streamEvents:"+events.join("+")+"/"+stream.getTracks().length);
 var streamClone=stream.clone();
 out.push("streamClone:"+[streamClone.id!==stream.id,streamClone.getTracks().length,streamClone.getTracks()[0].id!==track.id,streamClone.active].join("/"));
 clone.stop();
 out.push("stopped:"+clone.readyState);
 track.stop();
 out.push("inactive:"+stream.active+"/"+track.readyState);
 out.push("validate:"+t(function(){return new MediaStreamTrack();})+"|"+t(function(){stream.addTrack({});})+"|"+t(function(){return new MediaStream([{}]);}));
 pc.close();
 return out.join(";");
"##,
    ),
    (
        "illegal-brand-subclass",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 var illegal=["RTCDataChannel","RTCRtpSender","RTCRtpReceiver","RTCRtpTransceiver","RTCStatsReport","RTCCertificate","RTCDTMFSender","RTCIceTransport","RTCDtlsTransport","RTCSctpTransport","OverconstrainedError"];
 out.push("illegal:"+illegal.map(function(name){return t(function(){return new globalThis[name]();});}).join("|"));
 class SubPc extends RTCPeerConnection{}
 var spc=new SubPc();
 out.push("subPc:"+(spc instanceof SubPc)+"/"+(spc instanceof RTCPeerConnection)+"/"+spc.signalingState+"/"+Object.prototype.toString.call(spc));
 spc.close();
 class SubDesc extends RTCSessionDescription{}
 var sdesc=new SubDesc({type:"answer",sdp:"v=0"});
 out.push("subDesc:"+(sdesc instanceof SubDesc)+"/"+(sdesc instanceof RTCSessionDescription)+"/"+sdesc.type);
 class SubCand extends RTCIceCandidate{}
 var scand=new SubCand({candidate:"candidate:1 1 udp 1 127.0.0.1 9 typ host ufrag Ab1"});
 out.push("subCand:"+(scand instanceof SubCand)+"/"+scand.address);
 var pc=new RTCPeerConnection();
 var ch=pc.createDataChannel("x");
 class SubEv extends RTCDataChannelEvent{}
 var sev=new SubEv("datachannel",{channel:ch});
 out.push("subEvent:"+(sev instanceof SubEv)+"/"+(sev instanceof RTCDataChannelEvent)+"/"+(sev.channel===ch)+"/"+sev.type);
 class SubErr extends RTCError{}
 var serr=new SubErr({errorDetail:"sdp-syntax-error",sdpLineNumber:3});
 out.push("subErr:"+(serr instanceof SubErr)+"/"+serr.errorDetail+"/"+serr.sdpLineNumber);
 out.push("brand:"+t(function(){return RTCDataChannel.prototype.send.call({},"x");})+"|"+t(function(){return Object.getOwnPropertyDescriptor(RTCDataChannel.prototype,"label").get.call({});})+"|"+t(function(){return RTCRtpSender.prototype.getParameters.call({});})+"|"+t(function(){return RTCStatsReport.prototype.get.call({},"x");}));
 pc.close();
 return out.join(";");
"##,
    ),
];

const DIFF_ASYNC_SCRIPTS: &[(&str, &str)] = &[
    (
        "loopback-datachannel",
        r##"
 function delay(n){return new Promise(function(r){setTimeout(r,n);});}
 function until(fn){if(fn())return Promise.resolve();return delay(5).then(function(){return until(fn);});}
 var log=[];
 var a=new RTCPeerConnection(), b=new RTCPeerConnection();
 var chA=a.createDataChannel("chat");
 var chB=null;
 a.onnegotiationneeded=function(){log.push("a-negotiationneeded");};
 a.onicecandidate=function(e){log.push("a-candidate:"+(e.candidate?e.candidate.type+":"+e.candidate.address:"null"));};
 b.onicecandidate=function(e){log.push("b-candidate:"+(e.candidate?e.candidate.type:"null"));};
 b.ondatachannel=function(e){chB=e.channel;log.push("b-datachannel:"+chB.label+"/"+chB.id+"/"+chB.readyState);
   chB.onmessage=function(m){log.push("b-message:"+m.data);};
   chB.onopen=function(){log.push("b-open");chB.send("pong");};};
 chA.onopen=function(){log.push("a-open:"+chA.id);chA.send("ping");};
 chA.onmessage=function(m){log.push("a-message:"+m.data);};
 a.onconnectionstatechange=function(){log.push("a-conn:"+a.connectionState);};
 b.onconnectionstatechange=function(){log.push("b-conn:"+b.connectionState);};
 var offer;
 a.createOffer().then(function(o){offer=o;
  out.push("offer:"+o.type+"/"+(o.sdp.indexOf("m=application")>=0)+"/"+(o.sdp.indexOf("a=ice-ufrag:")>=0)+"/"+(o.sdp.indexOf("a=fingerprint:sha-256")>=0)+"/"+(o.sdp.indexOf("a=sctp-port:5000")>=0)+"/"+(o.sdp.indexOf("a=candidate:")>=0));
  return a.setLocalDescription(o);
 }).then(function(){
  out.push("a-after-sld:"+a.signalingState+"/"+a.iceGatheringState);
  return until(function(){return a.iceGatheringState==="complete";});
 }).then(function(){
  out.push("a-gathered:"+a.iceGatheringState+"/"+(a.localDescription.sdp.indexOf("a=candidate:")>=0)+"/"+(a.localDescription.sdp.indexOf("a=end-of-candidates")>=0));
  return b.setRemoteDescription(a.localDescription);
 }).then(function(){
  out.push("b-after-srd:"+b.signalingState+"/"+b.canTrickleIceCandidates);
  return b.createAnswer();
 }).then(function(answer){
  out.push("answer:"+answer.type+"/"+(answer.sdp.indexOf("a=setup:active")>=0));
  return b.setLocalDescription(answer);
 }).then(function(){
  return until(function(){return b.iceGatheringState==="complete";});
 }).then(function(){
  return a.setRemoteDescription(b.localDescription);
 }).then(function(){
  return until(function(){return a.connectionState==="connected"&&b.connectionState==="connected";});
 }).then(function(){
  return until(function(){return log.indexOf("a-message:pong")>=0;});
 }).then(function(){
  out.push("states:"+a.signalingState+"/"+a.iceConnectionState+"/"+b.iceConnectionState+"/"+chA.readyState+"/"+chB.readyState);
  out.push("log:"+log.join("+"));
  return a.getStats();
 }).then(function(stats){
  out.push("stats:"+(stats instanceof RTCStatsReport)+"/"+stats.size+"/"+stats.get("peer-connection").type+"/"+stats.get("peer-connection").dataChannelsOpened+"/"+stats.get("candidate-pair").state+"/"+stats.get("candidate-pair").bytesSent+"/"+stats.get("candidate-pair").bytesReceived+"/"+stats.has("transport")+"/"+stats.get("nope"));
  var types=[];stats.forEach(function(v,k){types.push(k+":"+v.type);});
  out.push("statsTypes:"+types.join("+"));
  a.close();b.close();
  out.push("closed:"+a.signalingState+"/"+b.signalingState);
 }).catch(function(e){out.push("err:"+e.name+":"+e.message);});
"##,
    ),
    (
        "loopback-trickle-tracks",
        r##"
 function delay(n){return new Promise(function(r){setTimeout(r,n);});}
 function until(fn){if(fn())return Promise.resolve();return delay(5).then(function(){return until(fn);});}
 var log=[];
 var source=new RTCPeerConnection();
 var sourceTrack=source.addTransceiver("audio").receiver.track;
 var stream=new MediaStream([sourceTrack]);
 var a=new RTCPeerConnection(), b=new RTCPeerConnection();
 var sender=a.addTrack(sourceTrack,stream);
 log.push("sender:"+(sender.track===sourceTrack));
 try{a.addTrack(sourceTrack);}catch(e){log.push("dup-add:"+e.name);}
 b.ontrack=function(e){log.push("b-track:"+e.track.kind+"/"+e.track.readyState+"/"+e.streams.length+"/"+(e.receiver===b.getReceivers()[0])+"/"+(e.transceiver===b.getTransceivers()[0]));};
 function forward(from,to){from.onicecandidate=function(e){if(e.candidate){log.push("cand:"+e.candidate.sdpMid);to.addIceCandidate(e.candidate).catch(function(err){log.push("cand-err:"+err.name);});}else{to.addIceCandidate(null);}};}
 forward(a,b);forward(b,a);
 var offerSdp;
 a.createOffer().then(function(offer){offerSdp=offer.sdp;
  out.push("offer:"+offer.type+"/"+(offer.sdp.indexOf("m=audio")>=0)+"/"+(offer.sdp.indexOf("a=sendrecv")>=0)+"/"+(offer.sdp.indexOf("a=msid:")>=0)+"/"+(offer.sdp.indexOf("opus/48000")>=0));
  return a.setLocalDescription(offer);
 }).then(function(){return b.setRemoteDescription({type:"offer",sdp:offerSdp});})
 .then(function(){return b.createAnswer();})
 .then(function(answer){return b.setLocalDescription(answer);})
 .then(function(){return a.setRemoteDescription(b.localDescription);})
 .then(function(){return until(function(){return a.connectionState==="connected"&&b.connectionState==="connected";});})
 .then(function(){return delay(20);})
 .then(function(){
  var remote=b.getReceivers()[0].track;
  out.push("remote:"+remote.kind+"/"+remote.readyState+"/"+remote.muted+"/"+b.getTransceivers()[0].mid+"/"+b.getTransceivers()[0].currentDirection+"/"+a.getTransceivers()[0].currentDirection);
  out.push("log:"+log.join("+"));
  return sender.replaceTrack(null);
 }).then(function(){return delay(20);})
 .then(function(){
  out.push("muted-after-replace:"+b.getReceivers()[0].track.muted);
  return sender.replaceTrack(sourceTrack);
 }).then(function(){return delay(20);})
 .then(function(){
  out.push("unmuted:"+b.getReceivers()[0].track.muted);
  return b.getStats(b.getReceivers()[0]);
 }).then(function(stats){
  out.push("recvStats:"+stats.get("inbound-rtp-0").packetsReceived+"/"+stats.get("candidate-pair").state);
  a.close();
  return delay(30);
 }).then(function(){
  out.push("after-a-close:"+b.connectionState+"/"+b.iceConnectionState+"/"+b.getReceivers()[0].track.readyState);
  b.close();source.close();
 }).catch(function(e){out.push("err:"+e.name+":"+e.message);});
"##,
    ),
    (
        "foreign-peer-fails",
        r##"
 function delay(n){return new Promise(function(r){setTimeout(r,n);});}
 function until(fn){if(fn())return Promise.resolve();return delay(5).then(function(){return until(fn);});}
 var log=[];
 var pc=new RTCPeerConnection();
 var ch=pc.createDataChannel("chat");
 ch.onerror=function(e){log.push("ch-error:"+e.error.errorDetail);};
 ch.onclose=function(){log.push("ch-close");};
 pc.onconnectionstatechange=function(){log.push("conn:"+pc.connectionState);};
 var foreign=["v=0","o=- 123 1 IN IP4 203.0.113.9","s=-","t=0 0","a=group:BUNDLE 0","a=msid-semantic: WMS","m=application 9 UDP/DTLS/SCTP webrtc-datachannel","c=IN IP4 203.0.113.9","a=ice-ufrag:Foreign1","a=ice-pwd:foreignpassword1234567","a=ice-options:trickle","a=fingerprint:sha-256 AA:BB:CC","a=setup:actpass","a=mid:0","a=sctp-port:5000",""].join("\r\n");
 pc.setRemoteDescription({type:"offer",sdp:foreign}).then(function(){
  out.push("srd:"+pc.signalingState+"/"+pc.canTrickleIceCandidates);
  return pc.createAnswer();
 }).then(function(answer){return pc.setLocalDescription(answer);})
 .then(function(){
  return pc.addIceCandidate({candidate:"candidate:1 1 udp 2122260223 203.0.113.9 54321 typ host ufrag Foreign1",sdpMid:"0"});
 }).then(function(){return pc.addIceCandidate(null);})
 .then(function(){return until(function(){return pc.connectionState==="failed";});})
 .then(function(){return delay(20);})
 .then(function(){
  out.push("failed:"+pc.iceConnectionState+"/"+pc.connectionState+"/"+ch.readyState);
  out.push("log:"+log.join("+"));
  pc.close();
 }).catch(function(e){out.push("err:"+e.name+":"+e.message);});
"##,
    ),
    (
        "signaling-errors",
        r##"
 function delay(n){return new Promise(function(r){setTimeout(r,n);});}
 function attempt(label,fn){return Promise.resolve().then(fn).then(function(){out.push(label+":ok");},function(e){out.push(label+":"+e.name+":"+e.message);});}
 var pc=new RTCPeerConnection();
 pc.createDataChannel("x");
 attempt("answer-stable",function(){return pc.createAnswer();})
 .then(function(){return attempt("sld-answer-stable",function(){return pc.setLocalDescription({type:"answer",sdp:"v=0\r\n"});});})
 .then(function(){return attempt("srd-garbage",function(){return pc.setRemoteDescription({type:"offer",sdp:"not sdp"});});})
 .then(function(){return attempt("addice-no-remote",function(){return pc.addIceCandidate({candidate:"candidate:1 1 udp 1 127.0.0.1 9 typ host ufrag Ab1",sdpMid:"0"});});})
 .then(function(){return pc.createOffer();})
 .then(function(offer){
   return attempt("self-connect",function(){return pc.setRemoteDescription(offer);})
   .then(function(){return pc.setLocalDescription(offer);});
 })
 .then(function(){
   out.push("have-local-offer:"+pc.signalingState+"/"+pc.pendingLocalDescription.type+"/"+pc.currentLocalDescription);
   return attempt("srd-answer-garbage",function(){return pc.setRemoteDescription({type:"answer",sdp:"junk"});});
 })
 .then(function(){return pc.setLocalDescription({type:"rollback"});})
 .then(function(){
   out.push("rolled-back:"+pc.signalingState+"/"+pc.pendingLocalDescription);
   return attempt("rollback-stable",function(){return pc.setLocalDescription({type:"rollback"});});
 })
 .then(function(){return pc.setLocalDescription();})
 .then(function(){
   out.push("implicit-offer:"+pc.signalingState+"/"+pc.pendingLocalDescription.type);
   return attempt("addice-still-no-remote",function(){return pc.addIceCandidate(null);});
 })
 .then(function(){pc.close();
   return attempt("offer-closed",function(){return pc.createOffer();});
 })
 .then(function(){return attempt("sld-closed",function(){return pc.setLocalDescription();});})
 .catch(function(e){out.push("err:"+e.name+":"+e.message);});
"##,
    ),
    (
        "negotiated-binary-buffered",
        r##"
 function delay(n){return new Promise(function(r){setTimeout(r,n);});}
 function until(fn){if(fn())return Promise.resolve();return delay(5).then(function(){return until(fn);});}
 var log=[];
 var a=new RTCPeerConnection(), b=new RTCPeerConnection();
 var chA=a.createDataChannel("neg",{negotiated:true,id:7});
 var chB=b.createDataChannel("neg",{negotiated:true,id:7});
 chB.binaryType="arraybuffer";
 chB.onmessage=function(m){log.push("b-msg:"+(m.data instanceof ArrayBuffer)+":"+m.data.byteLength+":"+new Uint8Array(m.data)[0]);};
 chA.onmessage=function(m){log.push("a-msg:"+(m.data instanceof Blob)+":"+m.data.size);};
 chA.onbufferedamountlow=function(){log.push("a-low:"+chA.bufferedAmount);};
 a.createOffer().then(function(o){return a.setLocalDescription(o);})
 .then(function(){return until(function(){return a.iceGatheringState==="complete";});})
 .then(function(){return b.setRemoteDescription(a.localDescription);})
 .then(function(){return b.createAnswer();})
 .then(function(ans){return b.setLocalDescription(ans);})
 .then(function(){return until(function(){return b.iceGatheringState==="complete";});})
 .then(function(){return a.setRemoteDescription(b.localDescription);})
 .then(function(){return until(function(){return chA.readyState==="open"&&chB.readyState==="open";});})
 .then(function(){
  out.push("open:"+chA.id+"/"+chB.id+"/"+a.connectionState);
  chA.bufferedAmountLowThreshold=4;
  chA.send(new Uint8Array([65,66,67,68,69,70,71,72]));
  out.push("buffered:"+chA.bufferedAmount);
  chB.send(new Blob(["hello"]));
  chA.send("text");
  return delay(40);
 }).then(function(){
  out.push("log:"+log.join("+"));
  out.push("buffered-after:"+chA.bufferedAmount);
  chA.close();
  return delay(40);
 }).then(function(){
  out.push("closed:"+chA.readyState+"/"+chB.readyState);
  try{chA.send("late");out.push("send-closed:ok");}catch(e){out.push("send-closed:"+e.name);}
  a.close();b.close();
 }).catch(function(e){out.push("err:"+e.name+":"+e.message);});
"##,
    ),
    (
        "certificate-stats-identity",
        r##"
 function attempt(label,fn){return Promise.resolve().then(fn).then(function(v){out.push(label+":ok:"+v);},function(e){out.push(label+":"+e.name+":"+e.message);});}
 var cert;
 attempt("gen-cert",function(){return RTCPeerConnection.generateCertificate({name:"ECDSA",namedCurve:"P-256"}).then(function(c){cert=c;var fp=c.getFingerprints();return (c instanceof RTCCertificate)+"/"+fp.length+"/"+fp[0].algorithm+"/"+(fp[0].value.split(":").length)+"/"+(c.expires>Date.now());});})
 .then(function(){return attempt("gen-cert-bad",function(){return RTCPeerConnection.generateCertificate({name:"MD5"});});})
 .then(function(){return attempt("gen-cert-none",function(){return RTCPeerConnection.generateCertificate();});})
 .then(function(){
   var pc=new RTCPeerConnection({certificates:[cert]});
   pc.addTransceiver("audio");
   return pc.createOffer().then(function(offer){
     out.push("cert-in-sdp:"+(offer.sdp.indexOf(cert.getFingerprints()[0].value)>=0));
     return attempt("peer-identity",function(){return pc.peerIdentity;})
     .then(function(){return attempt("stats-bad-selector",function(){return pc.getStats({});});})
     .then(function(){return pc.getStats();})
     .then(function(stats){
       out.push("empty-stats:"+stats.size+"/"+stats.get("peer-connection").dataChannelsOpened);
       var keys=[];for(var pair of stats){keys.push(pair[0]);}
       out.push("stats-iter:"+keys.join("+"));
       pc.close();
     });
   });
 })
 .catch(function(e){out.push("err:"+e.name+":"+e.message);});
"##,
    ),
    (
        "restart-ice-renegotiate",
        r##"
 function delay(n){return new Promise(function(r){setTimeout(r,n);});}
 function until(fn){if(fn())return Promise.resolve();return delay(5).then(function(){return until(fn);});}
 var log=[];
 var a=new RTCPeerConnection(), b=new RTCPeerConnection();
 var chA=a.createDataChannel("chat");
 var chB=null;
 b.ondatachannel=function(e){chB=e.channel;chB.onmessage=function(m){log.push("b:"+m.data);};};
 a.onnegotiationneeded=function(){log.push("a-neg");};
 function exchange(){
  return a.createOffer().then(function(o){return a.setLocalDescription(o);})
  .then(function(){return until(function(){return a.iceGatheringState==="complete";});})
  .then(function(){return b.setRemoteDescription(a.localDescription);})
  .then(function(){return b.createAnswer();})
  .then(function(ans){return b.setLocalDescription(ans);})
  .then(function(){return until(function(){return b.iceGatheringState==="complete";});})
  .then(function(){return a.setRemoteDescription(b.localDescription);})
  .then(function(){return until(function(){return a.connectionState==="connected";});});
 }
 exchange().then(function(){
  chA.send("before");
  return delay(30);
 }).then(function(){
  var ufragBefore=/a=ice-ufrag:(\S+)/.exec(a.localDescription.sdp)[1];
  a.restartIce();
  return delay(20).then(function(){
    out.push("after-restart:"+a.connectionState+"/"+log.join("+"));
    return exchange().then(function(){
      var ufragAfter=/a=ice-ufrag:(\S+)/.exec(a.localDescription.sdp)[1];
      out.push("ufrag-changed:"+(ufragBefore!==ufragAfter));
      chA.send("after");
      return delay(30);
    });
  });
 }).then(function(){
  out.push("reconnected:"+a.connectionState+"/"+b.connectionState+"/"+chA.readyState+"/"+log.join("+"));
  a.close();b.close();
 }).catch(function(e){out.push("err:"+e.name+":"+e.message);});
"##,
    ),
    (
        "constraints-apply",
        r##"
 function attempt(label,fn){return Promise.resolve().then(fn).then(function(){out.push(label+":ok");},function(e){out.push(label+":"+e.name+":"+e.constraint+":"+e.message);});}
 var pc=new RTCPeerConnection();
 var track=pc.addTransceiver("video").receiver.track;
 attempt("apply-ideal",function(){return track.applyConstraints({width:{ideal:1280},frameRate:30});})
 .then(function(){
   out.push("constraints:"+JSON.stringify(track.getConstraints()));
   return attempt("apply-exact",function(){return track.applyConstraints({width:{exact:1280}});});
 })
 .then(function(){return attempt("apply-bad",function(){return track.applyConstraints("wide");});})
 .then(function(){return attempt("apply-empty",function(){return track.applyConstraints();});})
 .then(function(){
   out.push("constraints-after:"+JSON.stringify(track.getConstraints()));
   pc.close();
 })
 .catch(function(e){out.push("err:"+e.name+":"+e.message);});
"##,
    ),
];

const WORKER_SCRIPT: &str = r##"
onmessage = function (e) {
  var out = [];
  var names=["RTCPeerConnection","RTCSessionDescription","RTCIceCandidate","RTCDataChannel","RTCRtpSender","RTCStatsReport","RTCCertificate","RTCError","MediaStream","MediaStreamTrack"];
  for (var i=0;i<names.length;i++){
    out.push(names[i]+"="+typeof globalThis[names[i]]);
  }
  postMessage(out.join("\n"));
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
  globalThis.__r = e.data; w.terminate();
};
w.onerror = function (e) {
  globalThis.__err = 'worker-error:' + e.message;
};
w.postMessage('go');
"##;

#[test]
fn webrtc_differential() {
    let (_guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, DIFF_SCRIPTS, 0);
    report("sync", DIFF_SCRIPTS.len(), &mismatches);
}

#[test]
fn webrtc_async_differential() {
    let (_guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, DIFF_ASYNC_SCRIPTS, 1);
    report("async", DIFF_ASYNC_SCRIPTS.len(), &mismatches);
}

#[test]
fn webrtc_worker_differential() {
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
    // tok-js worker child process.
    tok_setup(&mut realm);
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
    assert_eq!(quick, tok, "worker differential");
    eprintln!("webrtc worker: 1/1 identical");
}

#[test]
fn webrtc_reset_restores_shape() {
    let (mut _guard, mut realm) = realm();
    tok_setup(&mut realm);
    let script = "typeof RTCPeerConnection + '/' + \
        typeof RTCDataChannel + '/' + \
        (new RTCPeerConnection().signalingState) + '/' + \
        (new RTCPeerConnection().createDataChannel('x') \
            .readyState)";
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
    assert!(format!("{after:?}").contains("function/function/stable/connecting"));
}
