// Devices family (round R20, Erin 2026-12-18
// "continue to do rounds and rounds of js api's";
// beyond-100 list in tok-js/docs/WEB-API-NEXT.md).
// One shared family file run verbatim in both engines
// (QuickJS via api178.rs after webcodecs_family.js;
// tok-js prelude parts 38/39/40 split at the markers
// below for bytecode budget, helpers imported from
// R12 __plutoFamilyHelpers + R16 __plutoTailHelpers).
//
// APIs: Web MIDI (navigator.requestMIDIAccess,
// MIDIAccess/MIDIInputMap/MIDIOutputMap/MIDIPort/
// MIDIInput/MIDIOutput/MIDIMessageEvent/
// MIDIConnectionEvent), WebUSB (navigator.usb, USB/
// USBDevice/USBConfiguration/USBInterface/
// USBAlternateInterface/USBEndpoint + transfer
// results + USBConnectionEvent), Web Serial
// (navigator.serial, Serial/SerialPort), WebHID
// (navigator.hid, HID/HIDDevice + report/connection
// events), Web Bluetooth (navigator.bluetooth,
// Bluetooth/BluetoothDevice/GATT server/service/
// characteristic/descriptor/properties, advertising
// event + data maps, BluetoothLEScan, BluetoothUUID),
// Web NFC (NDEFReader/NDEFMessage/NDEFRecord/
// NDEFReadingEvent), Contact Picker
// (navigator.contacts/ContactsManager), Window
// Management (getScreenDetails, ScreenDetails/
// ScreenDetailed), Local Font Access
// (queryLocalFonts/FontData), WebXR (navigator.xr/
// XRSystem + session/frame/pose/input shape), WebNN
// (navigator.ml/ML/MLContext/MLGraphBuilder/MLGraph/
// MLOperand/MLTensor), Compute Pressure
// (PressureObserver/PressureRecord).
//
// Host probe (2026-12-18, sandbox): no /dev/bus/usb,
// no ttyUSB/ttyACM, no hidraw, no /dev/snd, no
// /dev/input, no /sys/class/bluetooth or nfc — and
// Pluto has no device-chooser or permission-prompt UI
// anywhere, so even on a host with devices a page
// must not be granted one silently. Fonts exist on
// the host but enumerating them without the
// local-fonts permission UI would be a fingerprinting
// leak, so queryLocalFonts denies too.
//
// HONESTY RULE: shape + validation are real and
// differential-proven; every grant path fails the
// way the spec fails it without a device/chooser:
// requestMIDIAccess/scan/write/select/
// getScreenDetails/queryLocalFonts reject
// NotAllowedError (matching the R12 permissions
// registry: midi/nfc/window-management/local-fonts/
// bluetooth/xr-spatial-tracking all query "denied"),
// USB/Serial/Bluetooth choosers reject
// NotFoundError (the user-cancelled/no-device
// outcome), HID requestDevice resolves [] (its
// spec cancel outcome), getDevices/getPorts resolve
// [], getAvailability resolves false,
// isSessionSupported resolves false, XR/ML/pressure
// creation rejects NotSupportedError. No fake device
// object is ever minted for page code; device
// interface instances are unreachable until a real
// host + chooser lands, at which point the slot
// defaults below are where it wires in.
(function () {
  "use strict";
  var G = globalThis;
  var realmKind = typeof G.__pluto_realm === "string"
    ? G.__pluto_realm : "page";
  var isPage = realmKind === "page";
  var H = G.__plutoFamilyHelpers;
  var T = G.__plutoTailHelpers;
  var defGlobal = H.defGlobal;
  var finishCtor = H.finishCtor;
  var illegalCtor = H.illegalCtor;
  var defGetter = H.defGetter;
  var defAccessor = H.defAccessor;
  var defMethod = H.defMethod, defConst = H.defConst;
  var domError = H.domError, domString = H.domString;
  var requireNew = H.requireNew;
  var brandError = H.brandError;
  var fixHasInstance = H.fixHasInstance;
  var chainCtor = H.chainCtor;
  var defEventMethods = H.defEventMethods;
  var defHandler = H.defHandler, newSlot = H.newSlot;
  var slotGetter = H.slotGetter;
  var EventTargetProto = H.EventTargetProto;
  var eventCtor = T.eventCtor, bytesOf = T.bytesOf;
  void defConst;

  // Shared state across the split parts: instances
  // and ifaces the navigator/worker tail needs.
  var D = { live: [] };
  function deleteGlobals(names) {
    names.forEach(function (name) {
      try { delete G[name]; } catch (e) { /* locked */ }
    });
  }
  function isObject(v) {
    return !!v && (typeof v === "object" ||
      typeof v === "function");
  }
  // WebIDL dictionary argument: undefined/null become
  // {} for optional dictionaries; a primitive throws.
  function dictArg(value, iface, member, required) {
    if (value === undefined || value === null) {
      if (required) {
        throw new TypeError("Failed to execute '" +
          member + "' on '" + iface +
          "': parameter 1 is not of type 'object'.");
      }
      return {};
    }
    if (!isObject(value)) {
      throw new TypeError("Failed to execute '" +
        member + "' on '" + iface +
        "': parameter 1 is not of type 'object'.");
    }
    return value;
  }
  function seqArg(value, iface, member, field) {
    if (!value || typeof value !== "object" ||
        typeof value.length !== "number") {
      throw new TypeError("Failed to execute '" +
        member + "' on '" + iface + "': member " +
        field + " is not a sequence.");
    }
    var out = [];
    for (var i = 0; i < value.length; i++) {
      out.push(value[i]);
    }
    return out;
  }
  function ushortField(dict, field, iface) {
    if (dict[field] === undefined) return undefined;
    var n = Number(dict[field]);
    if (!isFinite(n)) {
      throw new TypeError("Failed to execute on '" +
        iface + "': member " + field +
        " is not a valid unsigned short.");
    }
    n = Math.trunc(n) % 65536;
    return n < 0 ? n + 65536 : n;
  }
  function ulongField(dict, field, iface) {
    if (dict[field] === undefined) return undefined;
    var n = Number(dict[field]);
    if (!isFinite(n)) {
      throw new TypeError("Failed to execute on '" +
        iface + "': member " + field +
        " is not a valid unsigned long.");
    }
    n = Math.trunc(n) % 4294967296;
    return n < 0 ? n + 4294967296 : n;
  }
  function enumField(dict, field, values, fallback,
                     iface) {
    if (dict[field] === undefined) return fallback;
    var v = domString(dict[field]);
    if (values.indexOf(v) < 0) {
      throw new TypeError("Failed to execute on '" +
        iface + "': The provided value '" + v +
        "' is not a valid enum value for " + field +
        ".");
    }
    return v;
  }
  function denied(what) {
    return Promise.reject(domError("NotAllowedError",
      what + " is not available: Pluto has no " +
      "permission prompt or device host for it, and " +
      "the permission is denied"));
  }
  function notFound(what) {
    return Promise.reject(domError("NotFoundError",
      "No " + what + " selected: Pluto has no device " +
      "chooser or device host in this build"));
  }
  function unsupported(what) {
    return Promise.reject(domError(
      "NotSupportedError",
      what + " is not supported: no host backend " +
      "in this build"));
  }
  // Generic interface: illegal ctor unless
  // opts.legal (ctor length) with opts.init(slot,
  // args, self); opts.et adds EventTarget chain +
  // listener plumbing; opts.parentProto/parentCtor
  // for subclass interfaces (MIDIPort children,
  // ScreenDetailed, XRReferenceSpace...).
  function defIface(name, fields, opts) {
    opts = opts || {};
    var proto = Object.create(opts.parentProto ||
      (opts.et ? EventTargetProto : Object.prototype));
    var slots = new WeakMap();
    var slotFn = slotGetter(slots, name);
    (fields || []).forEach(function (field) {
      defGetter(proto, field, function () {
        return slotFn(this, field)[field];
      });
    });
    var ctor;
    if (opts.legal !== undefined) {
      ctor = function () {
        requireNew(this, ctor, name);
        var slot = newSlot({});
        slots.set(this, slot);
        if (opts.init) opts.init(slot, arguments, this);
        return this;
      };
      finishCtor(ctor, name, opts.legal, proto);
    } else {
      ctor = illegalCtor(name, proto);
    }
    if (opts.parentCtor) chainCtor(ctor, opts.parentCtor);
    else if (opts.et &&
             typeof G.EventTarget === "function") {
      chainCtor(ctor, G.EventTarget);
    } else fixHasInstance(ctor);
    if (opts.et) defEventMethods(proto, name, slotFn);
    defGlobal(name, ctor);
    return { proto: proto, ctor: ctor, slots: slots,
      slot: slotFn, name: name,
      make: function (values) {
        var obj = Object.create(proto);
        slots.set(obj, newSlot(values || {}));
        return obj;
      } };
  }
  function addMethods(iface, methods) {
    methods.forEach(function (m) {
      defMethod(iface.proto, m[0], m[2], m[1]);
    });
  }
  function addHandlers(iface, props) {
    props.forEach(function (prop) {
      defHandler(iface.proto, iface.slot, prop);
    });
  }
  // Async device operation on an unreachable device
  // instance: brand-check, then honest rejection.
  function deviceOp(iface, member, what) {
    return function () {
      iface.slot(this, member);
      return unsupported(what || (iface.name + "." +
        member));
    };
  }
  function deviceOps(iface, names, length) {
    names.forEach(function (name) {
      defMethod(iface.proto, name,
        deviceOp(iface, name), length || 0);
    });
  }
  // Readonly maplike shape (MIDIInputMap etc): size +
  // get/has/keys/values/entries/forEach + iterator,
  // backed by slot.map (always empty until a host
  // mints entries).
  function maplike(iface) {
    defGetter(iface.proto, "size", function () {
      return iface.slot(this, "size").map.size;
    });
    defMethod(iface.proto, "get", function (key) {
      return iface.slot(this, "get").map.get(
        domString(key));
    }, 1);
    defMethod(iface.proto, "has", function (key) {
      return iface.slot(this, "has").map.has(
        domString(key));
    }, 1);
    ["keys", "values", "entries"].forEach(
      function (name) {
        defMethod(iface.proto, name, function () {
          return iface.slot(this, name).map[name]();
        }, 0);
      });
    defMethod(iface.proto, "forEach",
      function (fn, thisArg) {
        var slot = iface.slot(this, "forEach");
        if (typeof fn !== "function") {
          throw new TypeError(iface.name +
            ".forEach: parameter 1 is not a function");
        }
        slot.map.forEach(function (v, k) {
          fn.call(thisArg, v, k, this);
        }, this);
        return undefined;
      }, 1);
    try {
      Object.defineProperty(iface.proto,
        Symbol.iterator, {
          value: function () {
            return iface.slot(this, "entries")
              .map.entries();
          },
          writable: true, configurable: true
        });
    } catch (e) { /* no Symbol.iterator */ }
  }

  // ---------- Web MIDI ----------
  var midiInputMapI = defIface("MIDIInputMap", []);
  maplike(midiInputMapI);
  var midiOutputMapI = defIface("MIDIOutputMap", []);
  maplike(midiOutputMapI);
  var midiAccessI = defIface("MIDIAccess",
    ["inputs", "outputs", "sysexEnabled"],
    { et: true });
  addHandlers(midiAccessI, ["onstatechange"]);
  var midiPortI = defIface("MIDIPort",
    ["id", "manufacturer", "name", "type", "version",
     "state", "connection"], { et: true });
  addHandlers(midiPortI, ["onstatechange"]);
  addMethods(midiPortI, [
    ["open", 0, deviceOp(midiPortI, "open")],
    ["close", 0, deviceOp(midiPortI, "close")]
  ]);
  var midiInputI = defIface("MIDIInput", [], {
    et: true, parentProto: midiPortI.proto,
    parentCtor: midiPortI.ctor });
  addHandlers(midiInputI, ["onmidimessage"]);
  var midiOutputI = defIface("MIDIOutput", [], {
    et: true, parentProto: midiPortI.proto,
    parentCtor: midiPortI.ctor });
  addMethods(midiOutputI, [
    ["send", 1, function (data, timestamp) {
      midiOutputI.slot(this, "send");
      var bytes = bytesOf(data);
      if (!bytes && !(data &&
          typeof data.length === "number")) {
        throw new TypeError("MIDIOutput.send: " +
          "parameter 1 is not a sequence of octets");
      }
      void timestamp;
      throw domError("InvalidStateError",
        "MIDIOutput.send: the port is not open and " +
        "no MIDI host exists in this build");
    }],
    ["clear", 0, function () {
      midiOutputI.slot(this, "clear");
      return undefined;
    }]
  ]);
  eventCtor("MIDIMessageEvent", "Event", [
    ["data", function (v) {
      var bytes = bytesOf(v);
      if (bytes) return new Uint8Array(bytes);
      if (v && typeof v.length === "number") {
        var out = new Uint8Array(v.length);
        for (var i = 0; i < v.length; i++) {
          out[i] = Number(v[i]) & 255;
        }
        return out;
      }
      throw new TypeError("MIDIMessageEvent: data " +
        "is not a sequence of octets");
    }, null],
    ["receivedTime", function (v) {
      return Number(v);
    }, 0]
  ]);
  eventCtor("MIDIConnectionEvent", "Event", [
    ["port", function (v) { return v; }, null]
  ], function (slot) {
    if (slot.port !== null &&
        !(slot.port instanceof midiPortI.ctor)) {
      throw new TypeError("MIDIConnectionEvent: " +
        "port is not a MIDIPort");
    }
  });
  D.requestMIDIAccess = function (options) {
    var dict = dictArg(options, "Navigator",
      "requestMIDIAccess", false);
    void !!dict.sysex;
    return denied("Web MIDI access");
  };

  // ---------- WebUSB ----------
  var usbEndpointI = defIface("USBEndpoint",
    ["endpointNumber", "direction", "type",
     "packetSize"]);
  var usbAlternateI = defIface("USBAlternateInterface",
    ["alternateSetting", "interfaceClass",
     "interfaceSubclass", "interfaceProtocol",
     "interfaceName", "endpoints"]);
  var usbInterfaceI = defIface("USBInterface",
    ["interfaceNumber", "alternate", "alternates",
     "claimed"]);
  var usbConfigI = defIface("USBConfiguration",
    ["configurationValue", "configurationName",
     "interfaces"]);
  var usbInResultI = defIface("USBInTransferResult",
    ["data", "status"]);
  var usbOutResultI = defIface("USBOutTransferResult",
    ["bytesWritten", "status"]);
  var usbIsoInPacketI = defIface(
    "USBIsochronousInTransferPacket", ["data",
    "status"]);
  var usbIsoOutPacketI = defIface(
    "USBIsochronousOutTransferPacket",
    ["bytesWritten", "status"]);
  var usbIsoInResultI = defIface(
    "USBIsochronousInTransferResult", ["data",
    "packets"]);
  var usbIsoOutResultI = defIface(
    "USBIsochronousOutTransferResult", ["packets"]);
  void usbEndpointI; void usbAlternateI;
  void usbInterfaceI; void usbConfigI;
  void usbInResultI; void usbOutResultI;
  void usbIsoInPacketI; void usbIsoOutPacketI;
  void usbIsoInResultI; void usbIsoOutResultI;
  var usbDeviceI = defIface("USBDevice",
    ["usbVersionMajor", "usbVersionMinor",
     "usbVersionSubminor", "deviceClass",
     "deviceSubclass", "deviceProtocol",
     "vendorId", "productId", "deviceVersionMajor",
     "deviceVersionMinor", "deviceVersionSubminor",
     "manufacturerName", "productName",
     "serialNumber", "configuration",
     "configurations", "opened"], { et: true });
  deviceOps(usbDeviceI, ["open", "close", "forget",
    "reset"], 0);
  deviceOps(usbDeviceI, ["selectConfiguration",
    "claimInterface", "releaseInterface",
    "selectAlternateInterface", "clearHalt"], 1);
  deviceOps(usbDeviceI, ["controlTransferIn",
    "controlTransferOut", "transferIn", "transferOut",
    "isochronousTransferIn",
    "isochronousTransferOut"], 2);
  var usbI = defIface("USB", [], { et: true });
  addHandlers(usbI, ["onconnect", "ondisconnect"]);
  addMethods(usbI, [
    ["getDevices", 0, function () {
      usbI.slot(this, "getDevices");
      return Promise.resolve([]);
    }],
    ["requestDevice", 1, function (options) {
      usbI.slot(this, "requestDevice");
      var dict = dictArg(options, "USB",
        "requestDevice", true);
      if (dict.filters === undefined) {
        throw new TypeError("Failed to execute " +
          "'requestDevice' on 'USB': member filters " +
          "is required.");
      }
      var filters = seqArg(dict.filters, "USB",
        "requestDevice", "filters");
      if (!filters.length) {
        throw new TypeError("Failed to execute " +
          "'requestDevice' on 'USB': filters must " +
          "not be empty.");
      }
      filters.forEach(function (filter) {
        var f = dictArg(filter, "USB",
          "requestDevice", true);
        ["vendorId", "productId"].forEach(
          function (field) {
            ushortField(f, field, "USB");
          });
        ["classCode", "subclassCode",
         "protocolCode"].forEach(function (field) {
          var v = ushortField(f, field, "USB");
          if (v !== undefined && v > 255) {
            throw new TypeError("Failed to " +
              "execute 'requestDevice' on 'USB': " +
              "member " + field +
              " is not a valid octet.");
          }
        });
        if (f.serialNumber !== undefined) {
          domString(f.serialNumber);
        }
      });
      if (dict.exclusionFilters !== undefined) {
        seqArg(dict.exclusionFilters, "USB",
          "requestDevice", "exclusionFilters");
      }
      return notFound("USB device");
    }]
  ]);
  eventCtor("USBConnectionEvent", "Event", [
    ["device", function (v) { return v; }, null]
  ], function (slot) {
    if (slot.device !== null &&
        !(slot.device instanceof usbDeviceI.ctor)) {
      throw new TypeError("USBConnectionEvent: " +
        "device is not a USBDevice");
    }
  });
  D.usbInstance = usbI.make({});
  // === DEVICES SPLIT 1 (build.rs splits here) ===

  // ---------- Web Serial ----------
  var serialPortI = defIface("SerialPort",
    ["readable", "writable"], { et: true });
  addHandlers(serialPortI, ["onconnect",
    "ondisconnect"]);
  addMethods(serialPortI, [
    ["open", 1, function (options) {
      serialPortI.slot(this, "open");
      var dict = dictArg(options, "SerialPort",
        "open", true);
      if (dict.baudRate === undefined) {
        throw new TypeError("Failed to execute " +
          "'open' on 'SerialPort': member baudRate " +
          "is required.");
      }
      var baud = ulongField(dict, "baudRate",
        "SerialPort");
      if (!baud) {
        throw new TypeError("Failed to execute " +
          "'open' on 'SerialPort': baudRate must " +
          "not be 0.");
      }
      enumField(dict, "parity", ["none", "even",
        "odd"], "none", "SerialPort");
      enumField(dict, "flowControl", ["none",
        "hardware"], "none", "SerialPort");
      return unsupported("SerialPort.open");
    }],
    ["close", 0, deviceOp(serialPortI, "close")],
    ["forget", 0, deviceOp(serialPortI, "forget")],
    ["getInfo", 0, function () {
      var slot = serialPortI.slot(this, "getInfo");
      return { usbVendorId: slot.usbVendorId,
        usbProductId: slot.usbProductId };
    }],
    ["setSignals", 0, function (signals) {
      serialPortI.slot(this, "setSignals");
      dictArg(signals, "SerialPort", "setSignals",
        false);
      return unsupported("SerialPort.setSignals");
    }],
    ["getSignals", 0, deviceOp(serialPortI,
      "getSignals")]
  ]);
  var serialI = defIface("Serial", [], { et: true });
  addHandlers(serialI, ["onconnect",
    "ondisconnect"]);
  addMethods(serialI, [
    ["getPorts", 0, function () {
      serialI.slot(this, "getPorts");
      return Promise.resolve([]);
    }],
    ["requestPort", 0, function (options) {
      serialI.slot(this, "requestPort");
      var dict = dictArg(options, "Serial",
        "requestPort", false);
      if (dict.filters !== undefined) {
        seqArg(dict.filters, "Serial", "requestPort",
          "filters").forEach(function (filter) {
          var f = dictArg(filter, "Serial",
            "requestPort", true);
          ushortField(f, "usbVendorId", "Serial");
          ushortField(f, "usbProductId", "Serial");
        });
      }
      return notFound("serial port");
    }]
  ]);
  D.serialInstance = serialI.make({});

  // ---------- WebHID ----------
  var hidDeviceI = defIface("HIDDevice",
    ["opened", "vendorId", "productId",
     "productName", "collections"], { et: true });
  addHandlers(hidDeviceI, ["oninputreport"]);
  deviceOps(hidDeviceI, ["open", "close",
    "forget"], 0);
  deviceOps(hidDeviceI, ["receiveFeatureReport"], 1);
  deviceOps(hidDeviceI, ["sendReport",
    "sendFeatureReport"], 2);
  var hidI = defIface("HID", [], { et: true });
  addHandlers(hidI, ["onconnect", "ondisconnect"]);
  function hidFilters(options, member) {
    var dict = dictArg(options, "HID", member, true);
    if (dict.filters === undefined) {
      throw new TypeError("Failed to execute '" +
        member + "' on 'HID': member filters is " +
        "required.");
    }
    seqArg(dict.filters, "HID", member, "filters")
      .forEach(function (filter) {
        var f = dictArg(filter, "HID", member, true);
        ["vendorId", "productId", "usagePage",
         "usage"].forEach(function (field) {
          ushortField(f, field, "HID");
        });
      });
    if (dict.exclusionFilters !== undefined) {
      seqArg(dict.exclusionFilters, "HID", member,
        "exclusionFilters");
    }
    return dict;
  }
  addMethods(hidI, [
    ["getDevices", 0, function () {
      hidI.slot(this, "getDevices");
      return Promise.resolve([]);
    }],
    ["requestDevice", 1, function (options) {
      hidI.slot(this, "requestDevice");
      hidFilters(options, "requestDevice");
      // Spec cancel outcome is an empty sequence;
      // with no chooser/host that is the honest
      // answer, never a fake device.
      return Promise.resolve([]);
    }]
  ]);
  eventCtor("HIDInputReportEvent", "Event", [
    ["device", function (v) { return v; }, null],
    ["reportId", function (v) {
      var n = Number(v);
      return isFinite(n) ? Math.trunc(n) & 255 : 0;
    }, 0],
    ["data", function (v) { return v; }, null]
  ], function (slot) {
    if (slot.device !== null &&
        !(slot.device instanceof hidDeviceI.ctor)) {
      throw new TypeError("HIDInputReportEvent: " +
        "device is not a HIDDevice");
    }
    if (slot.data !== null &&
        !(slot.data instanceof G.DataView)) {
      throw new TypeError("HIDInputReportEvent: " +
        "data is not a DataView");
    }
  });
  eventCtor("HIDConnectionEvent", "Event", [
    ["device", function (v) { return v; }, null]
  ], function (slot) {
    if (slot.device !== null &&
        !(slot.device instanceof hidDeviceI.ctor)) {
      throw new TypeError("HIDConnectionEvent: " +
        "device is not a HIDDevice");
    }
  });
  D.hidInstance = hidI.make({});

  // ---------- Web Bluetooth ----------
  var btPropsI = defIface(
    "BluetoothCharacteristicProperties",
    ["broadcast", "read", "writeWithoutResponse",
     "write", "notify", "indicate",
     "authenticatedSignedWrites", "reliableWrite",
     "writableAuxiliaries"]);
  var btDescriptorI = defIface(
    "BluetoothRemoteGATTDescriptor",
    ["characteristic", "uuid", "value"]);
  deviceOps(btDescriptorI, ["readValue"], 0);
  deviceOps(btDescriptorI, ["writeValue"], 1);
  var btCharacteristicI = defIface(
    "BluetoothRemoteGATTCharacteristic",
    ["service", "uuid", "properties", "value"],
    { et: true });
  addHandlers(btCharacteristicI,
    ["oncharacteristicvaluechanged"]);
  deviceOps(btCharacteristicI, ["readValue",
    "startNotifications", "stopNotifications"], 0);
  deviceOps(btCharacteristicI, ["writeValue",
    "writeValueWithResponse",
    "writeValueWithoutResponse", "getDescriptor",
    "getDescriptors"], 1);
  var btServiceI = defIface(
    "BluetoothRemoteGATTService",
    ["device", "isPrimary", "uuid"]);
  deviceOps(btServiceI, ["getCharacteristic",
    "getCharacteristics", "getIncludedService",
    "getIncludedServices"], 1);
  var btServerI = defIface(
    "BluetoothRemoteGATTServer",
    ["device", "connected"]);
  addMethods(btServerI, [
    ["connect", 0, deviceOp(btServerI, "connect")],
    ["disconnect", 0, function () {
      btServerI.slot(this, "disconnect");
      return undefined;
    }],
    ["getPrimaryService", 1,
      deviceOp(btServerI, "getPrimaryService")],
    ["getPrimaryServices", 0,
      deviceOp(btServerI, "getPrimaryServices")]
  ]);
  var btDeviceI = defIface("BluetoothDevice",
    ["id", "name", "gatt"], { et: true });
  addHandlers(btDeviceI, ["onadvertisementreceived",
    "ongattserverdisconnected"]);
  deviceOps(btDeviceI, ["watchAdvertisements",
    "forget"], 0);
  var btManufacturerMapI = defIface(
    "BluetoothManufacturerDataMap", []);
  maplike(btManufacturerMapI);
  var btServiceDataMapI = defIface(
    "BluetoothServiceDataMap", []);
  maplike(btServiceDataMapI);
  eventCtor("BluetoothAdvertisingEvent", "Event", [
    ["device", function (v) { return v; }, null],
    ["uuids", function (v) {
      return seqArg(v, "BluetoothAdvertisingEvent",
        "constructor", "uuids").map(function (u) {
        return domString(u);
      });
    }, []],
    ["manufacturerData", function (v) { return v; },
     null],
    ["serviceData", function (v) { return v; },
     null],
    ["name", function (v) {
      return v === null ? null : domString(v);
    }, null],
    ["txPower", function (v) {
      return v === null ? null : Number(v);
    }, null],
    ["rssi", function (v) {
      return v === null ? null : Number(v);
    }, null],
    ["appearance", function (v) {
      return v === null ? null : Number(v);
    }, null]
  ], function (slot) {
    if (slot.device !== null &&
        !(slot.device instanceof btDeviceI.ctor)) {
      throw new TypeError(
        "BluetoothAdvertisingEvent: device is " +
        "not a BluetoothDevice");
    }
  });
  var btScanI = defIface("BluetoothLEScan",
    ["active"]);
  addMethods(btScanI, [
    ["stop", 0, function () {
      var slot = btScanI.slot(this, "stop");
      slot.active = false;
      return undefined;
    }]
  ]);
  // BluetoothUUID: static alias resolution, real
  // canonicalisation for numeric aliases and the
  // common named services/characteristics/
  // descriptors; unknown names throw SyntaxError
  // per spec.
  var BT_ALIASES = {
    service: {
      "generic_access": 0x1800,
      "generic_attribute": 0x1801,
      "immediate_alert": 0x1802,
      "link_loss": 0x1803, "tx_power": 0x1804,
      "current_time": 0x1805,
      "reference_time_update": 0x1806,
      "next_dst_change": 0x1807,
      "glucose": 0x1808,
      "health_thermometer": 0x1809,
      "device_information": 0x180a,
      "heart_rate": 0x180d,
      "phone_alert_status": 0x180e,
      "battery_service": 0x180f,
      "blood_pressure": 0x1810,
      "alert_notification": 0x1811,
      "human_interface_device": 0x1812,
      "scan_parameters": 0x1813,
      "running_speed_and_cadence": 0x1814,
      "automation_io": 0x1815,
      "cycling_speed_and_cadence": 0x1816,
      "cycling_power": 0x1818,
      "location_and_navigation": 0x1819,
      "environmental_sensing": 0x181a,
      "body_composition": 0x181b,
      "user_data": 0x181c,
      "weight_scale": 0x181d,
      "bond_management": 0x181e,
      "continuous_glucose_monitoring": 0x181f,
      "internet_protocol_support": 0x1820,
      "indoor_positioning": 0x1821,
      "pulse_oximeter": 0x1822,
      "http_proxy": 0x1823,
      "transport_discovery": 0x1824,
      "object_transfer": 0x1825,
      "fitness_machine": 0x1826,
      "mesh_provisioning": 0x1827,
      "mesh_proxy": 0x1828,
      "reconnection_configuration": 0x1829
    },
    characteristic: {
      "device_name": 0x2a00, "appearance": 0x2a01,
      "peripheral_privacy_flag": 0x2a02,
      "reconnection_address": 0x2a03,
      "peripheral_preferred_connection_parameters":
        0x2a04,
      "service_changed": 0x2a05,
      "alert_level": 0x2a06,
      "tx_power_level": 0x2a07,
      "date_time": 0x2a08,
      "day_of_week": 0x2a09,
      "day_date_time": 0x2a0a,
      "exact_time_256": 0x2a0c,
      "dst_offset": 0x2a0d,
      "time_zone": 0x2a0e,
      "local_time_information": 0x2a0f,
      "time_with_dst": 0x2a11,
      "time_accuracy": 0x2a12,
      "time_source": 0x2a13,
      "reference_time_information": 0x2a14,
      "time_update_control_point": 0x2a16,
      "time_update_state": 0x2a17,
      "glucose_measurement": 0x2a18,
      "battery_level": 0x2a19,
      "temperature_measurement": 0x2a1c,
      "temperature_type": 0x2a1d,
      "intermediate_temperature": 0x2a1e,
      "measurement_interval": 0x2a21,
      "boot_keyboard_input_report": 0x2a22,
      "system_id": 0x2a23,
      "model_number_string": 0x2a24,
      "serial_number_string": 0x2a25,
      "firmware_revision_string": 0x2a26,
      "hardware_revision_string": 0x2a27,
      "software_revision_string": 0x2a28,
      "manufacturer_name_string": 0x2a29,
      "ieee_11073-20601_regulatory_certification_data_list":
        0x2a2a,
      "current_time": 0x2a2b,
      "magnetic_declination": 0x2a2c,
      "scan_refresh": 0x2a31,
      "boot_keyboard_output_report": 0x2a32,
      "boot_mouse_input_report": 0x2a33,
      "glucose_measurement_context": 0x2a34,
      "blood_pressure_measurement": 0x2a35,
      "intermediate_cuff_pressure": 0x2a36,
      "heart_rate_measurement": 0x2a37,
      "body_sensor_location": 0x2a38,
      "heart_rate_control_point": 0x2a39,
      "alert_status": 0x2a3f,
      "ringer_control_point": 0x2a40,
      "ringer_setting": 0x2a41,
      "alert_category_id_bit_mask": 0x2a42,
      "alert_category_id": 0x2a43,
      "alert_notification_control_point": 0x2a44,
      "unread_alert_status": 0x2a45,
      "new_alert": 0x2a46,
      "supported_new_alert_category": 0x2a47,
      "supported_unread_alert_category": 0x2a48,
      "blood_pressure_feature": 0x2a49,
      "hid_information": 0x2a4a,
      "report_map": 0x2a4b,
      "hid_control_point": 0x2a4c,
      "report": 0x2a4d,
      "protocol_mode": 0x2a4e,
      "scan_interval_window": 0x2a4f,
      "pnp_id": 0x2a50,
      "glucose_feature": 0x2a51,
      "record_access_control_point": 0x2a52,
      "rsc_measurement": 0x2a53,
      "rsc_feature": 0x2a54,
      "sc_control_point": 0x2a55,
      "csc_measurement": 0x2a5b,
      "csc_feature": 0x2a5c,
      "sensor_location": 0x2a5d,
      "plx_spot-check_measurement": 0x2a5e,
      "plx_continuous_measurement": 0x2a5f,
      "plx_features": 0x2a60,
      "cycling_power_measurement": 0x2a63,
      "cycling_power_vector": 0x2a64,
      "cycling_power_feature": 0x2a65,
      "cycling_power_control_point": 0x2a66,
      "location_and_speed": 0x2a67,
      "navigation": 0x2a68,
      "position_quality": 0x2a69,
      "ln_feature": 0x2a6a,
      "ln_control_point": 0x2a6b,
      "elevation": 0x2a6c, "pressure": 0x2a6d,
      "temperature": 0x2a6e, "humidity": 0x2a6f,
      "true_wind_speed": 0x2a70,
      "true_wind_direction": 0x2a71,
      "apparent_wind_speed": 0x2a72,
      "apparent_wind_direction": 0x2a73,
      "gust_factor": 0x2a74,
      "pollen_concentration": 0x2a75,
      "uv_index": 0x2a76,
      "irradiance": 0x2a77, "rainfall": 0x2a78,
      "wind_chill": 0x2a79, "heat_index": 0x2a7a,
      "dew_point": 0x2a7b,
      "descriptor_value_changed": 0x2a7d,
      "aerobic_heart_rate_lower_limit": 0x2a7e,
      "aerobic_threshold": 0x2a7f,
      "age": 0x2a80,
      "anaerobic_heart_rate_lower_limit": 0x2a81,
      "anaerobic_heart_rate_upper_limit": 0x2a82,
      "anaerobic_threshold": 0x2a83,
      "aerobic_heart_rate_upper_limit": 0x2a84,
      "date_of_birth": 0x2a85,
      "date_of_threshold_assessment": 0x2a86,
      "email_address": 0x2a87,
      "fat_burn_heart_rate_lower_limit": 0x2a88,
      "fat_burn_heart_rate_upper_limit": 0x2a89,
      "first_name": 0x2a8a,
      "five_zone_heart_rate_limits": 0x2a8b,
      "gender": 0x2a8c,
      "heart_rate_max": 0x2a8d,
      "height": 0x2a8e,
      "hip_circumference": 0x2a8f,
      "last_name": 0x2a90,
      "maximum_recommended_heart_rate": 0x2a91,
      "resting_heart_rate": 0x2a92,
      "sport_type_for_aerobic_and_anaerobic_thresholds":
        0x2a93,
      "three_zone_heart_rate_limits": 0x2a94,
      "two_zone_heart_rate_limits": 0x2a95,
      "vo2_max": 0x2a96,
      "waist_circumference": 0x2a97,
      "weight": 0x2a98,
      "database_change_increment": 0x2a99,
      "user_index": 0x2a9a,
      "body_composition_feature": 0x2a9b,
      "body_composition_measurement": 0x2a9c,
      "weight_measurement": 0x2a9d,
      "weight_scale_feature": 0x2a9e,
      "user_control_point": 0x2a9f,
      "magnetic_flux_density_2d": 0x2aa0,
      "magnetic_flux_density_3d": 0x2aa1,
      "language": 0x2aa2,
      "barometric_pressure_trend": 0x2aa3,
      "bond_management_control_point": 0x2aa4,
      "bond_management_feature": 0x2aa5,
      "central_address_resolution": 0x2aa6,
      "cgm_measurement": 0x2aa7,
      "cgm_feature": 0x2aa8,
      "cgm_status": 0x2aa9,
      "cgm_session_start_time": 0x2aaa,
      "cgm_session_run_time": 0x2aab,
      "cgm_specific_ops_control_point": 0x2aac,
      "indoor_positioning_configuration": 0x2aad,
      "latitude": 0x2aae, "longitude": 0x2aaf,
      "local_north_coordinate": 0x2ab0,
      "local_east_coordinate": 0x2ab1,
      "floor_number": 0x2ab2,
      "altitude": 0x2ab3,
      "uncertainty": 0x2ab4,
      "location_name": 0x2ab5,
      "uri": 0x2ab6,
      "http_headers": 0x2ab7,
      "http_status_code": 0x2ab8,
      "http_entity_body": 0x2ab9,
      "http_control_point": 0x2aba,
      "https_security": 0x2abb,
      "tds_control_point": 0x2abc,
      "ots_feature": 0x2abd,
      "object_name": 0x2abe,
      "object_type": 0x2abf,
      "object_size": 0x2ac0,
      "object_first-created": 0x2ac1,
      "object_last-modified": 0x2ac2,
      "object_id": 0x2ac3,
      "object_properties": 0x2ac4,
      "object_action_control_point": 0x2ac5,
      "object_list_control_point": 0x2ac6,
      "object_list_filter": 0x2ac7,
      "object_changed": 0x2ac8,
      "resolvable_private_address_only": 0x2ac9,
      "fitness_machine_feature": 0x2acc,
      "treadmill_data": 0x2acd,
      "cross_trainer_data": 0x2ace,
      "step_climber_data": 0x2acf,
      "stair_climber_data": 0x2ad0,
      "rower_data": 0x2ad1,
      "indoor_bike_data": 0x2ad2,
      "training_status": 0x2ad3,
      "supported_speed_range": 0x2ad4,
      "supported_inclination_range": 0x2ad5,
      "supported_resistance_level_range": 0x2ad6,
      "supported_heart_rate_range": 0x2ad7,
      "supported_power_range": 0x2ad8,
      "fitness_machine_control_point": 0x2ad9,
      "fitness_machine_status": 0x2ada
    },
    descriptor: {
      "characteristic_extended_properties": 0x2900,
      "characteristic_user_description": 0x2901,
      "client_characteristic_configuration": 0x2902,
      "server_characteristic_configuration": 0x2903,
      "characteristic_presentation_format": 0x2904,
      "characteristic_aggregate_format": 0x2905,
      "valid_range": 0x2906,
      "external_report_reference": 0x2907,
      "report_reference": 0x2908,
      "number_of_digitals": 0x2909,
      "value_trigger_setting": 0x290a,
      "environmental_sensing_configuration": 0x290b,
      "environmental_sensing_measurement": 0x290c,
      "environmental_sensing_trigger_setting": 0x290d,
      "time_trigger_setting": 0x290e,
      "complete_br-edr_transport_block_data": 0x290f
    }
  };
  function canonicalUUID(alias) {
    var n;
    if (typeof alias === "number") {
      n = alias;
    } else if (typeof alias === "string" &&
        /^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$/
          .test(alias)) {
      return alias.toLowerCase();
    } else {
      throw new SyntaxError("BluetoothUUID: '" +
        String(alias) + "' is not a valid UUID " +
        "alias");
    }
    if (!isFinite(n) || n < 0 || n > 4294967295) {
      throw new SyntaxError("BluetoothUUID: alias " +
        "out of range");
    }
    var hex = Math.trunc(n).toString(16);
    while (hex.length < 8) hex = "0" + hex;
    return hex + "-0000-1000-8000-00805f9b34fb";
  }
  function btAlias(kind, name) {
    if (typeof name === "number" ||
        (typeof name === "string" &&
         /^[0-9a-fA-F-]{36}$/.test(name))) {
      return canonicalUUID(name);
    }
    var table = BT_ALIASES[kind];
    var key = domString(name);
    if (table && table[key] !== undefined) {
      return canonicalUUID(table[key]);
    }
    throw new SyntaxError("BluetoothUUID: unknown " +
      kind + " name '" + key + "'");
  }
  var btUuidI = defIface("BluetoothUUID", []);
  [["getService", "service"],
   ["getCharacteristic", "characteristic"],
   ["getDescriptor", "descriptor"]].forEach(
    function (pair) {
      defMethod(btUuidI.ctor, pair[0],
        function (name) {
          if (arguments.length < 1) {
            throw new TypeError("BluetoothUUID." +
              pair[0] + ": 1 argument required");
          }
          return btAlias(pair[1], name);
        }, 1);
    });
  defMethod(btUuidI.ctor, "canonicalUUID",
    function (alias) {
      if (arguments.length < 1) {
        throw new TypeError("BluetoothUUID." +
          "canonicalUUID: 1 argument required");
      }
      return canonicalUUID(alias);
    }, 1);
  void btPropsI; void btScanI;
  var bluetoothI = defIface("Bluetooth", [],
    { et: true });
  addHandlers(bluetoothI, ["onadvertisementreceived"]);
  function btServiceList(value, field) {
    return seqArg(value, "Bluetooth", "requestDevice",
      field).map(function (entry) {
      if (typeof entry === "number") {
        return canonicalUUID(entry);
      }
      return btAlias("service", entry);
    });
  }
  addMethods(bluetoothI, [
    ["getAvailability", 0, function () {
      bluetoothI.slot(this, "getAvailability");
      return Promise.resolve(false);
    }],
    ["requestDevice", 1, function (options) {
      bluetoothI.slot(this, "requestDevice");
      var dict = dictArg(options, "Bluetooth",
        "requestDevice", true);
      var acceptAll = !!dict.acceptAllDevices;
      if (acceptAll && dict.filters !== undefined) {
        throw new TypeError("Failed to execute " +
          "'requestDevice' on 'Bluetooth': " +
          "acceptAllDevices and filters cannot " +
          "both be present.");
      }
      if (!acceptAll && dict.filters === undefined) {
        throw new TypeError("Failed to execute " +
          "'requestDevice' on 'Bluetooth': either " +
          "acceptAllDevices or filters must be " +
          "present.");
      }
      if (dict.filters !== undefined) {
        var filters = seqArg(dict.filters,
          "Bluetooth", "requestDevice", "filters");
        if (!filters.length) {
          throw new TypeError("Failed to execute " +
            "'requestDevice' on 'Bluetooth': " +
            "filters must not be empty.");
        }
        filters.forEach(function (filter) {
          var f = dictArg(filter, "Bluetooth",
            "requestDevice", true);
          var has = f.services !== undefined ||
            f.name !== undefined ||
            f.namePrefix !== undefined ||
            f.manufacturerData !== undefined ||
            f.serviceData !== undefined;
          if (!has) {
            throw new TypeError("Failed to " +
              "execute 'requestDevice' on " +
              "'Bluetooth': a filter must specify " +
              "services, name, namePrefix, " +
              "manufacturerData or serviceData.");
          }
          if (f.services !== undefined) {
            if (!btServiceList(f.services,
                "services").length) {
              throw new TypeError("Failed to " +
                "execute 'requestDevice' on " +
                "'Bluetooth': services must not " +
                "be empty.");
            }
          }
          if (f.name !== undefined) {
            domString(f.name);
          }
          if (f.namePrefix !== undefined) {
            if (!domString(f.namePrefix)) {
              throw new TypeError("Failed to " +
                "execute 'requestDevice' on " +
                "'Bluetooth': namePrefix must not " +
                "be empty.");
            }
          }
        });
      }
      if (dict.optionalServices !== undefined) {
        btServiceList(dict.optionalServices,
          "optionalServices");
      }
      if (dict.optionalManufacturerData !==
          undefined) {
        seqArg(dict.optionalManufacturerData,
          "Bluetooth", "requestDevice",
          "optionalManufacturerData")
          .forEach(function (entry) {
            ushortField({ v: entry }, "v",
              "Bluetooth");
          });
      }
      return notFound("Bluetooth device");
    }],
    ["requestLEScan", 0, function (options) {
      bluetoothI.slot(this, "requestLEScan");
      var dict = dictArg(options, "Bluetooth",
        "requestLEScan", false);
      if (dict.filters !== undefined &&
          dict.acceptAllAdvertisements) {
        throw new TypeError("Failed to execute " +
          "'requestLEScan' on 'Bluetooth': filters " +
          "and acceptAllAdvertisements cannot both " +
          "be present.");
      }
      return notFound("Bluetooth adapter");
    }],
    ["getDevices", 0, function () {
      bluetoothI.slot(this, "getDevices");
      return Promise.resolve([]);
    }]
  ]);
  D.bluetoothInstance = bluetoothI.make({});

  // ---------- Web NFC ----------
  var ndefRecordI = defIface("NDEFRecord",
    ["recordType", "mediaType", "id", "data",
     "encoding", "lang"], { legal: 1,
    init: function (slot, args) {
      var dict = dictArg(args[0], "NDEFRecord",
        "constructor", true);
      if (dict.recordType === undefined) {
        throw new TypeError("Failed to construct " +
          "'NDEFRecord': member recordType is " +
          "required.");
      }
      slot.recordType = domString(dict.recordType);
      slot.mediaType = dict.mediaType === undefined ||
        dict.mediaType === null
        ? null : domString(dict.mediaType);
      slot.id = dict.id === undefined ||
        dict.id === null ? null : domString(dict.id);
      slot.encoding = dict.encoding === undefined ||
        dict.encoding === null
        ? null : domString(dict.encoding);
      slot.lang = dict.lang === undefined ||
        dict.lang === null ? null : domString(dict.lang);
      slot.data = null;
      if (dict.data !== undefined &&
          dict.data !== null) {
        var bytes = bytesOf(dict.data);
        if (!bytes) {
          throw new TypeError("Failed to construct " +
            "'NDEFRecord': data is not a " +
            "BufferSource.");
        }
        var copy = new Uint8Array(bytes.length);
        copy.set(bytes);
        slot.data = new G.DataView(copy.buffer);
      }
    } });
  var ndefMessageI = defIface("NDEFMessage",
    ["records"], { legal: 1,
    init: function (slot, args) {
      var dict = dictArg(args[0], "NDEFMessage",
        "constructor", true);
      if (dict.records === undefined) {
        throw new TypeError("Failed to construct " +
          "'NDEFMessage': member records is " +
          "required.");
      }
      slot.records = seqArg(dict.records,
        "NDEFMessage", "constructor", "records")
        .map(function (record) {
          if (record instanceof ndefRecordI.ctor) {
            return record;
          }
          return new ndefRecordI.ctor(record);
        });
      try { Object.freeze(slot.records); }
      catch (e) { /* ignore */ }
    } });
  var ndefReaderI = defIface("NDEFReader", [],
    { et: true, legal: 0,
    init: function (slot) { slot.scanning = false; } });
  addHandlers(ndefReaderI, ["onreading",
    "onreadingerror"]);
  function ndefMessageArg(message, member) {
    if (typeof message === "string") return message;
    if (bytesOf(message)) return message;
    if (message instanceof ndefMessageI.ctor) {
      return message;
    }
    if (isObject(message) &&
        message.records !== undefined) {
      return new ndefMessageI.ctor(message);
    }
    throw new TypeError("Failed to execute '" +
      member + "' on 'NDEFReader': parameter 1 " +
      "is not a valid NDEF message.");
  }
  addMethods(ndefReaderI, [
    ["scan", 0, function (options) {
      ndefReaderI.slot(this, "scan");
      dictArg(options, "NDEFReader", "scan", false);
      return denied("Web NFC scanning");
    }],
    ["write", 1, function (message, options) {
      ndefReaderI.slot(this, "write");
      ndefMessageArg(message, "write");
      var dict = dictArg(options, "NDEFReader",
        "write", false);
      void !!dict.overwrite;
      return denied("Web NFC writing");
    }],
    ["makeReadOnly", 0, function (options) {
      ndefReaderI.slot(this, "makeReadOnly");
      dictArg(options, "NDEFReader", "makeReadOnly",
        false);
      return denied("Web NFC makeReadOnly");
    }]
  ]);
  eventCtor("NDEFReadingEvent", "Event", [
    ["serialNumber", function (v) {
      return domString(v);
    }, ""],
    ["message", function (v) {
      if (v instanceof ndefMessageI.ctor) return v;
      return new ndefMessageI.ctor(v);
    }, null]
  ], function (slot) {
    if (!slot.message) {
      slot.message = new ndefMessageI.ctor(
        { records: [] });
    }
  });
  D.ndefRecordI = ndefRecordI;

  // ---------- Contact Picker ----------
  var contactsI = defIface("ContactsManager", []);
  addMethods(contactsI, [
    ["getProperties", 0, function () {
      contactsI.slot(this, "getProperties");
      return Promise.resolve([]);
    }],
    ["select", 1, function (properties, options) {
      contactsI.slot(this, "select");
      var props = seqArg(properties,
        "ContactsManager", "select", "properties");
      var known = ["name", "email", "tel",
        "address", "icon"];
      props.forEach(function (prop) {
        var name = domString(prop);
        if (known.indexOf(name) < 0) {
          throw new TypeError("Failed to execute " +
            "'select' on 'ContactsManager': '" +
            name + "' is not a valid contact " +
            "property.");
        }
      });
      var dict = dictArg(options, "ContactsManager",
        "select", false);
      void !!dict.multiple;
      return denied("Contact Picker");
    }]
  ]);
  D.contactsInstance = contactsI.make({});
  // === DEVICES SPLIT 2 (build.rs splits here) ===

  // ---------- Window Management ----------
  var screenDetailedI = defIface("ScreenDetailed",
    ["availLeft", "availTop", "left", "top",
     "isPrimary", "isInternal", "devicePixelRatio",
     "label"], {
      parentProto: typeof G.Screen === "function"
        ? G.Screen.prototype : Object.prototype,
      parentCtor: typeof G.Screen === "function"
        ? G.Screen : null
    });
  void screenDetailedI;
  var screenDetailsI = defIface("ScreenDetails",
    ["screens", "currentScreen"], { et: true });
  addHandlers(screenDetailsI, ["oncurrentscreenchange",
    "onscreenschange"]);
  D.getScreenDetails = function () {
    return denied("Window Management " +
      "(getScreenDetails)");
  };

  // ---------- Local Font Access ----------
  var fontDataI = defIface("FontData",
    ["postscriptName", "fullName", "family",
     "style"]);
  addMethods(fontDataI, [
    ["blob", 0, function () {
      fontDataI.slot(this, "blob");
      return denied("Local Font Access");
    }]
  ]);
  D.queryLocalFonts = function (options) {
    var dict = dictArg(options, "Window",
      "queryLocalFonts", false);
    if (dict.postscriptNames !== undefined) {
      seqArg(dict.postscriptNames, "Window",
        "queryLocalFonts", "postscriptNames")
        .forEach(function (name) {
          domString(name);
        });
    }
    return denied("Local Font Access " +
      "(queryLocalFonts)");
  };

  // ---------- WebXR ----------
  var xrLayerI = defIface("XRLayer", [], { et: true });
  var xrWebGLLayerI = defIface("XRWebGLLayer",
    ["antialias", "ignoreDepthValues",
     "framebuffer", "framebufferWidth",
     "framebufferHeight", "fixedFoveation"], {
      et: true, parentProto: xrLayerI.proto,
      parentCtor: xrLayerI.ctor });
  deviceOps(xrWebGLLayerI, ["getViewport"], 1);
  var xrRenderStateI = defIface("XRRenderState",
    ["depthNear", "depthFar", "inlineVerticalFieldOfView",
     "baseLayer", "layers"]);
  var xrSpaceI = defIface("XRSpace", [], { et: true });
  var xrReferenceSpaceI = defIface("XRReferenceSpace",
    [], { et: true, parentProto: xrSpaceI.proto,
      parentCtor: xrSpaceI.ctor });
  addHandlers(xrReferenceSpaceI, ["onreset"]);
  deviceOps(xrReferenceSpaceI,
    ["getOffsetReferenceSpace"], 1);
  var xrBoundedI = defIface("XRBoundedReferenceSpace",
    ["boundsGeometry"], { et: true,
      parentProto: xrReferenceSpaceI.proto,
      parentCtor: xrReferenceSpaceI.ctor });
  void xrBoundedI; void xrRenderStateI;
  var xrRigidI = defIface("XRRigidTransform",
    ["position", "orientation", "matrix", "inverse"],
    { legal: 0, init: function (slot, args) {
      function point(value, fallback) {
        if (value === undefined || value === null) {
          return fallback;
        }
        var dict = dictArg(value, "XRRigidTransform",
          "constructor", true);
        var w = dict.w === undefined ? fallback.w
          : Number(dict.w);
        return {
          x: dict.x === undefined ? fallback.x
            : Number(dict.x),
          y: dict.y === undefined ? fallback.y
            : Number(dict.y),
          z: dict.z === undefined ? fallback.z
            : Number(dict.z),
          w: w
        };
      }
      slot.position = point(args[0],
        { x: 0, y: 0, z: 0, w: 1 });
      slot.orientation = point(args[1],
        { x: 0, y: 0, z: 0, w: 1 });
      var p = slot.position, q = slot.orientation;
      var norm = Math.sqrt(q.x * q.x + q.y * q.y +
        q.z * q.z + q.w * q.w) || 1;
      var x = q.x / norm, y = q.y / norm;
      var z = q.z / norm, w = q.w / norm;
      var m = new Float32Array(16);
      m[0] = 1 - 2 * (y * y + z * z);
      m[1] = 2 * (x * y + z * w);
      m[2] = 2 * (x * z - y * w);
      m[4] = 2 * (x * y - z * w);
      m[5] = 1 - 2 * (x * x + z * z);
      m[6] = 2 * (y * z + x * w);
      m[8] = 2 * (x * z + y * w);
      m[9] = 2 * (y * z - x * w);
      m[10] = 1 - 2 * (x * x + y * y);
      m[12] = p.x; m[13] = p.y; m[14] = p.z;
      m[15] = 1;
      slot.matrix = m;
      slot.inverse = null;
    } });
  defGetter(xrRigidI.proto, "inverse", function () {
    var slot = xrRigidI.slot(this, "inverse");
    if (!slot._inverse) {
      var p = slot.position, q = slot.orientation;
      var inv = Object.create(xrRigidI.proto);
      var invSlot = newSlot({});
      xrRigidI.slots.set(inv, invSlot);
      // Inverse rotation is the conjugate; inverse
      // translation is -R^-1 * p (identity-rotation
      // exact, stated partial for rotated poses).
      invSlot.position = { x: -p.x, y: -p.y,
        z: -p.z, w: 1 };
      invSlot.orientation = { x: -q.x, y: -q.y,
        z: -q.z, w: q.w };
      invSlot.matrix = slot.matrix;
      invSlot._inverse = this;
      slot._inverse = inv;
    }
    return slot._inverse;
  });
  var xrPoseI = defIface("XRPose",
    ["transform", "emulatedPosition"]);
  var xrViewerPoseI = defIface("XRViewerPose",
    ["views"], { parentProto: xrPoseI.proto,
      parentCtor: xrPoseI.ctor });
  void xrViewerPoseI;
  var xrViewI = defIface("XRView",
    ["eye", "projectionMatrix", "transform",
     "recommendedViewportScale"]);
  deviceOps(xrViewI, ["requestViewportScale"], 1);
  var xrViewportI = defIface("XRViewport",
    ["x", "y", "width", "height"]);
  var xrFrameI = defIface("XRFrame",
    ["session", "predictedDisplayTime"]);
  deviceOps(xrFrameI, ["getViewerPose", "getPose",
    "getHitTestResults",
    "getHitTestResultsForTransientInput"], 1);
  deviceOps(xrFrameI, ["fillJointRadii",
    "fillPoses"], 2);
  var xrInputSourceI = defIface("XRInputSource",
    ["handedness", "targetRayMode", "targetRaySpace",
     "gripSpace", "gamepad", "profiles", "hand"]);
  void xrInputSourceI; void xrViewI;
  void xrViewportI; void xrFrameI;
  var xrInputArrayI = defIface("XRInputSourceArray",
    []);
  defGetter(xrInputArrayI.proto, "length",
    function () {
      return xrInputArrayI.slot(this, "length")
        .items.length;
    });
  try {
    Object.defineProperty(xrInputArrayI.proto,
      Symbol.iterator, {
        value: function () {
          return xrInputArrayI.slot(this, "iterator")
            .items[Symbol.iterator]();
        },
        writable: true, configurable: true
      });
  } catch (e) { /* no Symbol.iterator */ }
  var xrSessionI = defIface("XRSession",
    ["renderState", "environmentBlendMode",
     "visibilityState", "inputSources", "depthUsage",
     "depthDataFormat", "domOverlayState"],
    { et: true });
  addHandlers(xrSessionI, ["onend",
    "oninputsourceschange", "onselectstart",
    "onselect", "onselectend", "onsqueezestart",
    "onsqueeze", "onsqueezeend",
    "onvisibilitychange", "onframeratechange"]);
  addMethods(xrSessionI, [
    ["updateRenderState", 0, function (state) {
      xrSessionI.slot(this, "updateRenderState");
      dictArg(state, "XRSession",
        "updateRenderState", false);
      throw domError("NotSupportedError",
        "XRSession.updateRenderState: no XR host");
    }],
    ["requestReferenceSpace", 1,
      deviceOp(xrSessionI, "requestReferenceSpace")],
    ["requestAnimationFrame", 1, function (fn) {
      xrSessionI.slot(this, "requestAnimationFrame");
      if (typeof fn !== "function") {
        throw new TypeError("XRSession." +
          "requestAnimationFrame: parameter 1 is " +
          "not a function");
      }
      throw domError("NotSupportedError",
        "XRSession.requestAnimationFrame: no XR " +
        "host");
    }],
    ["cancelAnimationFrame", 1, function () {
      xrSessionI.slot(this, "cancelAnimationFrame");
      return undefined;
    }],
    ["end", 0, deviceOp(xrSessionI, "end")],
    ["updateTargetFrameRate", 1,
      deviceOp(xrSessionI, "updateTargetFrameRate")],
    ["requestHitTestSource", 1,
      deviceOp(xrSessionI, "requestHitTestSource")],
    ["requestHitTestSourceForTransientInput", 1,
      deviceOp(xrSessionI,
        "requestHitTestSourceForTransientInput")],
    ["requestLightProbe", 0,
      deviceOp(xrSessionI, "requestLightProbe")]
  ]);
  eventCtor("XRSessionEvent", "Event", [
    ["session", function (v) { return v; }, null]
  ], function (slot) {
    if (slot.session !== null &&
        !(slot.session instanceof xrSessionI.ctor)) {
      throw new TypeError("XRSessionEvent: " +
        "session is not an XRSession");
    }
  });
  eventCtor("XRInputSourceEvent", "Event", [
    ["frame", function (v) { return v; }, null],
    ["inputSource", function (v) { return v; }, null]
  ]);
  eventCtor("XRInputSourcesChangeEvent", "Event", [
    ["session", function (v) { return v; }, null],
    ["added", function (v) {
      return seqArg(v, "XRInputSourcesChangeEvent",
        "constructor", "added");
    }, []],
    ["removed", function (v) {
      return seqArg(v, "XRInputSourcesChangeEvent",
        "constructor", "removed");
    }, []]
  ]);
  eventCtor("XRReferenceSpaceEvent", "Event", [
    ["referenceSpace", function (v) { return v; },
     null],
    ["transform", function (v) { return v; }, null]
  ]);
  var xrSystemI = defIface("XRSystem", [],
    { et: true });
  addHandlers(xrSystemI, ["ondevicechange"]);
  var XR_MODES = ["inline", "immersive-vr",
    "immersive-ar"];
  function xrMode(value, member) {
    var mode = domString(value);
    if (XR_MODES.indexOf(mode) < 0) {
      throw new TypeError("Failed to execute '" +
        member + "' on 'XRSystem': The provided " +
        "value '" + mode + "' is not a valid enum " +
        "value for XRSessionMode.");
    }
    return mode;
  }
  addMethods(xrSystemI, [
    ["isSessionSupported", 1, function (mode) {
      xrSystemI.slot(this, "isSessionSupported");
      xrMode(mode, "isSessionSupported");
      return Promise.resolve(false);
    }],
    ["requestSession", 1, function (mode, options) {
      xrSystemI.slot(this, "requestSession");
      xrMode(mode, "requestSession");
      var dict = dictArg(options, "XRSystem",
        "requestSession", false);
      ["requiredFeatures", "optionalFeatures"]
        .forEach(function (field) {
          if (dict[field] !== undefined) {
            seqArg(dict[field], "XRSystem",
              "requestSession", field)
              .forEach(function (feature) {
                domString(feature);
              });
          }
        });
      return unsupported("WebXR session");
    }]
  ]);
  D.xrInstance = xrSystemI.make({});

  // ---------- WebNN ----------
  var mlOperandI = defIface("MLOperand",
    ["dataType", "shape"]);
  var mlTensorI = defIface("MLTensor",
    ["dataType", "shape", "readable", "writable"]);
  addMethods(mlTensorI, [
    ["destroy", 0, function () {
      mlTensorI.slot(this, "destroy");
      return undefined;
    }]
  ]);
  var mlGraphI = defIface("MLGraph", []);
  var mlContextI = defIface("MLContext", []);
  deviceOps(mlContextI, ["compute"], 2);
  deviceOps(mlContextI, ["createTensor",
    "readTensor", "writeTensor"], 1);
  addMethods(mlContextI, [
    ["destroy", 0, function () {
      mlContextI.slot(this, "destroy");
      return undefined;
    }]
  ]);
  var ML_OPS = ["argMin", "argMax", "averagePool2d",
    "batchNormalization", "cast", "clamp", "concat",
    "conv2d", "convTranspose2d", "cumulativeSum",
    "dequantizeLinear", "div", "elu", "equal", "erf",
    "exp", "expand", "floor", "gather",
    "gatherElements", "gatherND", "gelu", "gemm",
    "greater", "greaterOrEqual", "gru",
    "hardSigmoid", "hardSwish", "identity",
    "instanceNormalization", "l2Pool2d",
    "layerNormalization", "leakyRelu", "less",
    "lessOrEqual", "linear", "log", "logicalAnd",
    "logicalNot", "logicalOr", "lstm", "matMul",
    "max", "maxPool2d", "min", "mul", "neg",
    "notEqual", "pad", "pow", "prelu",
    "quantizeLinear", "reciprocal", "reduceL1",
    "reduceL2", "reduceLogSum", "reduceLogSumExp",
    "reduceMax", "reduceMean", "reduceMin",
    "reduceProduct", "reduceSum", "relu", "reshape",
    "resample2d", "reverse", "rnn",
    "scatterElements", "scatterND", "sigmoid",
    "sign", "sin", "slice", "softmax", "softplus",
    "softsign", "split", "sqrt", "squeeze", "sub",
    "tan", "tanh", "transpose", "triangular",
    "tril", "triu", "where"];
  var mlBuilderI = defIface("MLGraphBuilder", [],
    { legal: 1, init: function (slot, args) {
      if (!(args[0] instanceof mlContextI.ctor)) {
        throw new TypeError("Failed to construct " +
          "'MLGraphBuilder': parameter 1 is not " +
          "an MLContext.");
      }
      slot.context = args[0];
    } });
  ML_OPS.forEach(function (op) {
    defMethod(mlBuilderI.proto, op, function () {
      mlBuilderI.slot(this, op);
      throw domError("NotSupportedError",
        "MLGraphBuilder." + op + ": no WebNN " +
        "backend in this build");
    }, 1);
  });
  addMethods(mlBuilderI, [
    ["constant", 2, function () {
      mlBuilderI.slot(this, "constant");
      throw domError("NotSupportedError",
        "MLGraphBuilder.constant: no WebNN backend");
    }],
    ["input", 2, function () {
      mlBuilderI.slot(this, "input");
      throw domError("NotSupportedError",
        "MLGraphBuilder.input: no WebNN backend");
    }],
    ["build", 1, function () {
      mlBuilderI.slot(this, "build");
      return unsupported("MLGraphBuilder.build");
    }]
  ]);
  void mlOperandI; void mlGraphI;
  var mlI = defIface("ML", []);
  addMethods(mlI, [
    ["createContext", 0, function (options) {
      mlI.slot(this, "createContext");
      var dict = dictArg(options, "ML",
        "createContext", false);
      enumField(dict, "deviceType",
        ["cpu", "gpu", "npu"], undefined, "ML");
      enumField(dict, "powerPreference",
        ["default", "high-performance",
         "low-power"], undefined, "ML");
      return unsupported("WebNN context");
    }]
  ]);
  D.mlInstance = mlI.make({});

  // ---------- Compute Pressure ----------
  var pressureRecordI = defIface("PressureRecord",
    ["source", "state", "time"]);
  addMethods(pressureRecordI, [
    ["toJSON", 0, function () {
      var slot = pressureRecordI.slot(this, "toJSON");
      return { source: slot.source,
        state: slot.state, time: slot.time };
    }]
  ]);
  var pressureObserverI = defIface("PressureObserver",
    [], { legal: 1, init: function (slot, args) {
      if (typeof args[0] !== "function") {
        throw new TypeError("Failed to construct " +
          "'PressureObserver': parameter 1 is not " +
          "a function.");
      }
      slot.callback = args[0];
      slot.sources = [];
      D.live.push(slot);
    } });
  try {
    Object.defineProperty(pressureObserverI.ctor,
      "knownSources", {
        get: function () {
          if (!D.knownSources) {
            D.knownSources = Object.freeze(["cpu"]);
          }
          return D.knownSources;
        },
        enumerable: true, configurable: true
      });
  } catch (e) { /* locked */ }
  function pressureSource(value, member) {
    var source = domString(value);
    if (source !== "cpu") {
      throw new TypeError("Failed to execute '" +
        member + "' on 'PressureObserver': The " +
        "provided value '" + source + "' is not a " +
        "valid enum value for PressureSource.");
    }
    return source;
  }
  addMethods(pressureObserverI, [
    ["observe", 1, function (source, options) {
      pressureObserverI.slot(this, "observe");
      pressureSource(source, "observe");
      dictArg(options, "PressureObserver", "observe",
        false);
      return unsupported("Compute Pressure " +
        "observation");
    }],
    ["unobserve", 1, function (source) {
      var slot = pressureObserverI.slot(this,
        "unobserve");
      var name = pressureSource(source, "unobserve");
      slot.sources = slot.sources.filter(
        function (s) { return s !== name; });
      return undefined;
    }],
    ["disconnect", 0, function () {
      var slot = pressureObserverI.slot(this,
        "disconnect");
      slot.sources = [];
      return undefined;
    }]
  ]);

  // ---------- Navigator / Window install ----------
  var NAV_GETTERS = [
    ["usb", function () { return D.usbInstance; }],
    ["serial", function () {
      return D.serialInstance;
    }],
    ["hid", function () { return D.hidInstance; }],
    ["bluetooth", function () {
      return D.bluetoothInstance;
    }],
    ["contacts", function () {
      return D.contactsInstance;
    }],
    ["xr", function () { return D.xrInstance; }],
    ["ml", function () { return D.mlInstance; }]
  ];
  function navBrand(self, iface, member) {
    if (!G.navigator || self !== G.navigator) {
      throw brandError(iface, member);
    }
  }
  function installNavigator() {
    var proto = typeof G.Navigator === "function"
      ? G.Navigator.prototype : null;
    if (!proto) return;
    NAV_GETTERS.forEach(function (pair) {
      defGetter(proto, pair[0], function () {
        navBrand(this, "Navigator", pair[0]);
        return pair[1]();
      });
      try { delete G.navigator[pair[0]]; }
      catch (e) { /* locked */ }
    });
    defMethod(proto, "requestMIDIAccess",
      function (options) {
        navBrand(this, "Navigator",
          "requestMIDIAccess");
        return D.requestMIDIAccess(options);
      }, 0);
    try { delete G.navigator.requestMIDIAccess; }
    catch (e) { /* locked */ }
  }
  function installWindow() {
    var proto = typeof G.Window === "function"
      ? G.Window.prototype : null;
    [["getScreenDetails", D.getScreenDetails],
     ["queryLocalFonts", D.queryLocalFonts]]
      .forEach(function (pair) {
        var fn = function (options) {
          if (this !== G && this !== G.window) {
            throw brandError("Window", pair[0]);
          }
          return pair[1](options);
        };
        try {
          Object.defineProperty(fn, "name",
            { value: pair[0] });
          Object.defineProperty(fn, "length",
            { value: 0 });
        } catch (e) { /* ignore */ }
        if (proto) defMethod(proto, pair[0], fn, 0);
        // Bare-identifier access must work in both
        // engines; if the Window prototype is not in
        // the global chain (tok-js), mirror the same
        // function as a global.
        if (typeof G[pair[0]] !== "function") {
          defGlobal(pair[0], fn);
        }
      });
  }
  if (isPage) {
    installNavigator();
    installWindow();
  }

  // ---------- worker / SW shaping + reset ----------
  // Everything here is Window-only except WebNN,
  // which dedicated workers also expose
  // (navigator.ml + ML* stay there; SW drops it).
  var WINDOW_ONLY = ["MIDIAccess", "MIDIInputMap",
    "MIDIOutputMap", "MIDIPort", "MIDIInput",
    "MIDIOutput", "MIDIMessageEvent",
    "MIDIConnectionEvent", "USB", "USBDevice",
    "USBConfiguration", "USBInterface",
    "USBAlternateInterface", "USBEndpoint",
    "USBInTransferResult", "USBOutTransferResult",
    "USBIsochronousInTransferResult",
    "USBIsochronousOutTransferResult",
    "USBIsochronousInTransferPacket",
    "USBIsochronousOutTransferPacket",
    "USBConnectionEvent", "Serial", "SerialPort",
    "HID", "HIDDevice", "HIDInputReportEvent",
    "HIDConnectionEvent", "Bluetooth",
    "BluetoothDevice", "BluetoothRemoteGATTServer",
    "BluetoothRemoteGATTService",
    "BluetoothRemoteGATTCharacteristic",
    "BluetoothRemoteGATTDescriptor",
    "BluetoothCharacteristicProperties",
    "BluetoothAdvertisingEvent",
    "BluetoothManufacturerDataMap",
    "BluetoothServiceDataMap", "BluetoothLEScan",
    "BluetoothUUID", "NDEFReader", "NDEFMessage",
    "NDEFRecord", "NDEFReadingEvent",
    "ContactsManager", "ScreenDetails",
    "ScreenDetailed", "FontData", "XRSystem",
    "XRSession", "XRRenderState", "XRFrame",
    "XRView", "XRViewport", "XRSpace",
    "XRReferenceSpace", "XRBoundedReferenceSpace",
    "XRPose", "XRViewerPose", "XRRigidTransform",
    "XRInputSource", "XRInputSourceArray",
    "XRSessionEvent", "XRInputSourceEvent",
    "XRInputSourcesChangeEvent",
    "XRReferenceSpaceEvent", "XRLayer",
    "XRWebGLLayer", "PressureObserver",
    "PressureRecord", "getScreenDetails",
    "queryLocalFonts"];
  var ML_ONLY = ["ML", "MLContext", "MLGraph",
    "MLGraphBuilder", "MLOperand", "MLTensor"];
  function applyWorkerShape(mode) {
    deleteGlobals(WINDOW_ONLY);
    if (G.navigator) {
      ["usb", "serial", "hid", "bluetooth",
       "contacts", "xr", "requestMIDIAccess"]
        .forEach(function (name) {
          try { delete G.navigator[name]; }
          catch (e) { /* locked */ }
        });
    }
    if (mode === "sw") {
      deleteGlobals(ML_ONLY);
      if (G.navigator) {
        try { delete G.navigator.ml; }
        catch (e) { /* locked */ }
      }
    } else if (G.navigator) {
      // Dedicated worker: navigator.ml on the worker
      // navigator prototype (brand: the worker
      // navigator itself).
      var proto = Object.getPrototypeOf(G.navigator);
      if (proto && proto !== Object.prototype) {
        defGetter(proto, "ml", function () {
          navBrand(this, "WorkerNavigator", "ml");
          return D.mlInstance;
        });
      }
      try { delete G.navigator.ml; }
      catch (e) { /* locked */ }
      if (!proto || proto === Object.prototype ||
          typeof G.navigator.ml !== "object") {
        try {
          Object.defineProperty(G.navigator, "ml", {
            get: function () { return D.mlInstance; },
            enumerable: true, configurable: true
          });
        } catch (e) { /* locked */ }
      }
    }
  }
  Object.defineProperty(G, "__plutoDevicesApplyWorker",
    { value: applyWorkerShape, writable: true,
      configurable: true });
  if (!isPage) applyWorkerShape(realmKind);
  Object.defineProperty(G, "__plutoResetDevices", {
    value: function () {
      D.live.forEach(function (slot) {
        slot.sources = [];
      });
      D.live.length = 0;
    },
    writable: true, configurable: true
  });
  void defAccessor;
})();
