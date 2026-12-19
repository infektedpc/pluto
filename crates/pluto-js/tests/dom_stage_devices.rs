//! Devices round R20 differential tests (Erin
//! 2026-12-18 "continue to do rounds and rounds of
//! js api's"; beyond-100 list in
//! tok-js/docs/WEB-API-NEXT.md). One shared family
//! file (src/bindings/devices_family.js, QuickJS
//! via api178.rs, tok-js prelude parts 38/39/40).
//! No device host or chooser exists in this build
//! (sandbox probe: no usb/serial/hid/bluetooth/nfc
//! device nodes), so shape + validation are real
//! and every grant path asserts its honest spec
//! failure: NotAllowedError matching the R12
//! permissions registry, NotFoundError choosers,
//! empty getDevices/getPorts, false availability,
//! never a fake device.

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
        eprintln!("devices {label}: {total}/{total} identical");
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
 var names=["MIDIAccess","MIDIInputMap","MIDIOutputMap","MIDIPort","MIDIInput","MIDIOutput","MIDIMessageEvent","MIDIConnectionEvent","USB","USBDevice","USBConfiguration","USBInterface","USBAlternateInterface","USBEndpoint","USBInTransferResult","USBOutTransferResult","USBIsochronousInTransferResult","USBIsochronousOutTransferResult","USBIsochronousInTransferPacket","USBIsochronousOutTransferPacket","USBConnectionEvent","Serial","SerialPort","HID","HIDDevice","HIDInputReportEvent","HIDConnectionEvent","Bluetooth","BluetoothDevice","BluetoothRemoteGATTServer","BluetoothRemoteGATTService","BluetoothRemoteGATTCharacteristic","BluetoothRemoteGATTDescriptor","BluetoothCharacteristicProperties","BluetoothAdvertisingEvent","BluetoothManufacturerDataMap","BluetoothServiceDataMap","BluetoothLEScan","BluetoothUUID","NDEFReader","NDEFMessage","NDEFRecord","NDEFReadingEvent","ContactsManager","ScreenDetails","ScreenDetailed","FontData","XRSystem","XRSession","XRRenderState","XRFrame","XRView","XRViewport","XRSpace","XRReferenceSpace","XRBoundedReferenceSpace","XRPose","XRViewerPose","XRRigidTransform","XRInputSource","XRInputSourceArray","XRSessionEvent","XRInputSourceEvent","XRInputSourcesChangeEvent","XRReferenceSpaceEvent","XRLayer","XRWebGLLayer","ML","MLContext","MLGraph","MLGraphBuilder","MLOperand","MLTensor","PressureObserver","PressureRecord"];
 var out=[];
 for(var i=0;i<names.length;i++){var c=globalThis[names[i]];out.push(names[i]+":"+(typeof c)+"/"+(c&&c.name)+"/"+(c&&c.length));}
 function keys(o){return Object.getOwnPropertyNames(o).sort().join(",");}
 out.push("midiAccessKeys:"+keys(MIDIAccess.prototype));
 out.push("midiPortKeys:"+keys(MIDIPort.prototype));
 out.push("usbKeys:"+keys(USB.prototype));
 out.push("usbDeviceKeys:"+keys(USBDevice.prototype));
 out.push("serialKeys:"+keys(Serial.prototype)+"/"+keys(SerialPort.prototype));
 out.push("hidKeys:"+keys(HID.prototype)+"/"+keys(HIDDevice.prototype));
 out.push("btKeys:"+keys(Bluetooth.prototype)+"/"+keys(BluetoothDevice.prototype));
 out.push("gattKeys:"+keys(BluetoothRemoteGATTServer.prototype)+"/"+keys(BluetoothRemoteGATTService.prototype)+"/"+keys(BluetoothRemoteGATTCharacteristic.prototype)+"/"+keys(BluetoothRemoteGATTDescriptor.prototype));
 out.push("ndefKeys:"+keys(NDEFReader.prototype)+"/"+keys(NDEFMessage.prototype)+"/"+keys(NDEFRecord.prototype));
 out.push("xrKeys:"+keys(XRSystem.prototype)+"/"+keys(XRSession.prototype));
 out.push("mlKeys:"+keys(ML.prototype)+"/"+keys(MLContext.prototype));
 out.push("pressureKeys:"+keys(PressureObserver.prototype)+"/"+keys(PressureRecord.prototype)+"/"+PressureObserver.knownSources.join(",")+"/"+(PressureObserver.knownSources===PressureObserver.knownSources));
 out.push("chains:"+(Object.getPrototypeOf(MIDIInput.prototype)===MIDIPort.prototype)+"/"+(Object.getPrototypeOf(MIDIOutput)===MIDIPort)+"/"+(Object.getPrototypeOf(USB.prototype)===EventTarget.prototype)+"/"+(Object.getPrototypeOf(ScreenDetailed.prototype)===Screen.prototype)+"/"+(Object.getPrototypeOf(XRBoundedReferenceSpace.prototype)===XRReferenceSpace.prototype)+"/"+(Object.getPrototypeOf(XRViewerPose.prototype)===XRPose.prototype)+"/"+(Object.getPrototypeOf(MIDIMessageEvent.prototype)===Event.prototype));
 var gd=Object.getOwnPropertyDescriptor(globalThis,"USB");
 out.push("globalDesc:"+gd.enumerable+"/"+gd.writable+"/"+gd.configurable);
 var d=Object.getOwnPropertyDescriptor(USB.prototype,"getDevices");
 out.push("methodDesc:"+typeof d.value+"/"+d.enumerable+"/"+d.configurable+"/"+d.value.length+"/"+d.value.name);
 return out.join(";");
"##,
    ),
    (
        "navigator-surface",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 var pairs=[["usb",USB],["serial",Serial],["hid",HID],["bluetooth",Bluetooth],["contacts",ContactsManager],["xr",XRSystem],["ml",ML]];
 for(var i=0;i<pairs.length;i++){var v=navigator[pairs[i][0]];out.push(pairs[i][0]+":"+(v instanceof pairs[i][1])+"/"+Object.prototype.toString.call(v)+"/"+(v===navigator[pairs[i][0]])+"/"+navigator.hasOwnProperty(pairs[i][0]));}
 out.push("midiFn:"+typeof navigator.requestMIDIAccess+"/"+navigator.requestMIDIAccess.length+"/"+navigator.requestMIDIAccess.name+"/"+navigator.hasOwnProperty("requestMIDIAccess"));
 out.push("usbHandlers:"+navigator.usb.onconnect+"/"+navigator.usb.ondisconnect);
 out.push("btHandler:"+navigator.bluetooth.onadvertisementreceived);
 out.push("xrHandler:"+navigator.xr.ondevicechange);
 out.push("windowFns:"+typeof window.getScreenDetails+"/"+window.getScreenDetails.length+"/"+typeof window.queryLocalFonts+"/"+window.queryLocalFonts.length+"/"+typeof getScreenDetails+"/"+typeof queryLocalFonts);
 out.push("brand:"+t(function(){return Object.getOwnPropertyDescriptor(Navigator.prototype,"usb").get.call({});})+"|"+t(function(){return Navigator.prototype.requestMIDIAccess.call({});})+"|"+t(function(){return USB.prototype.getDevices.call({});})+"|"+t(function(){return Bluetooth.prototype.getAvailability.call({});}));
 return out.join(";");
"##,
    ),
    (
        "illegal-legal-ctors",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 var illegal=["MIDIAccess","MIDIPort","MIDIInput","USB","USBDevice","Serial","SerialPort","HID","HIDDevice","Bluetooth","BluetoothDevice","BluetoothUUID","ContactsManager","ScreenDetails","ScreenDetailed","FontData","XRSystem","XRSession","ML","MLContext","PressureRecord","MIDIInputMap","BluetoothManufacturerDataMap"];
 for(var i=0;i<illegal.length;i++){out.push(illegal[i]+":"+t(function(){return new globalThis[illegal[i]]();}));}
 var reader=new NDEFReader();
 out.push("ndefReader:"+(reader instanceof NDEFReader)+"/"+(reader instanceof EventTarget)+"/"+Object.prototype.toString.call(reader)+"/"+reader.onreading+"/"+reader.onreadingerror);
 out.push("ndefNoNew:"+t(function(){return NDEFReader();}));
 var rec=new NDEFRecord({recordType:"text",data:new Uint8Array([104,105]),encoding:"utf-8",lang:"en"});
 out.push("ndefRecord:"+[rec.recordType,rec.mediaType,rec.id,rec.encoding,rec.lang,rec.data instanceof DataView,rec.data.byteLength,rec.data.getUint8(0)].join("/"));
 var msg=new NDEFMessage({records:[rec,{recordType:"url",data:new Uint8Array([85])}]});
 out.push("ndefMessage:"+msg.records.length+"/"+msg.records[1].recordType+"/"+Object.isFrozen(msg.records));
 out.push("ndefValidate:"+t(function(){return new NDEFRecord({});})+"|"+t(function(){return new NDEFRecord({recordType:"text",data:{}});})+"|"+t(function(){return new NDEFMessage({});})+"|"+t(function(){return new NDEFMessage({records:[{}]});}));
 var po=new PressureObserver(function(){});
 out.push("pressure:"+(po instanceof PressureObserver)+"/"+Object.prototype.toString.call(po));
 out.push("pressureValidate:"+t(function(){return new PressureObserver();})+"|"+t(function(){return new PressureObserver(5);})+"|"+t(function(){po.observe("gpu");})+"|"+t(function(){po.unobserve("gpu");})+"|"+t(function(){return po.disconnect();return "ok";}));
 var xr=new XRRigidTransform({x:1,y:2,z:3});
 out.push("rigid:"+[xr.position.x,xr.position.y,xr.position.z,xr.orientation.w,xr.matrix.length,xr.matrix[12],xr.matrix[13],xr.matrix[15],xr.inverse.position.x,xr.inverse===xr.inverse,xr.inverse.inverse===xr].join("/"));
 out.push("mlBuilderValidate:"+t(function(){return new MLGraphBuilder({});})+"|"+t(function(){return MLGraphBuilder({});}));
 return out.join(";");
"##,
    ),
    (
        "validation-sync",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("usb:"+t(function(){navigator.usb.requestDevice();})+"|"+t(function(){navigator.usb.requestDevice({});})+"|"+t(function(){navigator.usb.requestDevice({filters:[]});})+"|"+t(function(){navigator.usb.requestDevice({filters:[{classCode:300}]});})+"|"+t(function(){navigator.usb.requestDevice(5);}));
 out.push("serial:"+t(function(){navigator.serial.requestPort({filters:[{usbVendorId:"x"}]});return "ok";})+"|"+t(function(){navigator.serial.requestPort(5);}));
 out.push("hid:"+t(function(){navigator.hid.requestDevice();})+"|"+t(function(){navigator.hid.requestDevice({});})+"|"+t(function(){navigator.hid.requestDevice({filters:"x"});}));
 out.push("bt:"+t(function(){navigator.bluetooth.requestDevice();})+"|"+t(function(){navigator.bluetooth.requestDevice({});})+"|"+t(function(){navigator.bluetooth.requestDevice({acceptAllDevices:true,filters:[{}]});})+"|"+t(function(){navigator.bluetooth.requestDevice({filters:[{}]});})+"|"+t(function(){navigator.bluetooth.requestDevice({filters:[{services:[]}]});})+"|"+t(function(){navigator.bluetooth.requestDevice({filters:[{services:["nope_service"]}]});})+"|"+t(function(){navigator.bluetooth.requestDevice({filters:[{namePrefix:""}]});}));
 out.push("midi:"+t(function(){navigator.requestMIDIAccess(5);}));
 out.push("contacts:"+t(function(){navigator.contacts.select(["bogus"]);})+"|"+t(function(){navigator.contacts.select("name");}));
 out.push("fonts:"+t(function(){queryLocalFonts({postscriptNames:"x"});}));
 out.push("xr:"+t(function(){navigator.xr.isSessionSupported("bogus");})+"|"+t(function(){navigator.xr.requestSession("bogus");})+"|"+t(function(){navigator.xr.requestSession("inline",{requiredFeatures:"x"});}));
 out.push("ml:"+t(function(){navigator.ml.createContext({deviceType:"bogus"});})+"|"+t(function(){navigator.ml.createContext({powerPreference:"bogus"});}));
 var reader=new NDEFReader();
 out.push("ndef:"+t(function(){reader.write(5);})+"|"+t(function(){reader.scan(5);}));
 return out.join(";");
"##,
    ),
    (
        "bluetooth-uuid",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 out.push("canonical:"+BluetoothUUID.canonicalUUID(0x180f)+"/"+BluetoothUUID.canonicalUUID(0x12345678)+"/"+BluetoothUUID.canonicalUUID("0000180F-0000-1000-8000-00805F9B34FB"));
 out.push("service:"+BluetoothUUID.getService("battery_service")+"/"+BluetoothUUID.getService("heart_rate")+"/"+BluetoothUUID.getService(0x180a));
 out.push("characteristic:"+BluetoothUUID.getCharacteristic("battery_level")+"/"+BluetoothUUID.getCharacteristic("heart_rate_measurement"));
 out.push("descriptor:"+BluetoothUUID.getDescriptor("client_characteristic_configuration"));
 out.push("bad:"+t(function(){return BluetoothUUID.getService("nope");})+"|"+t(function(){return BluetoothUUID.canonicalUUID("xyz");})+"|"+t(function(){return BluetoothUUID.canonicalUUID(-1);})+"|"+t(function(){return BluetoothUUID.getService();}));
 out.push("statics:"+typeof BluetoothUUID.getService+"/"+BluetoothUUID.getService.length+"/"+Object.getOwnPropertyNames(BluetoothUUID).sort().join(","));
 return out.join(";");
"##,
    ),
    (
        "events-legal",
        r##"
 function t(f){var r;try{r=f();}catch(e){r="throw:"+e.name+":"+e.message;}return r;}
 var out=[];
 var mm=new MIDIMessageEvent("midimessage",{data:[144,60,127],receivedTime:42});
 out.push("midiMsg:"+[mm.type,mm instanceof MIDIMessageEvent,mm instanceof Event,mm.data instanceof Uint8Array,mm.data.join(","),mm.receivedTime].join("/"));
 var empty=new MIDIMessageEvent("midimessage");
 out.push("midiMsgEmpty:"+empty.data+"/"+empty.receivedTime);
 out.push("midiConn:"+t(function(){return new MIDIConnectionEvent("statechange",{port:{}});})+"|"+new MIDIConnectionEvent("statechange").port);
 out.push("usbConn:"+t(function(){return new USBConnectionEvent("connect",{device:{}});})+"|"+new USBConnectionEvent("connect").device);
 var hidEv=new HIDInputReportEvent("inputreport",{reportId:3,data:new DataView(new ArrayBuffer(2))});
 out.push("hidReport:"+[hidEv.reportId,hidEv.device,hidEv.data.byteLength].join("/")+"|"+t(function(){return new HIDInputReportEvent("inputreport",{data:{}});}));
 var adv=new BluetoothAdvertisingEvent("advertisementreceived",{name:"x",rssi:-50,uuids:["0000180f-0000-1000-8000-00805f9b34fb"]});
 out.push("adv:"+[adv.name,adv.rssi,adv.txPower,adv.uuids.length,adv.device].join("/"));
 var ndef=new NDEFReadingEvent("reading",{serialNumber:"04:a3",message:{records:[{recordType:"text"}]}});
 out.push("ndefReading:"+[ndef.serialNumber,ndef.message instanceof NDEFMessage,ndef.message.records.length].join("/"));
 out.push("ndefReadingEmpty:"+new NDEFReadingEvent("reading").message.records.length);
 var xrEv=new XRInputSourcesChangeEvent("inputsourceschange",{added:[],removed:[]});
 out.push("xrChange:"+xrEv.added.length+"/"+xrEv.removed.length+"/"+xrEv.session);
 out.push("xrSessionEv:"+t(function(){return new XRSessionEvent("end",{session:{}});}));
 return out.join(";");
"##,
    ),
    (
        "subclass",
        r##"
 var out=[];
 class MyReader extends NDEFReader {}
 var r=new MyReader();
 out.push("reader:"+(r instanceof MyReader)+"/"+(r instanceof NDEFReader)+"/"+(r instanceof EventTarget));
 class MyRecord extends NDEFRecord {}
 var rec=new MyRecord({recordType:"text"});
 out.push("record:"+(rec instanceof MyRecord)+"/"+(rec instanceof NDEFRecord)+"/"+rec.recordType);
 class MyObserver extends PressureObserver {}
 var po=new MyObserver(function(){});
 out.push("observer:"+(po instanceof MyObserver)+"/"+(po instanceof PressureObserver));
 class MyMsg extends MIDIMessageEvent {}
 var mm=new MyMsg("midimessage",{data:[1,2]});
 out.push("msg:"+(mm instanceof MyMsg)+"/"+(mm instanceof MIDIMessageEvent)+"/"+mm.data.join(","));
 class MyTransform extends XRRigidTransform {}
 var tr=new MyTransform({x:5});
 out.push("transform:"+(tr instanceof MyTransform)+"/"+(tr instanceof XRRigidTransform)+"/"+tr.position.x);
 return out.join(";");
"##,
    ),
];

const DIFF_ASYNC_SCRIPTS: &[(&str, &str)] = &[
    (
        "honest-grants",
        r##"
 function show(label,p){p.then(function(r){out.push(label+":resolve:"+String(r));},function(e){out.push(label+":reject:"+e.name+":"+e.message);});}
 show("midi",navigator.requestMIDIAccess());
 show("midiSysex",navigator.requestMIDIAccess({sysex:true}));
 show("usb",navigator.usb.requestDevice({filters:[{vendorId:0x1234}]}));
 show("serial",navigator.serial.requestPort());
 show("serialFilter",navigator.serial.requestPort({filters:[{usbVendorId:0x1234,usbProductId:0x5678}]}));
 show("bt",navigator.bluetooth.requestDevice({acceptAllDevices:true,optionalServices:["battery_service"]}));
 show("btFilter",navigator.bluetooth.requestDevice({filters:[{services:["heart_rate"]}]}));
 show("btScan",navigator.bluetooth.requestLEScan({acceptAllAdvertisements:true}));
 show("contacts",navigator.contacts.select(["name","email"],{multiple:true}));
 show("screens",getScreenDetails());
 show("fonts",queryLocalFonts());
 show("fontsNamed",queryLocalFonts({postscriptNames:["ArialMT"]}));
"##,
    ),
    (
        "empty-and-availability",
        r##"
 function show(label,p){p.then(function(r){out.push(label+":"+JSON.stringify(r));},function(e){out.push(label+":reject:"+e.name);});}
 show("usbDevices",navigator.usb.getDevices());
 show("serialPorts",navigator.serial.getPorts());
 show("hidDevices",navigator.hid.getDevices());
 show("hidRequest",navigator.hid.requestDevice({filters:[{vendorId:0x1234}]}));
 show("hidRequestAll",navigator.hid.requestDevice({filters:[]}));
 show("btAvailability",navigator.bluetooth.getAvailability());
 show("btDevices",navigator.bluetooth.getDevices());
 show("contactProps",navigator.contacts.getProperties());
 show("xrInline",navigator.xr.isSessionSupported("inline"));
 show("xrVr",navigator.xr.isSessionSupported("immersive-vr"));
 show("xrAr",navigator.xr.isSessionSupported("immersive-ar"));
"##,
    ),
    (
        "permissions-consistency",
        r##"
 var names=["midi","nfc","bluetooth","window-management","local-fonts","xr-spatial-tracking"];
 names.forEach(function(name){
   navigator.permissions.query({name:name}).then(function(status){
     out.push(name+":"+status.state+"/"+status.name+"/"+(status instanceof PermissionStatus));
   },function(e){out.push(name+":reject:"+e.name);});
 });
 navigator.permissions.query({name:"midi",sysex:true}).then(function(status){
   out.push("midi-sysex:"+status.state);
 });
"##,
    ),
    (
        "ndef-xr-ml-pressure",
        r##"
 function show(label,p){p.then(function(r){out.push(label+":resolve:"+String(r));},function(e){out.push(label+":reject:"+e.name+":"+e.message);});}
 var reader=new NDEFReader();
 show("scan",reader.scan());
 show("writeText",reader.write("hello"));
 show("writeMsg",reader.write({records:[{recordType:"text",data:new Uint8Array([104])}]}));
 show("makeReadOnly",reader.makeReadOnly());
 show("xrSession",navigator.xr.requestSession("immersive-vr",{optionalFeatures:["local-floor"]}));
 show("mlContext",navigator.ml.createContext({deviceType:"cpu"}));
 show("mlDefault",navigator.ml.createContext());
 var po=new PressureObserver(function(records){out.push("pressureCallback:"+records.length);});
 show("pressureObserve",po.observe("cpu",{sampleInterval:1000}));
"##,
    ),
];

const WORKER_SCRIPT: &str = r##"
onmessage = function (e) {
  var out = [];
  var names = ["MIDIAccess","MIDIPort","USB","USBDevice","Serial","SerialPort","HID","HIDDevice","Bluetooth","BluetoothDevice","BluetoothUUID","NDEFReader","ContactsManager","ScreenDetails","FontData","XRSystem","XRSession","PressureObserver","PressureRecord","getScreenDetails","queryLocalFonts","ML","MLContext","MLGraph","MLGraphBuilder","MLOperand","MLTensor"];
  for (var i = 0; i < names.length; i++) {
    out.push(names[i] + "=" + typeof globalThis[names[i]]);
  }
  out.push("navUsb=" + typeof navigator.usb);
  out.push("navSerial=" + typeof navigator.serial);
  out.push("navHid=" + typeof navigator.hid);
  out.push("navBluetooth=" + typeof navigator.bluetooth);
  out.push("navContacts=" + typeof navigator.contacts);
  out.push("navXr=" + typeof navigator.xr);
  out.push("navMidi=" + typeof navigator.requestMIDIAccess);
  out.push("navMl=" + typeof navigator.ml + "/" +
    (navigator.ml instanceof ML) + "/" +
    Object.prototype.toString.call(navigator.ml));
  navigator.ml.createContext().then(function () {
    out.push("mlContext=resolve");
    postMessage(out.join("\n"));
  }, function (err) {
    out.push("mlContext=reject:" + err.name);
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
fn devices_differential() {
    let (_guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, DIFF_SCRIPTS, 0);
    report("sync", DIFF_SCRIPTS.len(), &mismatches);
}

#[test]
fn devices_async_differential() {
    let (_guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, DIFF_ASYNC_SCRIPTS, 1);
    report("async", DIFF_ASYNC_SCRIPTS.len(), &mismatches);
}

#[test]
fn devices_worker_differential() {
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
    eprintln!("devices worker: 1/1 identical");
}

#[test]
fn devices_reset_restores_shape() {
    let (_guard, mut realm) = realm();
    // First run mints a pressure observer + NDEF
    // reader; reset (tok) / fresh tab (QuickJS) must
    // give identical shape again.
    let script = r##"
 var out=[];
 var po=new PressureObserver(function(){});
 var reader=new NDEFReader();
 out.push(typeof USB+"/"+typeof navigator.usb+"/"+(navigator.usb instanceof USB)+"/"+(po instanceof PressureObserver)+"/"+(reader instanceof NDEFReader)+"/"+PressureObserver.knownSources.join(","));
 return out.join(";");
"##;
    let quick = diff_quick(script);
    let tok = diff_tok(&mut realm, script);
    assert_eq!(quick, tok);
    let tok2 = diff_tok(&mut realm, script);
    assert_eq!(quick, tok2);
    eprintln!("devices reset: 1/1 identical");
}
