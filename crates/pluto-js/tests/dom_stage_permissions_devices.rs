//! Permissions + devices round R12 differential tests
//! (Erin 2026-12-18 "continue to do rounds and rounds
//! of js api's"; ranking + audit in tok-js/docs/
//! WEB-API-NEXT.md — MediaDevices 67, Notification
//! 68, Geolocation 69, Permissions 70, Touch 71,
//! Gamepad 74, WakeLock 75, Share 76, Fullscreen 81,
//! PointerLock 82, Battery 83, NetworkInformation
//! 84; Stage 1C hides navigator.connection/
//! deviceMemory + NetworkInformation — fake values,
//! Firefox shape). One shared family file
//! (src/bindings/permissions_devices_family.js,
//! QuickJS via api178.rs, tok-js prelude part 24)
//! over the permissions.rs / op-1093 backend.
//! Honesty is the point: query() reports "denied"
//! for every ungrantable feature and the feature
//! call fails the same way; only persistent-storage
//! is backend-backed (prompt -> persist -> granted
//! + onchange). No fake location/device/grant is
//! asserted anywhere below — the assertions pin the
//! honest failures identically in both engines.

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
        eprintln!("permissions-devices {label}: {total}/{total} identical");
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
 var names=["Permissions","PermissionStatus","Geolocation","GeolocationPosition","GeolocationCoordinates","GeolocationPositionError","Notification","MediaDevices","MediaDeviceInfo","InputDeviceInfo","Gamepad","GamepadButton","GamepadEvent","BatteryManager","NetworkInformation","WakeLock","WakeLockSentinel","Touch","TouchList","TouchEvent","DeviceOrientationEvent","DeviceMotionEvent","NavigatorUAData","CredentialsContainer","Credential","PasswordCredential","FederatedCredential","PublicKeyCredential","StorageManager","UserActivation","Navigator"];
 var out=[];
 for(var i=0;i<names.length;i++){var c=globalThis[names[i]];
  out.push(names[i]+":"+typeof c+"/"+(c&&c.name)+"/"+(c&&c.length));}
 out.push("absent:"+(typeof WorkerNavigator)+"/"+(typeof UADataValues)+"/"+(typeof MIDIAccess));
 var gd=Object.getOwnPropertyDescriptor(globalThis,"Notification");
 out.push("globalDesc:"+gd.enumerable+"/"+gd.writable+"/"+gd.configurable);
 return out.join(";");
"##,
    ),
    (
        "navigator-shape",
        r##"
 function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
 var out=[];
 out.push("inst:"+(navigator instanceof Navigator)+"/"+Object.prototype.toString.call(navigator)+"/"+(Object.getPrototypeOf(navigator)===Navigator.prototype));
 out.push("own:"+keys(navigator));
 out.push("proto:"+keys(Navigator.prototype));
 out.push("identity:"+[navigator.language,navigator.languages.join("+"),Object.isFrozen(navigator.languages),navigator.languages===navigator.languages,navigator.platform,navigator.vendor,navigator.vendorSub,navigator.appName,navigator.appCodeName,navigator.product,navigator.productSub,navigator.onLine,navigator.cookieEnabled,navigator.doNotTrack,navigator.webdriver,navigator.pdfViewerEnabled,navigator.maxTouchPoints,navigator.hardwareConcurrency>0,navigator.javaEnabled(),navigator.appVersion===navigator.userAgent.replace(/^Mozilla\//,"")].join("/"));
 // Stage 1C: fake-value signals hidden (Firefox shape).
 out.push("hiddenSignals:"+typeof navigator.deviceMemory+"/"+("deviceMemory" in navigator)+"/"+typeof navigator.connection+"/"+("connection" in navigator)+"/"+typeof NetworkInformation);
 out.push("containers:"+[navigator.permissions,navigator.geolocation,navigator.mediaDevices,navigator.storage,navigator.credentials,navigator.userAgentData,navigator.wakeLock,navigator.userActivation].map(function(o){return Object.prototype.toString.call(o);}).join("/"));
 out.push("identityStable:"+(navigator.permissions===navigator.permissions)+"/"+(navigator.geolocation===navigator.geolocation)+"/"+(navigator.mediaDevices===navigator.mediaDevices)+"/"+(navigator.userAgentData===navigator.userAgentData));
 var d=Object.getOwnPropertyDescriptor(Navigator.prototype,"permissions");
 out.push("permDesc:"+typeof d.get+"/"+typeof d.set+"/"+d.enumerable+"/"+d.configurable+"/"+d.get.name);
 var md=Object.getOwnPropertyDescriptor(Navigator.prototype,"share");
 out.push("shareDesc:"+typeof md.value+"/"+md.writable+"/"+md.enumerable+"/"+md.configurable+"/"+md.value.name+"/"+md.value.length);
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 out.push("brand:"+t(function(){return Object.getOwnPropertyDescriptor(Navigator.prototype,"language").get.call({});})+"|"+t(function(){return Navigator.prototype.vibrate.call({},10);})+"|"+t(function(){return Object.create(Navigator.prototype).hardwareConcurrency;}));
 return out.join(";");
"##,
    ),
    (
        "permissions-shape",
        r##"
 function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("proto:"+keys(Permissions.prototype)+"/"+keys(PermissionStatus.prototype));
 out.push("chains:"+(Object.getPrototypeOf(PermissionStatus.prototype)===EventTarget.prototype)+"/"+(Object.getPrototypeOf(PermissionStatus)===EventTarget)+"/"+(navigator.permissions instanceof Permissions));
 out.push("illegal:"+t(function(){return new Permissions();})+"|"+t(function(){return new PermissionStatus();})+"|"+t(function(){class S extends PermissionStatus{};return new S();}));
 out.push("queryThrows:"+t(function(){return navigator.permissions.query();})+"|"+t(function(){return navigator.permissions.query("geolocation");})+"|"+t(function(){return navigator.permissions.query({});})+"|"+t(function(){return navigator.permissions.query({name:"teleportation"});})+"|"+t(function(){return Permissions.prototype.query.call({}, {name:"geolocation"});}));
 var d=Object.getOwnPropertyDescriptor(PermissionStatus.prototype,"state");
 out.push("stateDesc:"+typeof d.get+"/"+typeof d.set+"/"+d.enumerable+"/"+d.configurable);
 var hd=Object.getOwnPropertyDescriptor(PermissionStatus.prototype,"onchange");
 out.push("handlerDesc:"+typeof hd.get+"/"+typeof hd.set);
 return out.join(";");
"##,
    ),
    (
        "geolocation-shape",
        r##"
 function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("proto:"+keys(Geolocation.prototype)+"/"+keys(GeolocationPosition.prototype)+"/"+keys(GeolocationCoordinates.prototype)+"/"+keys(GeolocationPositionError.prototype));
 out.push("consts:"+[GeolocationPositionError.PERMISSION_DENIED,GeolocationPositionError.POSITION_UNAVAILABLE,GeolocationPositionError.TIMEOUT,GeolocationPositionError.prototype.PERMISSION_DENIED].join("/"));
 out.push("illegal:"+t(function(){return new Geolocation();})+"|"+t(function(){return new GeolocationPosition();})+"|"+t(function(){return new GeolocationCoordinates();})+"|"+t(function(){return new GeolocationPositionError();}));
 out.push("validate:"+t(function(){navigator.geolocation.getCurrentPosition();})+"|"+t(function(){navigator.geolocation.getCurrentPosition("x");})+"|"+t(function(){navigator.geolocation.getCurrentPosition(function(){}, "x");})+"|"+t(function(){navigator.geolocation.watchPosition();})+"|"+t(function(){return Geolocation.prototype.clearWatch.call({},1);}));
 out.push("clearWatch:"+navigator.geolocation.clearWatch(999));
 return out.join(";");
"##,
    ),
    (
        "notification-shape",
        r##"
 function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("proto:"+keys(Notification.prototype));
 out.push("chain:"+(Object.getPrototypeOf(Notification.prototype)===EventTarget.prototype)+"/"+(Object.getPrototypeOf(Notification)===EventTarget));
 out.push("statics:"+Notification.permission+"/"+Notification.maxActions+"/"+typeof Notification.requestPermission+"/"+Notification.requestPermission.length);
 var n=new Notification("hi",{body:"b",tag:"t",dir:"ltr",lang:"en",icon:"i.png",badge:"bd.png",image:"im.png",data:{x:1},vibrate:[100,50],timestamp:12345,renotify:true,silent:false,requireInteraction:true});
 out.push("fields:"+[n.title,n.body,n.tag,n.dir,n.lang,n.icon,n.badge,n.image,n.data.x,n.vibrate.join("+"),n.timestamp,n.renotify,n.silent,n.requireInteraction,n.actions.length,n.onclick,n.onshow,n.onerror,n.onclose,Object.prototype.toString.call(n),n instanceof Notification,n instanceof EventTarget].join("/"));
 var dflt=new Notification("only");
 out.push("defaults:"+[dflt.dir,dflt.lang,dflt.body,dflt.tag,dflt.data,dflt.vibrate.length,dflt.renotify,dflt.silent,dflt.timestamp>0].join("/"));
 out.push("validate:"+t(function(){return new Notification();})+"|"+t(function(){return Notification("x");})+"|"+t(function(){return new Notification("x",{dir:"sideways"});})+"|"+t(function(){return new Notification("x",{silent:true,vibrate:[1]});})+"|"+t(function(){return Notification.prototype.close.call({});})+"|"+t(function(){return Object.getOwnPropertyDescriptor(Notification.prototype,"title").get.call({});}));
 class Sub extends Notification{}
 var s=new Sub("sub",{timestamp:7});
 out.push("subclass:"+(s instanceof Sub)+"/"+(s instanceof Notification)+"/"+s.title+"/"+s.timestamp);
 out.push("close:"+n.close());
 return out.join(";");
"##,
    ),
    (
        "mediadevices-shape",
        r##"
 function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("proto:"+keys(MediaDevices.prototype)+"/"+keys(MediaDeviceInfo.prototype)+"/"+keys(InputDeviceInfo.prototype));
 out.push("chains:"+(Object.getPrototypeOf(MediaDevices.prototype)===EventTarget.prototype)+"/"+(Object.getPrototypeOf(InputDeviceInfo.prototype)===MediaDeviceInfo.prototype)+"/"+(Object.getPrototypeOf(InputDeviceInfo)===MediaDeviceInfo)+"/"+(navigator.mediaDevices instanceof MediaDevices));
 out.push("illegal:"+t(function(){return new MediaDevices();})+"|"+t(function(){return new MediaDeviceInfo();})+"|"+t(function(){return new InputDeviceInfo();}));
 out.push("constraints:"+JSON.stringify(navigator.mediaDevices.getSupportedConstraints())+"/"+(navigator.mediaDevices.getSupportedConstraints()!==navigator.mediaDevices.getSupportedConstraints()));
 out.push("handler:"+navigator.mediaDevices.ondevicechange);
 out.push("brand:"+t(function(){return MediaDevices.prototype.enumerateDevices.call({});})+"|"+t(function(){return Object.getOwnPropertyDescriptor(MediaDeviceInfo.prototype,"kind").get.call({});}));
 return out.join(";");
"##,
    ),
    (
        "gamepad-battery-hidden-network-wakelock",
        r##"
 function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("proto:"+keys(Gamepad.prototype)+"/"+keys(GamepadButton.prototype)+"/"+keys(BatteryManager.prototype)+"/"+keys(WakeLock.prototype)+"/"+keys(WakeLockSentinel.prototype));
 out.push("chains:"+(Object.getPrototypeOf(BatteryManager.prototype)===EventTarget.prototype)+"/"+(Object.getPrototypeOf(WakeLockSentinel.prototype)===EventTarget.prototype));
 out.push("gamepads:"+navigator.getGamepads().length+"/"+Array.isArray(navigator.getGamepads()));
 // Stage 1C: connection/deviceMemory/NetworkInformation
 // absent (values were unmeasured placeholders).
 out.push("hiddenNetwork:"+typeof navigator.connection+"/"+typeof navigator.deviceMemory+"/"+typeof NetworkInformation);
 out.push("illegal:"+t(function(){return new Gamepad();})+"|"+t(function(){return new GamepadButton();})+"|"+t(function(){return new BatteryManager();})+"|"+t(function(){return new WakeLock();})+"|"+t(function(){return new WakeLockSentinel();}));
 out.push("brand:"+t(function(){return WakeLock.prototype.request.call({});}));
 out.push("handlers:"+[navigator.wakeLock instanceof WakeLock].join("/"));
 return out.join(";");
"##,
    ),
    (
        "touch-shape",
        r##"
 function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var el=document.getElementById("a");
 var out=[];
 out.push("proto:"+keys(Touch.prototype)+"/"+keys(TouchList.prototype)+"/"+keys(TouchEvent.prototype));
 var touch=new Touch({identifier:3,target:el,clientX:10,clientY:20,screenX:11,screenY:21,pageX:12,pageY:22,radiusX:5,radiusY:6,rotationAngle:45,force:0.5});
 out.push("touch:"+[touch.identifier,touch.target===el,touch.clientX,touch.clientY,touch.screenX,touch.pageY,touch.radiusX,touch.rotationAngle,touch.force,touch.altitudeAngle>1.5,touch.azimuthAngle,touch.touchType,Object.prototype.toString.call(touch)].join("/"));
 var ev=new TouchEvent("touchstart",{touches:[touch],targetTouches:[touch],changedTouches:[],altKey:true,bubbles:true,cancelable:true});
 out.push("event:"+[ev.type,ev.bubbles,ev.cancelable,ev.altKey,ev.ctrlKey,ev.touches.length,ev.touches[0]===touch,ev.touches.item(0)===touch,ev.touches.item(9),ev.targetTouches.length,ev.changedTouches.length,Object.prototype.toString.call(ev.touches),ev.touches instanceof TouchList,ev instanceof TouchEvent,ev instanceof UIEvent,ev instanceof Event].join("/"));
 var iter=[]; for(var x of ev.touches){iter.push(x.identifier);}
 out.push("iter:"+iter.join("+"));
 out.push("validate:"+t(function(){return new Touch();})+"|"+t(function(){return new Touch({target:el});})+"|"+t(function(){return new Touch({identifier:1});})+"|"+t(function(){return Touch({identifier:1,target:el});})+"|"+t(function(){return new TouchList();})+"|"+t(function(){return new TouchEvent("touchstart",{touches:[{}]});})+"|"+t(function(){return new TouchEvent();}));
 class SubTouch extends Touch{}
 var st=new SubTouch({identifier:9,target:el});
 out.push("subclass:"+(st instanceof SubTouch)+"/"+(st instanceof Touch)+"/"+st.identifier);
 class SubEvent extends TouchEvent{}
 var se=new SubEvent("touchmove",{touches:[touch]});
 out.push("subEvent:"+(se instanceof SubEvent)+"/"+(se instanceof TouchEvent)+"/"+se.touches.length+"/"+se.type);
 out.push("brand:"+t(function(){return Object.getOwnPropertyDescriptor(Touch.prototype,"clientX").get.call({});})+"|"+t(function(){return TouchList.prototype.item.call({},0);}));
 return out.join(";");
"##,
    ),
    (
        "device-events",
        r##"
 function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("proto:"+keys(GamepadEvent.prototype)+"/"+keys(DeviceOrientationEvent.prototype)+"/"+keys(DeviceMotionEvent.prototype));
 out.push("chains:"+(Object.getPrototypeOf(TouchEvent.prototype)===UIEvent.prototype)+"/"+(Object.getPrototypeOf(GamepadEvent.prototype)===Event.prototype)+"/"+(Object.getPrototypeOf(DeviceOrientationEvent.prototype)===Event.prototype)+"/"+(Object.getPrototypeOf(DeviceMotionEvent)===Event));
 var o=new DeviceOrientationEvent("deviceorientation",{alpha:10,beta:null,gamma:-5,absolute:true});
 out.push("orientation:"+[o.alpha,o.beta,o.gamma,o.absolute,o instanceof DeviceOrientationEvent,typeof DeviceOrientationEvent.requestPermission].join("/"));
 var m=new DeviceMotionEvent("devicemotion",{acceleration:{x:1,y:2,z:null},accelerationIncludingGravity:{x:0,y:0,z:9.8},rotationRate:{alpha:1,beta:2,gamma:3},interval:16});
 out.push("motion:"+[m.acceleration.x,m.acceleration.z,m.accelerationIncludingGravity.z,m.rotationRate.gamma,m.interval,typeof DeviceMotionEvent.requestPermission].join("/"));
 var m2=new DeviceMotionEvent("devicemotion");
 out.push("motionDefaults:"+[m2.acceleration,m2.rotationRate,m2.interval].join("/"));
 out.push("validate:"+t(function(){return new GamepadEvent("gamepadconnected");})+"|"+t(function(){return new GamepadEvent("gamepadconnected",{gamepad:{}});})+"|"+t(function(){return new DeviceOrientationEvent();}));
 class SubO extends DeviceOrientationEvent{}
 var so=new SubO("deviceorientation",{alpha:1});
 out.push("subclass:"+(so instanceof SubO)+"/"+(so instanceof DeviceOrientationEvent)+"/"+so.alpha+"/"+so.type);
 out.push("windowHandlers:"+[window.ongamepadconnected,window.ongamepaddisconnected,window.ondeviceorientation,window.ondevicemotion,window.ontouchstart].join("/"));
 return out.join(";");
"##,
    ),
    (
        "fullscreen-pointerlock-shape",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var el=document.getElementById("a");
 var out=[];
 out.push("doc:"+[document.fullscreenElement,document.fullscreenEnabled,document.pointerLockElement,typeof document.exitFullscreen,document.exitFullscreen.length,typeof document.exitPointerLock,document.onfullscreenchange,document.onfullscreenerror,document.onpointerlockchange,document.onpointerlockerror].join("/"));
 out.push("el:"+[typeof el.requestFullscreen,el.requestFullscreen.length,typeof el.requestPointerLock,el.onfullscreenchange,el.ontouchstart].join("/"));
 out.push("protoHome:"+!!Object.getOwnPropertyDescriptor(Document.prototype,"fullscreenElement")+"/"+!!Object.getOwnPropertyDescriptor(Document.prototype,"pointerLockElement")+"/"+!!Object.getOwnPropertyDescriptor(Element.prototype,"requestFullscreen")+"/"+!!Object.getOwnPropertyDescriptor(Element.prototype,"requestPointerLock")+"/"+!!Object.getOwnPropertyDescriptor(document,"fullscreenElement"));
 var d=Object.getOwnPropertyDescriptor(Document.prototype,"fullscreenElement");
 out.push("desc:"+typeof d.get+"/"+typeof d.set+"/"+d.enumerable+"/"+d.configurable);
 out.push("brand:"+t(function(){return Object.getOwnPropertyDescriptor(Document.prototype,"fullscreenElement").get.call({});})+"|"+t(function(){return Element.prototype.requestFullscreen.call({});})+"|"+t(function(){return Document.prototype.exitPointerLock.call({});}));
 out.push("exitPointerLock:"+document.exitPointerLock());
 return out.join(";");
"##,
    ),
    (
        "share-vibrate-uad-credentials",
        r##"
 function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("vibrate:"+[navigator.vibrate(100),navigator.vibrate([100,50,100]),navigator.vibrate(0),navigator.vibrate("x")].join("/")+"|"+t(function(){return navigator.vibrate();}));
 out.push("canShare:"+[navigator.canShare(),navigator.canShare({}),navigator.canShare({title:"x"}),navigator.canShare({url:"https://example.com/"})].join("/")+"|"+t(function(){return navigator.canShare(null);}));
 out.push("uadProto:"+keys(NavigatorUAData.prototype));
 var uad=navigator.userAgentData;
 out.push("uad:"+[JSON.stringify(uad.toJSON()),uad.mobile,uad.platform,Object.isFrozen(uad.brands),uad.brands[0].brand,uad instanceof NavigatorUAData].join("/"));
 out.push("credProto:"+keys(CredentialsContainer.prototype)+"/"+keys(Credential.prototype)+"/"+keys(PasswordCredential.prototype)+"/"+keys(PublicKeyCredential.prototype));
 var pc=new PasswordCredential({id:"u1",password:"pw",name:"User",iconURL:"i.png"});
 out.push("passwordCred:"+[pc.id,pc.type,pc.password,pc.name,pc.iconURL,pc instanceof PasswordCredential,pc instanceof Credential].join("/"));
 var fc=new FederatedCredential({id:"u2",provider:"https://idp.example"});
 out.push("federatedCred:"+[fc.id,fc.type,fc.provider,fc.name,fc instanceof Credential].join("/"));
 out.push("credValidate:"+t(function(){return new PasswordCredential({id:"x"});})+"|"+t(function(){return new FederatedCredential({id:"x"});})+"|"+t(function(){return new Credential();})+"|"+t(function(){return new CredentialsContainer();})+"|"+t(function(){return new PublicKeyCredential();}));
 out.push("userActivation:"+[navigator.userActivation.isActive,navigator.userActivation.hasBeenActive,navigator.userActivation instanceof UserActivation,keys(UserActivation.prototype)].join("/"));
 return out.join(";");
"##,
    ),
];

const DIFF_ASYNC_SCRIPTS: &[(&str, &str)] = &[
    (
        "permissions-all-names",
        r##"
 var names=["accelerometer","ambient-light-sensor","background-sync","bluetooth","camera","clipboard-read","clipboard-write","display-capture","geolocation","gyroscope","idle-detection","local-fonts","magnetometer","microphone","midi","nfc","notifications","payment-handler","periodic-background-sync","push","screen-wake-lock","speaker-selection","storage-access","window-management","xr-spatial-tracking"];
 var pending=names.length;
 names.forEach(function(name){
   navigator.permissions.query({name:name}).then(function(s){
     out.push(name+"="+s.state+"/"+s.name+"/"+(s instanceof PermissionStatus)+"/"+(s instanceof EventTarget)+"/"+s.onchange);
     if(--pending===0){
       navigator.permissions.query({name:"persistent-storage"}).then(function(ps){
         out.push("persistent-before="+ps.state);
         var changed=0;
         ps.onchange=function(e){changed++;out.push("persistent-change="+e.type+"/"+ps.state+"/"+(e.target===ps));};
         ps.addEventListener("change",function(){out.push("persistent-listener="+ps.state);});
         return navigator.storage.persisted().then(function(before){
           out.push("persisted-before="+before);
           return navigator.storage.persist();
         }).then(function(granted){
           out.push("persist="+granted+"/changed="+changed+"/state="+ps.state);
           return navigator.storage.persisted();
         }).then(function(after){
           out.push("persisted-after="+after);
           return navigator.permissions.query({name:"persistent-storage"});
         }).then(function(ps2){
           out.push("persistent-after="+ps2.state+"/"+(ps2!==ps));
           return navigator.storage.estimate();
         }).then(function(est){
           out.push("estimate="+typeof est.usage+"/"+typeof est.quota);
         });
       });
     }
   });
 });
"##,
    ),
    (
        "geolocation-async",
        r##"
 navigator.geolocation.getCurrentPosition(
   function(){out.push("geo-ok");},
   function(e){out.push("geo-err="+e.code+"/"+e.name+"/"+e.message+"/"+(e instanceof GeolocationPositionError)+"/"+Object.prototype.toString.call(e));});
 var watchId=navigator.geolocation.watchPosition(
   function(){out.push("watch-ok");},
   function(e){out.push("watch-err="+e.code+"/"+watchId);});
 out.push("watch-id-type="+typeof watchId+"/"+(watchId>0));
 navigator.geolocation.clearWatch(watchId);
 navigator.geolocation.getCurrentPosition(function(){out.push("geo2-ok");});
 out.push("sync-done");
"##,
    ),
    (
        "notification-async",
        r##"
 out.push("permission="+Notification.permission);
 Notification.requestPermission(function(r){out.push("request-cb="+r);})
   .then(function(r){out.push("request-promise="+r);});
 var n=new Notification("hi",{timestamp:42});
 n.onerror=function(e){out.push("notif-error="+e.type+"/"+(e.target===n));};
 n.addEventListener("error",function(){out.push("notif-error-listener");});
 n.onshow=function(){out.push("notif-show");};
 out.push("sync-done");
"##,
    ),
    (
        "mediadevices-async",
        r##"
 navigator.mediaDevices.enumerateDevices().then(function(list){
   out.push("enumerate="+list.length+"/"+Array.isArray(list));
 });
 navigator.mediaDevices.getUserMedia({video:true}).then(function(){
   out.push("gum-ok");
 },function(e){out.push("gum="+e.name+":"+e.message);});
 navigator.mediaDevices.getUserMedia({}).then(function(){
   out.push("gum-empty-ok");
 },function(e){out.push("gum-empty="+e.name+":"+e.message);});
 navigator.mediaDevices.getUserMedia().then(function(){
   out.push("gum-none-ok");
 },function(e){out.push("gum-none="+e.name+":"+e.message);});
 navigator.mediaDevices.getDisplayMedia().then(function(){
   out.push("gdm-ok");
 },function(e){out.push("gdm="+e.name+":"+e.message);});
 navigator.mediaDevices.selectAudioOutput().then(function(){
   out.push("sao-ok");
 },function(e){out.push("sao="+e.name+":"+e.message);});
 navigator.mediaDevices.ondevicechange=function(e){out.push("devicechange="+e.type);};
 navigator.mediaDevices.dispatchEvent(new Event("devicechange"));
"##,
    ),
    (
        "devices-async",
        r##"
 navigator.getBattery().then(function(){out.push("battery-ok");},
   function(e){out.push("battery="+e.name+":"+e.message);});
 navigator.wakeLock.request().then(function(){out.push("wake-ok");},
   function(e){out.push("wake="+e.name+":"+e.message);});
 navigator.wakeLock.request("screen").then(function(){out.push("wake2-ok");},
   function(e){out.push("wake2="+e.name);});
 navigator.wakeLock.request("system").then(function(){out.push("wake3-ok");},
   function(e){out.push("wake3="+e.name+":"+e.message);});
 navigator.share({title:"x"}).then(function(){out.push("share-ok");},
   function(e){out.push("share="+e.name+":"+e.message);});
 navigator.share({}).then(function(){out.push("share-empty-ok");},
   function(e){out.push("share-empty="+e.name+":"+e.message);});
 navigator.share({url:"::"}).then(function(){out.push("share-url-ok");},
   function(e){out.push("share-url="+e.name+":"+e.message);});
 navigator.share().then(function(){out.push("share-none-ok");},
   function(e){out.push("share-none="+e.name+":"+e.message);});
 DeviceOrientationEvent.requestPermission().then(function(r){out.push("orient-perm="+r);});
 DeviceMotionEvent.requestPermission().then(function(r){out.push("motion-perm="+r);});
 out.push("hiddenConn="+typeof navigator.connection+"/"+typeof navigator.deviceMemory);
 out.push("gamepads="+navigator.getGamepads().length);
"##,
    ),
    (
        "fullscreen-pointerlock-async",
        r##"
 var el=document.getElementById("a");
 el.onfullscreenerror=function(e){out.push("fs-error="+e.type+"/"+(e.target===el));};
 document.addEventListener("fullscreenerror",function(e){out.push("fs-error-doc="+e.type);});
 el.requestFullscreen().then(function(){out.push("fs-ok");},
   function(e){out.push("fs="+e.name+":"+e.message);});
 el.requestFullscreen({navigationUI:"banana"}).then(function(){out.push("fs-ui-ok");},
   function(e){out.push("fs-ui="+e.name+":"+e.message);});
 document.onpointerlockerror=function(e){out.push("pl-error="+e.type);};
 el.requestPointerLock().then(function(){out.push("pl-ok");},
   function(e){out.push("pl="+e.name+":"+e.message);});
 document.exitFullscreen().then(function(v){out.push("exit-fs="+v);});
 out.push("sync-done");
"##,
    ),
    (
        "uad-credentials-async",
        r##"
 navigator.userAgentData.getHighEntropyValues(
   ["architecture","bitness","model","platformVersion","uaFullVersion","fullVersionList","wow64","formFactors","bogus"])
   .then(function(v){out.push("hev="+JSON.stringify(v));});
 navigator.userAgentData.getHighEntropyValues("architecture")
   .then(function(){out.push("hev-bad-ok");},
     function(e){out.push("hev-bad="+e.name+":"+e.message);});
 navigator.credentials.get({password:true}).then(function(){out.push("cred-get-ok");},
   function(e){out.push("cred-get="+e.name+":"+e.message);});
 navigator.credentials.create({publicKey:{}}).then(function(){out.push("cred-create-ok");},
   function(e){out.push("cred-create="+e.name+":"+e.message);});
 navigator.credentials.store(new PasswordCredential({id:"u",password:"p"}))
   .then(function(){out.push("cred-store-ok");},
     function(e){out.push("cred-store="+e.name+":"+e.message);});
 navigator.credentials.preventSilentAccess().then(function(v){
   out.push("prevent-silent="+v);
 });
 PublicKeyCredential.isUserVerifyingPlatformAuthenticatorAvailable()
   .then(function(v){out.push("uvpaa="+v);});
 PublicKeyCredential.isConditionalMediationAvailable()
   .then(function(v){out.push("cma="+v);});
"##,
    ),
    (
        "handler-events-async",
        r##"
 window.ongamepadconnected=function(e){out.push("gamepadconnected="+e.type);};
 window.dispatchEvent(new Event("gamepadconnected"));
 window.ondeviceorientation=function(e){out.push("orientation="+e.type+"/"+e.alpha);};
 window.dispatchEvent(new DeviceOrientationEvent("deviceorientation",{alpha:7}));
 document.ontouchstart=function(e){out.push("touchstart="+e.type+"/"+e.touches.length);};
 document.dispatchEvent(new TouchEvent("touchstart",{touches:[]}));
 var el=document.getElementById("a");
 el.ontouchend=function(e){out.push("touchend-el="+e.type);};
 el.dispatchEvent(new TouchEvent("touchend",{touches:[]}));
 out.push("handlers="+typeof window.ongamepadconnected+"/"+typeof document.ontouchstart);
 window.ongamepadconnected=null;
 window.dispatchEvent(new Event("gamepadconnected"));
 out.push("after-null="+window.ongamepadconnected);
"##,
    ),
];

const WORKER_SCRIPT: &str = r##"
onmessage = function (e) {
  var out = [];
  function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
  var names=["Permissions","PermissionStatus","Notification","Geolocation","MediaDevices","Gamepad","BatteryManager","WakeLock","Touch","TouchEvent","DeviceOrientationEvent","NetworkInformation","NavigatorUAData","CredentialsContainer","Credential","PasswordCredential","StorageManager","WorkerNavigator","Navigator"];
  for (var i=0;i<names.length;i++){
    var c=globalThis[names[i]];
    out.push(names[i]+"="+typeof c+(c?"/"+c.name:""));
  }
  out.push("nav="+(navigator instanceof WorkerNavigator)+"/"+Object.prototype.toString.call(navigator));
  out.push("navOwn="+keys(navigator));
  out.push("navProto="+keys(WorkerNavigator.prototype));
  out.push("identity="+navigator.language+"/"+navigator.languages.join("+")+"/"+(navigator.hardwareConcurrency>0)+"/"+navigator.maxTouchPoints+"/"+navigator.onLine+"/"+navigator.platform);
  out.push("hiddenSignals="+typeof navigator.deviceMemory+"/"+("deviceMemory" in navigator)+"/"+typeof navigator.connection+"/"+("connection" in navigator));
  out.push("containers="+[navigator.permissions,navigator.storage,navigator.credentials,navigator.userAgentData].map(function(o){return Object.prototype.toString.call(o);}).join("/"));
  out.push("absent="+typeof navigator.geolocation+"/"+typeof navigator.mediaDevices+"/"+typeof navigator.wakeLock+"/"+typeof navigator.share+"/"+typeof navigator.vibrate+"/"+typeof navigator.getGamepads+"/"+typeof navigator.getBattery);
  navigator.permissions.query({name:"geolocation"}).then(function(s){
    out.push("perm-geo="+s.state+"/"+(s instanceof PermissionStatus));
    return navigator.permissions.query({name:"persistent-storage"});
  }).then(function(s){
    out.push("perm-persistent="+s.state);
    return navigator.storage.persisted();
  }).then(function(v){
    out.push("persisted="+v);
    postMessage(out.join("\n"));
  }).catch(function(err){
    postMessage("worker-err:"+err.name+":"+err.message+"\n"+out.join("\n"));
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
  globalThis.__r = e.data; w.terminate();
};
w.onerror = function (e) {
  globalThis.__err = 'worker-error:' + e.message;
};
w.postMessage('go');
"##;

#[test]
fn permissions_devices_differential() {
    let (_guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, DIFF_SCRIPTS, 0);
    report("sync", DIFF_SCRIPTS.len(), &mismatches);
}

#[test]
fn permissions_devices_async_differential() {
    let (_guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, DIFF_ASYNC_SCRIPTS, 1);
    report("async", DIFF_ASYNC_SCRIPTS.len(), &mismatches);
}

#[test]
fn permissions_devices_worker_differential() {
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
    eprintln!("permissions-devices worker: 1/1 identical");
}

#[test]
fn permissions_devices_reset_restores_shape() {
    let (mut _guard, mut realm) = realm();
    tok_setup(&mut realm);
    let script = "typeof Permissions + '/' + \
        typeof Notification + '/' + \
        typeof Touch + '/' + \
        (navigator.permissions instanceof Permissions) \
        + '/' + (navigator.geolocation instanceof \
            Geolocation) + '/' + \
        typeof navigator.connection + '/' + \
        typeof navigator.deviceMemory + '/' + \
        typeof NetworkInformation + '/' + \
        Notification.permission";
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
    // Stage 1C: connection/deviceMemory/NetworkInformation hidden.
    assert!(format!("{after:?}")
        .contains("function/function/function/true/true/undefined/undefined/undefined/denied"));
}
