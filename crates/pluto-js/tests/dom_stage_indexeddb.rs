//! IndexedDB round R9 differential tests (Erin
//! 2026-12-18 "continue to do rounds and rounds of js
//! api's"; ranking + audit in tok-js/docs/
//! WEB-API-NEXT.md — IDBFactory/IndexedDB 53). The
//! record-169 shim (src/bindings/indexed_db.js) already
//! ran verbatim in both engines over the Rust host
//! (bindings/indexed_db.rs: origin derived Rust-side,
//! per-origin transaction lock, profile-disk backend in
//! pluto-engine), but its shape was plain-object: no
//! toStringTags, no EventTarget chains, fake events, no
//! IDBVersionChangeEvent/IDBRecord/DOMStringList, no
//! continuePrimaryKey, Blob/cyclic values rejected.
//! R9 rewrites that one shared file to spec shape +
//! behaviour in both engines. Each script gets a fresh
//! in-memory backend in both engines; persistence itself
//! (atomic fsync commit per transaction) is the profile
//! backend's, proven in pluto-engine.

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
        let _ = done.send(pluto_js::bindings::fetch::FetchCompletion {
            id: request.id,
            result: Err(pluto_js::bindings::fetch::FetchError::Network(
                "no network".into(),
            )),
        });
    }
}

fn fresh_idb() -> std::sync::Arc<dyn pluto_js::bindings::indexed_db::IdbBackend> {
    std::sync::Arc::new(pluto_js::bindings::indexed_db::MemoryIdbBackend::new())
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
    tab.set_idb_backend(fresh_idb());
    let value = tab
        .eval_value(&diff_wrap(script))
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    let console = tab.take_console_lines();
    format!("{value:?}|{console:?}")
}

fn tok_setup(realm: &mut TokJsRealm) {
    realm.set_dom_host(Box::new(diff_host()));
    realm.set_fetch_backend(std::sync::Arc::new(OriginBackend));
    realm.set_idb_backend(fresh_idb());
    realm.set_visible(true);
    realm.take_script_errors();
    realm.take_console_lines();
    realm.reset_observers_custom_elements_selection();
    let _ = realm.eval_expr("__plutoResetStageL()");
    let _ = realm.eval_expr("__plutoResetIndexedDB()");
}

fn tok_teardown(realm: &mut TokJsRealm) {
    realm.set_virtual_clock(false);
    realm.reset_timers();
    realm.reset_observers_custom_elements_selection();
    let _ = realm.eval_expr("__plutoResetStageL()");
    let _ = realm.eval_expr("__plutoResetIndexedDB()");
    realm.clear_fetch_backend();
    realm.clear_idb_backend();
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
         function reqP(req) {{ return new Promise(function (res, rej) {{ \
           req.onsuccess = function () {{ res(req.result); }}; \
           req.onerror = function () {{ rej(req.error); }}; }}); }} \
         globalThis.__reqP = reqP; \
         function txP(tx) {{ return new Promise(function (res, rej) {{ \
           tx.oncomplete = function () {{ res('complete'); }}; \
           tx.onabort = function () {{ rej(tx.error); }}; }}); }} \
         globalThis.__txP = txP; \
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
    tab.set_idb_backend(fresh_idb());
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
        let quick = match mode {
            1 => diff_async_quick(script),
            _ => diff_quick(script),
        };
        let tok = match mode {
            1 => diff_async_tok(realm, script),
            _ => diff_tok(realm, script),
        };
        if std::env::var_os("IDB_DUMP").is_some() {
            eprintln!("=== {name}\nquick: {quick}\ntok:   {tok}");
        }
        if quick != tok {
            mismatches.push((name.to_string(), quick, tok));
        }
    }
    mismatches
}

fn report(label: &str, total: usize, mismatches: &[(String, String, String)]) {
    if mismatches.is_empty() {
        eprintln!("indexeddb {label}: {total}/{total} identical");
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
        "presence-shape",
        r##"
        var names = ["IDBFactory","IDBDatabase","IDBTransaction",
          "IDBObjectStore","IDBIndex","IDBRequest","IDBOpenDBRequest",
          "IDBCursor","IDBCursorWithValue","IDBKeyRange","IDBRecord",
          "IDBVersionChangeEvent","DOMStringList"];
        var out = [];
        names.forEach(function (n) {
          var c = globalThis[n];
          var d = Object.getOwnPropertyDescriptor(globalThis, n);
          out.push(n + ":" + typeof c + ":" + (c && c.name) + ":" +
            (c && c.length) + ":enum=" + (d && d.enumerable) +
            ":tag=" + (c && c.prototype &&
              c.prototype[Symbol.toStringTag]));
        });
        out.push("indexedDB:" + typeof indexedDB + ":" +
          (indexedDB instanceof IDBFactory) + ":" +
          Object.prototype.toString.call(indexedDB));
        var gd = Object.getOwnPropertyDescriptor(globalThis, "indexedDB");
        out.push("indexedDB-desc:value=" + (gd.value === indexedDB) +
          ":writable=" + gd.writable + ":enum=" + gd.enumerable +
          ":conf=" + gd.configurable);
        out.push("same:" + (indexedDB === indexedDB));
        out.push("chains:" +
          (Object.getPrototypeOf(IDBOpenDBRequest.prototype) ===
            IDBRequest.prototype) + "," +
          (Object.getPrototypeOf(IDBRequest.prototype) ===
            EventTarget.prototype) + "," +
          (Object.getPrototypeOf(IDBDatabase.prototype) ===
            EventTarget.prototype) + "," +
          (Object.getPrototypeOf(IDBTransaction.prototype) ===
            EventTarget.prototype) + "," +
          (Object.getPrototypeOf(IDBCursorWithValue.prototype) ===
            IDBCursor.prototype) + "," +
          (Object.getPrototypeOf(IDBVersionChangeEvent.prototype) ===
            Event.prototype) + "," +
          (Object.getPrototypeOf(IDBOpenDBRequest) === IDBRequest) + "," +
          (Object.getPrototypeOf(IDBDatabase) === EventTarget));
        function members(ctor, list) {
          return list.map(function (m) {
            var d = Object.getOwnPropertyDescriptor(ctor.prototype, m);
            if (!d) return m + "=missing";
            if (d.get || d.set)
              return m + "=acc:" + (d.get && d.get.name) + "/" +
                (d.set && d.set.name) + ":e" + d.enumerable;
            return m + "=fn:" + d.value.name + "/" + d.value.length +
              ":e" + d.enumerable + ":w" + d.writable;
          }).join(",");
        }
        out.push("factory:" + members(IDBFactory,
          ["open","deleteDatabase","databases","cmp"]));
        out.push("database:" + members(IDBDatabase,
          ["name","version","objectStoreNames","transaction","close",
           "createObjectStore","deleteObjectStore","onabort","onclose",
           "onerror","onversionchange"]));
        out.push("tx:" + members(IDBTransaction,
          ["objectStoreNames","mode","durability","db","error",
           "objectStore","commit","abort","onabort","oncomplete",
           "onerror"]));
        out.push("store:" + members(IDBObjectStore,
          ["name","keyPath","indexNames","transaction","autoIncrement",
           "put","add","delete","clear","get","getKey","getAll",
           "getAllKeys","getAllRecords","count","openCursor",
           "openKeyCursor","index","createIndex","deleteIndex"]));
        out.push("index:" + members(IDBIndex,
          ["name","objectStore","keyPath","multiEntry","unique","get",
           "getKey","getAll","getAllKeys","getAllRecords","count",
           "openCursor","openKeyCursor"]));
        out.push("request:" + members(IDBRequest,
          ["result","error","source","transaction","readyState",
           "onsuccess","onerror"]));
        out.push("openreq:" + members(IDBOpenDBRequest,
          ["onblocked","onupgradeneeded"]));
        out.push("cursor:" + members(IDBCursor,
          ["source","direction","key","primaryKey","request","advance",
           "continue","continuePrimaryKey","update","delete"]));
        out.push("cursorwv:" + members(IDBCursorWithValue, ["value"]));
        out.push("record:" + members(IDBRecord,
          ["key","primaryKey","value"]));
        out.push("vce:" + members(IDBVersionChangeEvent,
          ["oldVersion","newVersion"]));
        out.push("stringlist:" + members(DOMStringList,
          ["length","item","contains"]));
        names.forEach(function (n) {
          if (n === "IDBVersionChangeEvent") return;
          try { new globalThis[n](); out.push(n + "-ctor:no-throw"); }
          catch (e) { out.push(n + "-ctor:" + e.name + ":" + e.message); }
        });
        try {
          var Sub = class extends IDBDatabase {};
          new Sub(); out.push("subclass:no-throw");
        } catch (e) { out.push("subclass:" + e.name + ":" + e.message); }
        var ev = new IDBVersionChangeEvent("upgradeneeded",
          { oldVersion: 2, newVersion: 5, bubbles: true });
        out.push("vce-inst:" + (ev instanceof Event) + ":" +
          (ev instanceof IDBVersionChangeEvent) + ":" + ev.type + ":" +
          ev.oldVersion + ":" + ev.newVersion + ":" + ev.bubbles + ":" +
          Object.prototype.toString.call(ev));
        var ev2 = new IDBVersionChangeEvent("blocked");
        out.push("vce-defaults:" + ev2.oldVersion + ":" + ev2.newVersion);
        var VSub = class extends IDBVersionChangeEvent {};
        var ev3 = new VSub("x", { oldVersion: 1 });
        out.push("vce-sub:" + (ev3 instanceof VSub) + ":" +
          (ev3 instanceof IDBVersionChangeEvent) + ":" + ev3.oldVersion);
        try { IDBVersionChangeEvent("x"); out.push("vce-nonew:no"); }
        catch (e) { out.push("vce-nonew:" + e.name); }
        try { indexedDB.open.call({}); out.push("brand:no"); }
        catch (e) { out.push("brand:" + e.name + ":" + e.message); }
        try {
          Object.getOwnPropertyDescriptor(IDBDatabase.prototype, "name")
            .get.call({});
          out.push("brand-get:no");
        } catch (e) { out.push("brand-get:" + e.name + ":" + e.message); }
        return out.join("|");
        "##,
    ),
    (
        "keyrange-cmp",
        r##"
        var out = [];
        function show(r) {
          return [String(r.lower), String(r.upper), r.lowerOpen,
            r.upperOpen, Object.prototype.toString.call(r),
            r instanceof IDBKeyRange].join(",");
        }
        out.push("only:" + show(IDBKeyRange.only(5)));
        out.push("lower:" + show(IDBKeyRange.lowerBound(5)));
        out.push("lower-open:" + show(IDBKeyRange.lowerBound(5, true)));
        out.push("upper:" + show(IDBKeyRange.upperBound("x")));
        out.push("bound:" + show(IDBKeyRange.bound(1, 9, true, false)));
        out.push("bound-eq-open:" + show(IDBKeyRange.bound(5, 5, true)));
        var r = IDBKeyRange.bound(2, 4, true, false);
        out.push("includes:" + [r.includes(2), r.includes(3),
          r.includes(4), r.includes(5)].join(","));
        out.push("date-bound:" +
          IDBKeyRange.only(new Date(1000)).lower.getTime());
        out.push("array-bound:" +
          JSON.stringify(IDBKeyRange.only([1, "a"]).lower));
        out.push("statics:" + ["only","lowerBound","upperBound","bound"]
          .map(function (m) {
            var d = Object.getOwnPropertyDescriptor(IDBKeyRange, m);
            return m + ":" + d.value.name + "/" + d.value.length +
              ":e" + d.enumerable;
          }).join(","));
        out.push("members:" + ["lower","upper","lowerOpen","upperOpen",
          "includes"].map(function (m) {
            var d = Object.getOwnPropertyDescriptor(
              IDBKeyRange.prototype, m);
            return m + ":" + (d.get ? "get " + d.get.name
              : d.value.name + "/" + d.value.length);
          }).join(","));
        [["bound-rev", function () { IDBKeyRange.bound(9, 1); }],
         ["only-nan", function () { IDBKeyRange.only(NaN); }],
         ["only-null", function () { IDBKeyRange.only(null); }],
         ["only-obj", function () { IDBKeyRange.only({}); }],
         ["only-missing", function () { IDBKeyRange.only(); }],
         ["includes-nan", function () { r.includes(NaN); }],
         ["includes-brand", function () {
            IDBKeyRange.prototype.includes.call({}, 1); }]]
        .forEach(function (pair) {
          try { pair[1](); out.push(pair[0] + ":no-throw"); }
          catch (e) {
            out.push(pair[0] + ":" + e.name + ":" +
              (e instanceof DOMException) + ":" + e.message);
          }
        });
        var cyc = []; cyc.push(cyc);
        try { IDBKeyRange.only(cyc); out.push("cyc-key:no"); }
        catch (e) { out.push("cyc-key:" + e.name); }
        out.push("cmp:" + [
          indexedDB.cmp(1, 2), indexedDB.cmp(2, 2),
          indexedDB.cmp("b", "a"), indexedDB.cmp(1, new Date(0)),
          indexedDB.cmp(new Date(0), "a"),
          indexedDB.cmp("a", new Uint8Array([1]).buffer),
          indexedDB.cmp(new Uint8Array([1, 2]).buffer, [1]),
          indexedDB.cmp([1, 2], [1, 3]), indexedDB.cmp([1], [1, 0]),
          indexedDB.cmp(-0, 0),
          indexedDB.cmp(new Date(5), new Date(5))
        ].join(","));
        [["cmp-nan", function () { indexedDB.cmp(NaN, 1); }],
         ["cmp-missing", function () { indexedDB.cmp(1); }],
         ["cmp-bool", function () { indexedDB.cmp(true, 1); }]]
        .forEach(function (pair) {
          try { pair[1](); out.push(pair[0] + ":no"); }
          catch (e) { out.push(pair[0] + ":" + e.name + ":" + e.message); }
        });
        return out.join("|");
        "##,
    ),
    (
        "factory-validation",
        r##"
        var out = [];
        [["open-missing", function () { indexedDB.open(); }],
         ["open-v0", function () { indexedDB.open("x", 0); }],
         ["open-vneg", function () { indexedDB.open("x", -1); }],
         ["open-vnan", function () { indexedDB.open("x", NaN); }],
         ["open-vinf", function () { indexedDB.open("x", Infinity); }],
         ["open-vbig", function () {
            indexedDB.open("x", 18446744073709551616); }],
         ["open-sym", function () { indexedDB.open(Symbol("s")); }],
         ["del-missing", function () { indexedDB.deleteDatabase(); }]]
        .forEach(function (pair) {
          try { pair[1](); out.push(pair[0] + ":no-throw"); }
          catch (e) { out.push(pair[0] + ":" + e.name + ":" + e.message); }
        });
        var r1 = indexedDB.open("frac-db", 1.9);
        out.push("frac:" + (r1 instanceof IDBOpenDBRequest) + ":" +
          (r1 instanceof IDBRequest) + ":" + (r1 instanceof EventTarget) +
          ":" + Object.prototype.toString.call(r1) + ":" + r1.readyState +
          ":" + r1.source + ":" + r1.transaction);
        try { r1.result; out.push("pending-result:no"); }
        catch (e) { out.push("pending-result:" + e.name + ":" + e.message); }
        try { r1.error; out.push("pending-error:no"); }
        catch (e) { out.push("pending-error:" + e.name); }
        out.push("handlers:" + r1.onsuccess + ":" + r1.onupgradeneeded +
          ":" + r1.onblocked);
        var fn = function () {};
        r1.onsuccess = fn;
        out.push("handler-set:" + (r1.onsuccess === fn));
        r1.onsuccess = 42;
        out.push("handler-clear:" + r1.onsuccess);
        var p = indexedDB.databases();
        out.push("databases-promise:" + (p instanceof Promise));
        return out.join("|");
        "##,
    ),
];

const ASYNC: &[(&str, &str)] = &[
    (
        "open-upgrade-basic",
        r##"
        var reqP = globalThis.__reqP, txP = globalThis.__txP;
        var order = [];
        var req = indexedDB.open("basic-db", 1);
        req.addEventListener("upgradeneeded", function (e) {
          order.push("upgrade-listener");
          out.push("upgrade-ev:" + e.type + ":" + e.oldVersion + ":" +
            e.newVersion + ":" + (e instanceof IDBVersionChangeEvent) +
            ":" + e.bubbles + ":" + e.cancelable + ":" + e.isTrusted +
            ":" + (e.target === req) + ":" + (e.currentTarget === req));
          out.push("upgrade-req:" + req.readyState + ":" +
            (req.result instanceof IDBDatabase) + ":" +
            (req.transaction instanceof IDBTransaction) + ":" +
            req.transaction.mode + ":" + req.transaction.durability);
          var db = req.result;
          out.push("db:" + db.name + ":" + db.version + ":" +
            Object.prototype.toString.call(db) + ":" +
            (db instanceof EventTarget));
          var store = db.createObjectStore("s", { keyPath: "id" });
          out.push("store:" + store.name + ":" + store.keyPath + ":" +
            store.autoIncrement + ":" +
            Object.prototype.toString.call(store) + ":" +
            (store.transaction === req.transaction) + ":" +
            store.indexNames.length + ":" +
            Array.isArray(store.indexNames) + ":" +
            (store.indexNames instanceof DOMStringList) + ":" +
            Object.prototype.toString.call(store.indexNames));
          var idx = store.createIndex("byName", "name", { unique: true });
          out.push("index:" + idx.name + ":" + idx.keyPath + ":" +
            idx.unique + ":" + idx.multiEntry + ":" +
            (idx.objectStore === store) + ":" +
            Object.prototype.toString.call(idx));
          out.push("names:" + Array.from(db.objectStoreNames).join("+") +
            ":" + db.objectStoreNames.length + ":" +
            db.objectStoreNames.item(0) + ":" +
            db.objectStoreNames.item(9) + ":" +
            db.objectStoreNames.contains("s") + ":" +
            db.objectStoreNames.contains("nope") + ":" +
            db.objectStoreNames[0]);
          store.put({ id: 1, name: "a" });
        });
        req.onupgradeneeded = function () { order.push("upgrade-handler"); };
        req.onsuccess = function (e) {
          order.push("success");
          out.push("success-ev:" + e.type + ":" + e.bubbles + ":" +
            e.cancelable + ":" + (e instanceof Event) + ":" +
            (e instanceof IDBVersionChangeEvent));
          var db = req.result;
          out.push("after:" + req.readyState + ":" + req.error + ":" +
            req.transaction + ":" + db.version);
          var tx = db.transaction("s", "readonly",
            { durability: "relaxed" });
          out.push("tx:" + tx.mode + ":" + tx.durability + ":" +
            (tx.db === db) + ":" + tx.error + ":" +
            Array.from(tx.objectStoreNames).join("+") + ":" +
            Object.prototype.toString.call(tx) + ":" +
            (tx instanceof EventTarget));
          out.push("same-store:" +
            (tx.objectStore("s") === tx.objectStore("s")));
          var get = tx.objectStore("s").get(1);
          out.push("get-req:" + get.readyState + ":" +
            (get.source === tx.objectStore("s")) + ":" +
            (get.transaction === tx) + ":" +
            Object.prototype.toString.call(get));
          get.onsuccess = function () {
            out.push("got:" + JSON.stringify(get.result) + ":" +
              get.readyState + ":" + get.error);
          };
          tx.oncomplete = function (e2) {
            order.push("complete");
            out.push("order:" + order.join(">"));
            out.push("complete-ev:" + e2.bubbles + ":" + e2.cancelable);
            indexedDB.databases().then(function (list) {
              out.push("databases:" + JSON.stringify(list));
              db.close();
            });
          };
        };
        req.onerror = function () {
          out.push("open-error:" + req.error.name);
        };
        "##,
    ),
    (
        "crud-keys-validation",
        r##"
        var reqP = globalThis.__reqP, txP = globalThis.__txP, T = globalThis.__T;
        (async function () {
          var req = indexedDB.open("crud-db", 1);
          req.onupgradeneeded = function () {
            var db = req.result;
            db.createObjectStore("inline", { keyPath: "id" });
            db.createObjectStore("auto", { autoIncrement: true });
            db.createObjectStore("inlineAuto",
              { keyPath: "nested.id", autoIncrement: true });
            db.createObjectStore("plain");
            db.createObjectStore("compound", { keyPath: ["a", "b"] });
          };
          var db = await reqP(req);
          var tx = db.transaction(
            ["inline", "auto", "inlineAuto", "plain", "compound"],
            "readwrite");
          var inline = tx.objectStore("inline");
          out.push("add1:" + await reqP(inline.add({ id: 1, v: "a" })));
          var dup = inline.add({ id: 1, v: "dup" });
          dup.onerror = function (e) {
            e.preventDefault();
            out.push("dup:" + dup.error.name + ":" +
              (dup.error instanceof DOMException));
          };
          await new Promise(function (r) {
            dup.addEventListener("error", r);
          });
          out.push("put-undef-key:" +
            await reqP(inline.put({ id: 2, v: "b" }, undefined)));
          var auto = tx.objectStore("auto");
          out.push("auto-keys:" + await reqP(auto.add("x")) + "," +
            await reqP(auto.add("y", 10)) + "," +
            await reqP(auto.add("z")));
          var ia = tx.objectStore("inlineAuto");
          out.push("ia-key:" + await reqP(ia.put({ nested: {} })));
          out.push("ia-got:" + JSON.stringify(await reqP(ia.get(1))));
          var plain = tx.objectStore("plain");
          T("plain-nokey", function () { plain.put("v"); return "no"; });
          T("inline-extkey", function () {
            inline.put({ id: 3 }, 3); return "no"; });
          T("inline-noid", function () { inline.put({ v: 1 }); return "no"; });
          T("get-undef", function () { inline.get(undefined); return "no"; });
          T("get-null", function () { inline.get(null); return "no"; });
          T("get-nan", function () { inline.get(NaN); return "no"; });
          T("delete-undef", function () {
            inline.delete(undefined); return "no"; });
          T("put-clone", function () {
            plain.put(function () {}, "k"); return "no"; });
          out.push("plain-put:" + await reqP(plain.put("v", "k")));
          out.push("compound:" + JSON.stringify(await reqP(
            tx.objectStore("compound").put({ a: 1, b: "x", v: 9 }))));
          await txP(tx);
          var ro = db.transaction("inline");
          var ros = ro.objectStore("inline");
          T("readonly-put", function () {
            ros.put({ id: 5 }); return "no"; });
          out.push("count:" + await reqP(ros.count()));
          out.push("count-range:" + await reqP(
            ros.count(IDBKeyRange.bound(1, 1))));
          out.push("get-missing:" + await reqP(ros.get(99)));
          out.push("getkey:" + await reqP(
            ros.getKey(IDBKeyRange.lowerBound(0))));
          out.push("all:" + JSON.stringify(await reqP(ros.getAll())));
          out.push("allkeys:" + JSON.stringify(
            await reqP(ros.getAllKeys(null, 1))));
          out.push("count-null:" + await reqP(ros.count(null)));
          await txP(ro);
          T("inactive", function () { ros.get(1); return "no"; });
          var tx2 = db.transaction("inline", "readwrite");
          var s2 = tx2.objectStore("inline");
          s2.delete(IDBKeyRange.bound(1, 2));
          tx2.commit();
          T("after-commit", function () { s2.get(1); return "no"; });
          T("commit-again", function () { tx2.commit(); return "no"; });
          await txP(tx2);
          out.push("after-delete:" + await reqP(
            db.transaction("inline").objectStore("inline").count()));
          var tx3 = db.transaction("inline", "readwrite");
          tx3.objectStore("inline").put({ id: 7 });
          tx3.objectStore("inline").clear();
          await txP(tx3);
          out.push("after-clear:" + await reqP(
            db.transaction("inline").objectStore("inline").count()));
          T("tx-bad-mode", function () {
            db.transaction("inline", "bogus"); return "no"; });
          T("tx-bad-durability", function () {
            db.transaction("inline", "readonly",
              { durability: "bogus" }); return "no"; });
          T("tx-missing-store", function () {
            db.transaction("nope"); return "no"; });
          T("tx-empty", function () { db.transaction([]); return "no"; });
          T("tx-bad-scope", function () { db.transaction(42); return "no"; });
          out.push("tx-set-scope:" + db.transaction(new Set(["inline"]))
            .mode);
          T("create-outside", function () {
            db.createObjectStore("late"); return "no"; });
          T("delete-store-outside", function () {
            db.deleteObjectStore("inline"); return "no"; });
          db.close();
          T("tx-after-close", function () {
            db.transaction("inline"); return "no"; });
          out.push("done");
        })().catch(function (e) {
          out.push("async-throw:" + e.name + ":" + e.message);
        });
        "##,
    ),
    (
        "indexes-rename",
        r##"
        var reqP = globalThis.__reqP, txP = globalThis.__txP, T = globalThis.__T;
        (async function () {
          var req = indexedDB.open("index-db", 1);
          req.onupgradeneeded = function () {
            var db = req.result;
            var s = db.createObjectStore("s", { keyPath: "id" });
            s.createIndex("byTag", "tags", { multiEntry: true });
            s.createIndex("byName", "name", { unique: true });
            s.createIndex("compound", ["name", "id"]);
            T("dup-store", function () {
              db.createObjectStore("s"); return "no"; });
            T("bad-keypath", function () {
              db.createObjectStore("x", { keyPath: "a..b" }); return "no"; });
            T("auto-array", function () {
              db.createObjectStore("y",
                { keyPath: ["a"], autoIncrement: true }); return "no"; });
            T("auto-empty", function () {
              db.createObjectStore("y",
                { keyPath: "", autoIncrement: true }); return "no"; });
            T("dup-index", function () {
              s.createIndex("byName", "x"); return "no"; });
            T("multi-array", function () {
              s.createIndex("m", ["a", "b"], { multiEntry: true });
              return "no"; });
            T("bad-index-keypath", function () {
              s.createIndex("m", "a b"); return "no"; });
            var tmp = db.createObjectStore("tmp");
            tmp.createIndex("ti", "v");
            tmp.name = "tmp2";
            out.push("renamed-store:" + tmp.name + ":" +
              Array.from(db.objectStoreNames).join("+"));
            var ti = tmp.index("ti");
            ti.name = "ti2";
            out.push("renamed-index:" + ti.name + ":" +
              Array.from(tmp.indexNames).join("+"));
            T("rename-dup", function () { tmp.name = "s"; return "no"; });
            db.deleteObjectStore("tmp2");
            out.push("after-delete-store:" +
              Array.from(db.objectStoreNames).join("+"));
            T("delete-missing-store", function () {
              db.deleteObjectStore("tmp2"); return "no"; });
            s.put({ id: 1, name: "b", tags: ["x", "y", "x"] });
            s.put({ id: 2, name: "a", tags: ["y"] });
            s.put({ id: 3, name: "c", tags: [] });
            s.put({ id: 4, tags: ["x"] });
          };
          var db = await reqP(req);
          var store = db.transaction("s").objectStore("s");
          out.push("index-names:" +
            Array.from(store.indexNames).join("+"));
          var byTag = store.index("byTag");
          out.push("tag-x:" + JSON.stringify(
            (await reqP(byTag.getAll("x"))).map(function (r) {
              return r.id; })));
          out.push("tag-count:" + await reqP(byTag.count()));
          out.push("tag-keys:" + JSON.stringify(
            await reqP(byTag.getAllKeys("y"))));
          out.push("tag-getkey:" + await reqP(byTag.getKey("x")));
          var byName = store.index("byName");
          out.push("name-get:" + JSON.stringify(
            await reqP(byName.get("a"))));
          out.push("compound-get:" + JSON.stringify(
            await reqP(store.index("compound").get(["b", 1]))));
          T("missing-index", function () { store.index("nope"); return "no"; });
          T("create-index-outside", function () {
            store.createIndex("late", "x"); return "no"; });
          T("rename-outside", function () { store.name = "s2"; return "no"; });
          var tx = db.transaction("s", "readwrite");
          var ws = tx.objectStore("s");
          var bad = ws.put({ id: 9, name: "a", tags: [] });
          bad.onerror = function (e) {
            e.preventDefault();
            out.push("unique-violation:" + bad.error.name);
          };
          await txP(tx);
          out.push("unique-kept:" + await reqP(
            db.transaction("s").objectStore("s").count()));
          out.push("done");
        })().catch(function (e) {
          out.push("async-throw:" + e.name + ":" + e.message);
        });
        "##,
    ),
    (
        "unique-index-create-abort",
        r##"
        var reqP = globalThis.__reqP, txP = globalThis.__txP;
        (async function () {
          var r1 = indexedDB.open("uniq-db", 1);
          r1.onupgradeneeded = function () {
            var s = r1.result.createObjectStore("s", { keyPath: "id" });
            s.put({ id: 1, name: "dup" });
            s.put({ id: 2, name: "dup" });
          };
          var db = await reqP(r1);
          db.close();
          var r2 = indexedDB.open("uniq-db", 2);
          r2.onupgradeneeded = function () {
            var s = r2.transaction.objectStore("s");
            s.createIndex("byName", "name", { unique: true });
            r2.transaction.onabort = function () {
              out.push("upgrade-abort:" + r2.transaction.error.name);
            };
          };
          try {
            await reqP(r2);
            out.push("upgrade:no-throw");
          } catch (e) {
            out.push("upgrade-error:" + e.name);
          }
          var list = await indexedDB.databases();
          out.push("still:" + JSON.stringify(list));
          var db2 = await reqP(indexedDB.open("uniq-db", 1));
          out.push("reopen-v1:" + db2.version + ":" +
            Array.from(db2.transaction("s").objectStore("s")
              .indexNames).join("+"));
          db2.close();
          out.push("done");
        })().catch(function (e) {
          out.push("async-throw:" + e.name + ":" + e.message);
        });
        "##,
    ),
    (
        "cursors",
        r##"
        var reqP = globalThis.__reqP, txP = globalThis.__txP, T = globalThis.__T;
        function walk(req, fn) {
          return new Promise(function (res, rej) {
            var seen = [];
            req.onsuccess = function () {
              var c = req.result;
              if (!c) { res(seen); return; }
              seen.push(fn(c));
              c.continue();
            };
            req.onerror = function () { rej(req.error); };
          });
        }
        (async function () {
          var req = indexedDB.open("cursor-db", 1);
          req.onupgradeneeded = function () {
            var s = req.result.createObjectStore("s", { keyPath: "id" });
            s.createIndex("byGrp", "grp");
            [1, 2, 3, 4, 5].forEach(function (i) {
              s.put({ id: i, grp: i % 2 ? "odd" : "even", v: i * 10 });
            });
          };
          var db = await reqP(req);
          var store = db.transaction("s").objectStore("s");
          out.push("next:" + (await walk(store.openCursor(),
            function (c) { return c.key + "=" + c.value.v; })).join("+"));
          var store2 = db.transaction("s").objectStore("s");
          out.push("prev:" + (await walk(
            store2.openCursor(null, "prev"),
            function (c) { return c.key; })).join("+"));
          var idx = db.transaction("s").objectStore("s").index("byGrp");
          out.push("index-next:" + (await walk(idx.openCursor(),
            function (c) {
              return c.key + "/" + c.primaryKey + "=" + c.value.id;
            })).join("+"));
          var idx2 = db.transaction("s").objectStore("s").index("byGrp");
          out.push("index-unique:" + (await walk(
            idx2.openCursor(null, "nextunique"),
            function (c) { return c.key + "/" + c.primaryKey; }))
            .join("+"));
          var idx3 = db.transaction("s").objectStore("s").index("byGrp");
          out.push("index-prevunique:" + (await walk(
            idx3.openCursor(null, "prevunique"),
            function (c) { return c.key + "/" + c.primaryKey; }))
            .join("+"));
          var kc = db.transaction("s").objectStore("s")
            .openKeyCursor();
          var kcSeen = await walk(kc, function (c) {
            return c.key + ":" + (c instanceof IDBCursorWithValue) +
              ":" + ("value" in c) + ":" +
              Object.prototype.toString.call(c) + ":" +
              (c.request === kc) + ":" + c.direction + ":" +
              (c.source instanceof IDBObjectStore);
          });
          out.push("keycursor:" + kcSeen[0] + ":n=" + kcSeen.length);
          var tx = db.transaction("s", "readwrite");
          var ws = tx.objectStore("s");
          var creq = ws.openCursor();
          var first = await reqP(creq);
          out.push("cursor-shape:" +
            (first instanceof IDBCursorWithValue) + ":" +
            (first instanceof IDBCursor) + ":" +
            Object.prototype.toString.call(first));
          T("advance-0", function () { first.advance(0); return "no"; });
          T("advance-neg", function () { first.advance(-1); return "no"; });
          T("continue-back", function () { first.continue(1); return "no"; });
          T("continue-nan", function () { first.continue(NaN); return "no"; });
          T("cpk-store", function () {
            first.continuePrimaryKey(2, 2); return "no"; });
          out.push("update:" + await reqP(
            first.update({ id: 1, grp: "odd", v: 111 })));
          first.advance(2);
          T("double-advance", function () { first.continue(); return "no"; });
          T("key-while-advancing", function () {
            return String(first.key); });
          out.push("pending-again:" + creq.readyState);
          var third = await reqP(creq);
          out.push("advanced:" + third.key + ":" + third.value.v);
          out.push("cursor-delete:" + await reqP(third.delete()));
          third.continue(5);
          var fifth = await reqP(creq);
          out.push("continued-to:" + fifth.key);
          fifth.continue();
          out.push("end:" + await reqP(creq));
          T("continue-after-end", function () {
            fifth.continue(); return "no"; });
          await txP(tx);
          var check = db.transaction("s").objectStore("s");
          out.push("after:" + JSON.stringify(
            (await reqP(check.getAll())).map(function (r) {
              return r.id + ":" + r.v; })));
          var idxTx = db.transaction("s");
          var idxReq = idxTx.objectStore("s").index("byGrp")
            .openCursor("odd");
          var c1 = await reqP(idxReq);
          out.push("cpk-first:" + c1.key + "/" + c1.primaryKey);
          c1.continuePrimaryKey("odd", 5);
          var c2 = await reqP(idxReq);
          out.push("cpk-to:" + c2.key + "/" + c2.primaryKey);
          T("bad-direction", function () {
            db.transaction("s").objectStore("s")
              .openCursor(null, "sideways"); return "no"; });
          out.push("done");
        })().catch(function (e) {
          out.push("async-throw:" + e.name + ":" + e.message);
        });
        "##,
    ),
    (
        "getall-options-records",
        r##"
        var reqP = globalThis.__reqP, txP = globalThis.__txP, T = globalThis.__T;
        (async function () {
          var req = indexedDB.open("getall-db", 1);
          req.onupgradeneeded = function () {
            var s = req.result.createObjectStore("s", { keyPath: "id" });
            s.createIndex("byGrp", "grp");
            [1, 2, 3, 4].forEach(function (i) {
              s.put({ id: i, grp: i % 2 ? "odd" : "even" });
            });
          };
          var db = await reqP(req);
          function ids(list) {
            return list.map(function (r) { return r.id; }).join("+");
          }
          var store = db.transaction("s").objectStore("s");
          out.push("prev2:" + ids(await reqP(
            store.getAll({ direction: "prev", count: 2 }))));
          out.push("prevkeys:" + JSON.stringify(await reqP(
            store.getAllKeys({ direction: "prev", count: 2 }))));
          out.push("query-opt:" + ids(await reqP(store.getAll(
            { query: IDBKeyRange.bound(2, 3) }))));
          out.push("count0:" + (await reqP(
            store.getAll({ count: 0 }))).length);
          var idx = store.index("byGrp");
          out.push("idx-unique:" + ids(await reqP(
            idx.getAll({ direction: "nextunique" }))));
          out.push("idx-prevunique-keys:" + JSON.stringify(await reqP(
            idx.getAllKeys({ direction: "prevunique" }))));
          out.push("idx-prevunique-ids:" + ids(await reqP(
            idx.getAll({ direction: "prevunique" }))));
          out.push("idx-prev-keys:" + JSON.stringify(await reqP(
            idx.getAllKeys({ direction: "prev" }))));
          var recs = await reqP(store.getAllRecords(
            { direction: "prev", count: 2 }));
          out.push("records:" + recs.map(function (r) {
            return r.key + "/" + r.primaryKey + "=" + r.value.id + ":" +
              (r instanceof IDBRecord) + ":" +
              Object.prototype.toString.call(r);
          }).join("+"));
          var irecs = await reqP(idx.getAllRecords({ query: "odd" }));
          out.push("index-records:" + irecs.map(function (r) {
            return r.key + "/" + r.primaryKey + "=" + r.value.id;
          }).join("+"));
          out.push("records-default:" +
            (await reqP(store.getAllRecords())).length);
          T("bad-count-neg", function () {
            store.getAll(null, -1); return "no"; });
          T("bad-count-nan", function () {
            store.getAll(null, NaN); return "no"; });
          T("bad-direction", function () {
            store.getAll({ direction: "sideways" }); return "no"; });
          T("bad-options", function () {
            store.getAll(true); return "no"; });
          T("bad-query-date", function () {
            store.getAll(new Date(NaN)); return "no"; });
          out.push("frac-count:" + (await reqP(
            store.getAll(null, 2.9))).length);
          out.push("done");
        })().catch(function (e) {
          out.push("async-throw:" + e.name + ":" + e.message);
        });
        "##,
    ),
    (
        "clone-values",
        r##"
        var reqP = globalThis.__reqP, txP = globalThis.__txP, T = globalThis.__T;
        (async function () {
          var req = indexedDB.open("clone-db", 1);
          req.onupgradeneeded = function () {
            req.result.createObjectStore("s");
          };
          var db = await reqP(req);
          var tx = db.transaction("s", "readwrite");
          var s = tx.objectStore("s");
          var shared = { n: 1 };
          var cyc = { name: "cyc" };
          cyc.self = cyc;
          cyc.list = [cyc, shared, shared];
          var value = {
            date: new Date(1234567),
            blob: new Blob(["hello"], { type: "text/plain" }),
            file: new File(["data"], "f.txt",
              { type: "text/plain", lastModified: 42 }),
            buf: new Uint8Array([1, 2, 3]).buffer,
            view: new Uint16Array([513, 1027]),
            dv: new DataView(new Uint8Array([9, 8]).buffer),
            map: new Map([["k", { deep: [1] }]]),
            set: new Set([1, "two"]),
            re: /ab+c/gi,
            err: new TypeError("boom"),
            big: 9007199254740993n,
            negZero: -0, nan: NaN, inf: Infinity, undef: undefined,
            cyc: cyc, sharedA: shared, sharedB: shared,
            holes: [1, , 3]
          };
          if (typeof ImageData === "function") {
            try {
              value.img = new ImageData(
                new Uint8ClampedArray([255, 0, 0, 255]), 1, 1);
            } catch (e) { out.push("imagedata-ctor:" + e.name); }
          }
          await reqP(s.put(value, "v"));
          T("clone-fn", function () { s.put({ f: function () {} }, "x"); return "no"; });
          T("clone-sym", function () { s.put(Symbol("s"), "x"); return "no"; });
          T("clone-weak", function () { s.put(new WeakMap(), "x"); return "no"; });
          await txP(tx);
          var got = await reqP(
            db.transaction("s").objectStore("s").get("v"));
          out.push("date:" + (got.date instanceof Date) + ":" +
            got.date.getTime());
          out.push("blob:" + (got.blob instanceof Blob) + ":" +
            got.blob.size + ":" + got.blob.type + ":" +
            await got.blob.text());
          out.push("file:" + (got.file instanceof File) + ":" +
            got.file.name + ":" + got.file.size + ":" +
            got.file.lastModified + ":" + await got.file.text());
          out.push("buf:" + (got.buf instanceof ArrayBuffer) + ":" +
            Array.from(new Uint8Array(got.buf)).join(","));
          out.push("view:" + (got.view instanceof Uint16Array) + ":" +
            Array.from(got.view).join(","));
          out.push("dv:" + (got.dv instanceof DataView) + ":" +
            got.dv.getUint8(0) + "," + got.dv.getUint8(1));
          out.push("map:" + (got.map instanceof Map) + ":" +
            JSON.stringify(got.map.get("k")));
          out.push("set:" + (got.set instanceof Set) + ":" +
            Array.from(got.set).join(","));
          out.push("re:" + (got.re instanceof RegExp) + ":" +
            got.re.source + ":" + got.re.flags);
          out.push("err:" + (got.err instanceof Error) + ":" +
            got.err.name + ":" + got.err.message);
          out.push("nums:" + got.big + ":" + (1 / got.negZero) + ":" +
            got.nan + ":" + got.inf + ":" + ("undef" in got) + ":" +
            got.undef);
          out.push("cyc:" + (got.cyc.self === got.cyc) + ":" +
            (got.cyc.list[0] === got.cyc) + ":" +
            (got.cyc.list[1] === got.cyc.list[2]) + ":" +
            (got.sharedA === got.sharedB) + ":" +
            (got.sharedA === got.cyc.list[1]));
          out.push("holes:" + got.holes.length + ":" +
            (1 in got.holes) + ":" + got.holes[2]);
          if (value.img) {
            out.push("img:" + (got.img instanceof ImageData) + ":" +
              got.img.width + "x" + got.img.height + ":" +
              Array.from(got.img.data).join(","));
          }
          out.push("done");
        })().catch(function (e) {
          out.push("async-throw:" + e.name + ":" + e.message);
        });
        "##,
    ),
    (
        "errors-events-blocked",
        r##"
        var reqP = globalThis.__reqP, txP = globalThis.__txP, T = globalThis.__T;
        (async function () {
          var r1 = indexedDB.open("err-db", 2);
          r1.onupgradeneeded = function () {
            var s = r1.result.createObjectStore("s", { keyPath: "id" });
            s.createIndex("byName", "name", { unique: true });
            s.put({ id: 1, name: "a" });
          };
          var db = await reqP(r1);
          try {
            await reqP(indexedDB.open("err-db", 1));
            out.push("version:no-throw");
          } catch (e) {
            out.push("version:" + e.name + ":" +
              (e instanceof DOMException));
          }
          var order = [];
          var tx = db.transaction("s", "readwrite");
          var bad = tx.objectStore("s").add({ id: 2, name: "a" });
          bad.addEventListener("error", function (e) {
            order.push("req-listener:" + e.bubbles + ":" + e.cancelable +
              ":" + (e.currentTarget === bad) + ":" +
              (e.target === bad));
          });
          bad.onerror = function () { order.push("req-handler"); };
          tx.addEventListener("error", function (e) {
            order.push("tx-listener:" + (e.currentTarget === tx) + ":" +
              (e.target === bad));
          });
          db.addEventListener("error", function (e) {
            order.push("db-listener:" + (e.currentTarget === db));
          });
          tx.addEventListener("abort", function (e) {
            order.push("tx-abort:" + e.bubbles + ":" + tx.error.name);
          });
          db.addEventListener("abort", function () {
            order.push("db-abort");
          });
          try { await txP(tx); } catch (e) {
            out.push("tx-aborted:" + e.name);
          }
          out.push("order:" + order.join(">"));
          var tx2 = db.transaction("s", "readwrite");
          var p1 = tx2.objectStore("s").put({ id: 3, name: "c" });
          var p2 = tx2.objectStore("s").put({ id: 4, name: "d" });
          var p2err = new Promise(function (res) {
            p2.onerror = function () { res(p2.error.name); };
          });
          var tx2Done = txP(tx2);
          tx2.abort();
          T("abort-again", function () { tx2.abort(); return "no"; });
          out.push("pending-abort:" + await p2err);
          try { await tx2Done; } catch (e) {
            out.push("abort-tx:" + e.name + ":" + tx2.error.name);
          }
          out.push("abort-kept:" + await reqP(
            db.transaction("s").objectStore("s").count()));
          var blockedOrder = [];
          db.onversionchange = function (e) {
            blockedOrder.push("versionchange:" + e.oldVersion + ":" +
              e.newVersion + ":" +
              (e instanceof IDBVersionChangeEvent));
          };
          var r3 = indexedDB.open("err-db", 3);
          r3.onblocked = function (e) {
            blockedOrder.push("blocked:" + e.oldVersion + ":" +
              e.newVersion + ":" +
              (e instanceof IDBVersionChangeEvent));
            db.close();
          };
          r3.onupgradeneeded = function (e) {
            blockedOrder.push("upgrade:" + e.oldVersion + ":" +
              e.newVersion);
          };
          var db3 = await reqP(r3);
          out.push("blocked-order:" + blockedOrder.join(">") + ":v" +
            db3.version);
          db3.close();
          var del = indexedDB.deleteDatabase("err-db");
          var delEv = await new Promise(function (res, rej) {
            del.onsuccess = function (e) { res(e); };
            del.onerror = function () { rej(del.error); };
          });
          out.push("delete-ev:" + delEv.type + ":" + delEv.oldVersion +
            ":" + delEv.newVersion + ":" +
            (delEv instanceof IDBVersionChangeEvent) + ":" +
            del.result);
          out.push("databases-after:" +
            JSON.stringify(await indexedDB.databases()));
          var r4 = indexedDB.open("abort-upgrade-db", 1);
          r4.onupgradeneeded = function () {
            r4.result.createObjectStore("s");
            r4.transaction.abort();
          };
          try {
            await reqP(r4);
            out.push("abort-upgrade:no-throw");
          } catch (e) {
            out.push("abort-upgrade:" + e.name);
          }
          out.push("databases-final:" +
            JSON.stringify(await indexedDB.databases()));
          out.push("done");
        })().catch(function (e) {
          out.push("async-throw:" + e.name + ":" + e.message);
        });
        "##,
    ),
    (
        "dispatch-and-inactive",
        r##"
        var reqP = globalThis.__reqP, txP = globalThis.__txP, T = globalThis.__T;
        (async function () {
          var req = indexedDB.open("dispatch-db", 1);
          req.onupgradeneeded = function () {
            req.result.createObjectStore("s", { keyPath: "id" });
          };
          var db = await reqP(req);
          var seen = [];
          db.addEventListener("custom", function (e) {
            seen.push("listener:" + e.detail + ":" +
              (e.currentTarget === db) + ":" + e.isTrusted);
          }, { once: true });
          var ev = new CustomEvent("custom", { detail: 7 });
          out.push("dispatch:" + db.dispatchEvent(ev) + ":" +
            seen.join(","));
          out.push("dispatch-once:" +
            db.dispatchEvent(new CustomEvent("custom",
              { detail: 8 })) + ":" + seen.length);
          T("dispatch-bad", function () {
            db.dispatchEvent({ type: "x" }); return "no"; });
          var tx = db.transaction("s", "readwrite");
          var store = tx.objectStore("s");
          var txDone = txP(tx);
          await reqP(store.put({ id: 1 }));
          out.push("await-place:" + await reqP(store.get(1))
            .then(function (r) { return r.id; }));
          await txDone;
          var tx2 = db.transaction("s", "readwrite");
          var store2 = tx2.objectStore("s");
          await new Promise(function (r) { setTimeout(r, 5); });
          T("inactive-after-timeout", function () {
            store2.put({ id: 2 }); return "no"; });
          out.push("done");
        })().catch(function (e) {
          out.push("async-throw:" + e.name + ":" + e.message);
        });
        "##,
    ),
    (
        "worker-idb",
        r##"
        var src = "(async function () {" +
          " var req = indexedDB.open('worker-db', 1);" +
          " req.onupgradeneeded = function () {" +
          "   req.result.createObjectStore('s', { keyPath: 'id' }); };" +
          " var db = await new Promise(function (res, rej) {" +
          "   req.onsuccess = function () { res(req.result); };" +
          "   req.onerror = function () { rej(req.error); }; });" +
          " var tx = db.transaction('s', 'readwrite');" +
          " tx.objectStore('s').put({ id: 1, v: 'w' });" +
          " await new Promise(function (res) {" +
          "   tx.oncomplete = res; });" +
          " var get = db.transaction('s').objectStore('s').get(1);" +
          " var got = await new Promise(function (res) {" +
          "   get.onsuccess = function () { res(get.result); }; });" +
          " postMessage(typeof indexedDB + ':' +" +
          "   Object.prototype.toString.call(indexedDB) + ':' +" +
          "   typeof IDBVersionChangeEvent + ':' + got.v);" +
          " db.close();" +
          "})().catch(function (e) {" +
          " postMessage('worker-error:' + e.name + ':' + e.message); });";
        var url = URL.createObjectURL(
          new Blob([src], { type: "text/javascript" }));
        var w = new Worker(url);
        w.onmessage = function (e) {
          out.push("worker:" + e.data);
          w.terminate();
        };
        w.onerror = function (e) {
          out.push("worker-onerror:" + e.message);
        };
        "##,
    ),
];

#[test]
fn indexeddb_sync_differential() {
    let (mut _guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, SYNC, 0);
    report("sync", SYNC.len(), &mismatches);
}

#[test]
fn indexeddb_async_differential() {
    let (mut _guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, ASYNC, 1);
    report("async", ASYNC.len(), &mismatches);
}

#[test]
fn indexeddb_reset_restores_shape() {
    let (mut _guard, mut realm) = realm();
    tok_setup(&mut realm);
    let script = "typeof indexedDB + '/' + \
        Object.prototype.toString.call(indexedDB) + '/' + \
        typeof IDBVersionChangeEvent + '/' + \
        typeof IDBRecord + '/' + \
        IDBKeyRange.bound(1, 2).upper";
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
    assert!(
        format!("{after:?}").contains("object/[object IDBFactory]/function/function/2"),
        "{after:?}"
    );
}
