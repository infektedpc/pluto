//! Selection/Range/DataTransfer/clipboard round R7
//! differential tests (Erin 2026-12-18 "continue to do
//! rounds and rounds of js api's"; ranking + audit in
//! tok-js/docs/WEB-API-NEXT.md — Selection 56, Range 57,
//! DataTransfer 63, Clipboard 64, DragEvent/
//! ClipboardEvent 72). The Range/Selection core already
//! existed in both engines (QuickJS bindings/range.rs,
//! tok-js dom_prelude stage K) with divergent shape and
//! tok-only methods; one shared family file
//! (src/bindings/selection_family.js, QuickJS via
//! api178.rs, tok-js prelude part 20) is the shape +
//! missing-surface layer pinned identically in both.
//! Clipboard has no host backend: every operation must
//! reject NotAllowedError, never a fake grant.

use std::sync::Mutex;

use pluto_js::{EvalKind, JsEngine, JsValue, RealmConfig, TabJs, TokJsRealm};

static LOCK: Mutex<()> = Mutex::new(());

fn realm() -> (std::sync::MutexGuard<'static, ()>, TokJsRealm) {
    let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    (guard, TokJsRealm::new().expect("claim tok-js realm"))
}

const DIFF_DOC: &str = "<!doctype html><html><head><title>Test Page</title></head><body><div id=a>hello <b id=b>bold</b> world</div><p id=p>para</p></body></html>";

fn diff_host() -> pluto_js::bindings::test_host::TestHost {
    pluto_js::bindings::test_host::TestHost::from_html(DIFF_DOC)
}

/// Origin so URLPattern/URL base resolution matches; fetch
/// always fails (no network in these scripts).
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
    // script_errors first: take_console_lines drains them
    // into ("error", ...) console lines.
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
    mode: u8, // 0 sync, 1 async
) -> Vec<(String, String, String)> {
    let mut mismatches = Vec::new();
    for (name, script) in scripts {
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
        eprintln!("selection {label}: {total}/{total} identical");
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
        "selection-presence",
        r##"
      var ifaces = ["Selection","Range","AbstractRange",
        "StaticRange","DataTransfer","DataTransferItem",
        "DataTransferItemList","DragEvent","ClipboardEvent",
        "Clipboard","ClipboardItem","InputEvent","FileList",
        "CaretPosition"];
      var missing = ifaces.filter(function (n) {
        return typeof globalThis[n] !== "function";
      });
      var shape = ifaces.map(function (n) {
        var c = globalThis[n];
        var d = Object.getOwnPropertyDescriptor(globalThis, n);
        return n + ":" + c.name + "/" + c.length + "/" +
          d.writable + "/" + d.enumerable + "/" +
          d.configurable;
      }).join(",");
      return "missing=" + missing.join(",") + " " + shape;
    "##,
    ),
    (
        "selection-illegal-ctors",
        r##"
      var out = [];
      ["Selection","AbstractRange","DataTransferItem",
       "DataTransferItemList","Clipboard","FileList",
       "CaretPosition"].forEach(function (n) {
        try { new globalThis[n](); out.push(n + ":no-throw"); }
        catch (e) { out.push(n + ":" + e.name + ":" +
          e.message); }
      });
      ["Range","StaticRange","DataTransfer","DragEvent",
       "ClipboardEvent","InputEvent","ClipboardItem"]
      .forEach(function (n) {
        try { globalThis[n](); out.push(n + "-nocall:no"); }
        catch (e) { out.push(n + "-nocall:" + e.name); }
      });
      return out.join("|");
    "##,
    ),
    (
        "range-shape",
        r##"
      var out = [];
      var r = new Range();
      out.push([r instanceof Range, r instanceof AbstractRange,
        r instanceof StaticRange,
        Object.prototype.toString.call(r),
        r.constructor === Range, r.collapsed,
        r.startContainer === document, r.startOffset,
        r.endContainer === document, r.endOffset,
        Object.keys(r).join(",")].join("/"));
      out.push("chain=" +
        (Object.getPrototypeOf(Range.prototype) ===
          AbstractRange.prototype) + "/" +
        (Object.getPrototypeOf(StaticRange.prototype) ===
          AbstractRange.prototype) + "/" +
        (Object.getPrototypeOf(AbstractRange.prototype) ===
          Object.prototype) + "/" +
        (Object.getPrototypeOf(Range) === AbstractRange) +
        "/" + (Object.getPrototypeOf(StaticRange) ===
          AbstractRange));
      out.push("abstract=" +
        Object.getOwnPropertyNames(
          AbstractRange.prototype).sort().join(","));
      out.push("range=" +
        Object.getOwnPropertyNames(
          Range.prototype).sort().join(","));
      var d = Object.getOwnPropertyDescriptor(
        AbstractRange.prototype, "startContainer");
      out.push("desc=" + [typeof d.get, d.get.name,
        d.enumerable, d.configurable,
        Object.getOwnPropertyDescriptor(
          Range.prototype, "startContainer")].join("/"));
      out.push("consts=" + [Range.START_TO_START,
        Range.START_TO_END, Range.END_TO_END,
        Range.END_TO_START, r.START_TO_START,
        Range.prototype.END_TO_START].join(","));
      var cd = Object.getOwnPropertyDescriptor(
        Range, "START_TO_START");
      out.push("constdesc=" + [cd.writable, cd.enumerable,
        cd.configurable].join("/"));
      var md = Object.getOwnPropertyDescriptor(
        Range.prototype, "setStart");
      out.push("method=" + [md.value.name, md.value.length,
        md.writable, md.enumerable, md.configurable,
        Range.prototype.collapse.length,
        Range.prototype.compareBoundaryPoints.length]
        .join("/"));
      class MyRange extends Range {}
      var sub = new MyRange();
      out.push("sub=" + [sub instanceof MyRange,
        sub instanceof Range, sub.collapsed].join("/"));
      return out.join("|");
    "##,
    ),
    (
        "static-range",
        r##"
      var a = document.getElementById("a");
      var t = a.firstChild;
      var sr = new StaticRange({ startContainer: t,
        startOffset: 1, endContainer: t, endOffset: 4 });
      var out = [[sr instanceof StaticRange,
        sr instanceof AbstractRange, sr instanceof Range,
        Object.prototype.toString.call(sr),
        sr.constructor === StaticRange,
        sr.startContainer === t, sr.startOffset,
        sr.endContainer === t, sr.endOffset, sr.collapsed,
        Object.keys(sr).join(",")].join("/")];
      var collapsed = new StaticRange({
        startContainer: a, startOffset: 1,
        endContainer: a, endOffset: 1 });
      out.push("collapsed=" + collapsed.collapsed);
      function attempt(label, fn) {
        try { fn(); out.push(label + ":no-throw"); }
        catch (e) { out.push(label + ":" + e.name + ":" +
          e.message); }
      }
      attempt("noinit", function () { new StaticRange(); });
      attempt("nonnode", function () {
        new StaticRange({ startContainer: {}, startOffset: 0,
          endContainer: t, endOffset: 0 });
      });
      attempt("offset", function () {
        new StaticRange({ startContainer: t,
          startOffset: 99, endContainer: t, endOffset: 0 });
      });
      attempt("doctype", function () {
        new StaticRange({ startContainer: document.doctype,
          startOffset: 0, endContainer: t, endOffset: 0 });
      });
      class MyStatic extends StaticRange {}
      var sub = new MyStatic({ startContainer: t,
        startOffset: 0, endContainer: t, endOffset: 2 });
      out.push("sub=" + [sub instanceof MyStatic,
        sub instanceof StaticRange, sub.endOffset].join("/"));
      return out.join("|");
    "##,
    ),
    (
        "range-behaviour",
        r##"
      var a = document.getElementById("a");
      var b = document.getElementById("b");
      var t = a.firstChild;
      var out = [];
      var r = document.createRange();
      r.setStart(t, 1); r.setEnd(t, 4);
      out.push([String(r), r.collapsed,
        r.commonAncestorContainer === t].join("/"));
      r.setStart(t, 5);
      out.push("normalize=" + [r.startOffset, r.endOffset,
        r.collapsed].join("/"));
      r.setEnd(t, 2);
      out.push("normalize2=" + [r.startOffset, r.endOffset]
        .join("/"));
      r.selectNode(b);
      out.push("selectNode=" + [r.startContainer === a,
        r.startOffset, r.endOffset, String(r)].join("/"));
      r.selectNodeContents(a);
      out.push("contents=" + [String(r),
        r.commonAncestorContainer === a].join("/"));
      r.setStartBefore(b); r.setEndAfter(b);
      out.push("beforeafter=" + [r.startOffset, r.endOffset,
        String(r)].join("/"));
      r.setStartAfter(b); r.setEndBefore(b);
      out.push("afterbefore=" + [r.startOffset, r.endOffset,
        r.collapsed].join("/"));
      var r1 = document.createRange();
      r1.setStart(t, 1); r1.setEnd(t, 4);
      var r2 = r1.cloneRange();
      r2.setEnd(t, 5);
      out.push("clone=" + [String(r1), String(r2),
        r1 === r2].join("/"));
      out.push("compare=" + [
        r1.compareBoundaryPoints(Range.START_TO_START, r2),
        r1.compareBoundaryPoints(Range.START_TO_END, r2),
        r1.compareBoundaryPoints(Range.END_TO_END, r2),
        r1.compareBoundaryPoints(Range.END_TO_START, r2)]
        .join(","));
      try { r1.compareBoundaryPoints(9, r2);
        out.push("badhow:no"); }
      catch (e) { out.push("badhow:" + e.name); }
      try {
        r1.compareBoundaryPoints(0, new StaticRange({
          startContainer: t, startOffset: 0,
          endContainer: t, endOffset: 1 }));
        out.push("staticarg:no");
      } catch (e) { out.push("staticarg:" + e.name + ":" +
        e.message); }
      r1.collapse(1);
      out.push("collapse-coerce=" + [r1.collapsed,
        r1.startOffset].join("/"));
      try { r1.setStart(t, 99); out.push("badoffset:no"); }
      catch (e) { out.push("badoffset:" + e.name); }
      try { r1.setStart({}, 0); out.push("badnode:no"); }
      catch (e) { out.push("badnode:" + e.name + ":" +
        e.message); }
      return out.join("|");
    "##,
    ),
    (
        "range-contents",
        r##"
      var a = document.getElementById("a");
      var t = a.firstChild;
      var out = [];
      var r = document.createRange();
      r.setStart(t, 1); r.setEnd(t, 4);
      var frag = r.cloneContents();
      out.push("clone=" + [frag.nodeType, frag.textContent,
        String(r)].join("/"));
      var extracted = r.extractContents();
      out.push("extract=" + [extracted.textContent,
        t.data, r.collapsed, r.startOffset].join("/"));
      var r2 = document.createRange();
      r2.selectNodeContents(document.getElementById("p"));
      out.push("delete-ret=" + r2.deleteContents());
      out.push("deleted=" +
        document.getElementById("p").textContent.length);
      var r3 = document.createRange();
      r3.setStart(t, 1); r3.collapse(true);
      var inserted = document.createElement("i");
      inserted.textContent = "X";
      r3.insertNode(inserted);
      out.push("insert=" + a.innerHTML);
      var r4 = document.createRange();
      var world = a.lastChild;
      r4.setStart(world, 1); r4.setEnd(world, 4);
      var span = document.createElement("span");
      r4.surroundContents(span);
      out.push("surround=" + [a.innerHTML,
        r4.startContainer === a, String(r4)].join("/"));
      var r5 = document.createRange();
      r5.setStart(t, 0);
      r5.setEnd(world, 2);
      try {
        r5.surroundContents(document.createElement("u"));
        out.push("badsurround:no");
      } catch (e) { out.push("badsurround:" + e.name); }
      var r6 = document.createRange();
      r6.selectNodeContents(a);
      var ctx = r6.createContextualFragment("<b>ctx</b> tail");
      out.push("contextual=" + [ctx.nodeType,
        ctx.childNodes.length, ctx.textContent].join("/"));
      return out.join("|");
    "##,
    ),
    (
        "range-point",
        r##"
      var a = document.getElementById("a");
      var b = document.getElementById("b");
      var t = a.firstChild;
      var r = document.createRange();
      r.setStart(t, 1); r.setEnd(t, 4);
      var out = [[r.intersectsNode(t), r.intersectsNode(b),
        r.intersectsNode(a),
        r.intersectsNode(document.getElementById("p"))]
        .join("/")];
      out.push("comparePoint=" + [r.comparePoint(t, 0),
        r.comparePoint(t, 1), r.comparePoint(t, 4),
        r.comparePoint(t, 5), r.comparePoint(b, 0)]
        .join(","));
      out.push("isPoint=" + [r.isPointInRange(t, 0),
        r.isPointInRange(t, 1), r.isPointInRange(t, 4),
        r.isPointInRange(t, 5)].join(","));
      var detached = document.createElement("div");
      detached.textContent = "away";
      out.push("detached=" + [r.intersectsNode(detached),
        r.isPointInRange(detached.firstChild, 1)].join("/"));
      try { r.comparePoint(detached.firstChild, 1);
        out.push("wrongdoc:no"); }
      catch (e) { out.push("wrongdoc:" + e.name); }
      try { r.comparePoint(t, 99); out.push("badoffset:no"); }
      catch (e) { out.push("badoffset:" + e.name); }
      out.push("detach=" + r.detach());
      try { Range.prototype.intersectsNode.call({}, t);
        out.push("brand:no"); }
      catch (e) { out.push("brand:" + e.name + ":" +
        e.message); }
      return out.join("|");
    "##,
    ),
    (
        "range-rects",
        r##"
      var r = document.createRange();
      r.selectNodeContents(document.getElementById("a"));
      var rect = r.getBoundingClientRect();
      var list = r.getClientRects();
      var out = [[rect instanceof DOMRect,
        Object.prototype.toString.call(rect), rect.x, rect.y,
        rect.width, rect.height, rect.right, rect.bottom]
        .join("/")];
      out.push([list instanceof DOMRectList,
        Object.prototype.toString.call(list), list.length,
        list[0] instanceof DOMRect, list.item(0) === list[0],
        list.item(9), Array.isArray(list)].join("/"));
      var seen = [];
      list.forEach(function (item, i) {
        seen.push(i + ":" + item.width);
      });
      var values = [];
      var it = list.values();
      var step;
      while (!(step = it.next()).done) {
        values.push(step.value.height);
      }
      out.push("iter=" + seen.join(",") + "/" +
        values.join(","));
      var empty = document.createRange();
      empty.setStart(document.getElementById("p"), 0);
      empty.collapse(true);
      var emptyRect = empty.getBoundingClientRect();
      out.push("empty=" + [empty.getClientRects().length,
        emptyRect.width, emptyRect.height].join("/"));
      return out.join("|");
    "##,
    ),
    (
        "selection-shape",
        r##"
      var s = getSelection();
      var out = [[s instanceof Selection,
        Object.prototype.toString.call(s),
        s.constructor === Selection,
        s === document.getSelection(),
        Object.keys(s).join(",")].join("/")];
      out.push("members=" + Object.getOwnPropertyNames(
        Selection.prototype).sort().join(","));
      var d = Object.getOwnPropertyDescriptor(
        Selection.prototype, "anchorNode");
      out.push("desc=" + [typeof d.get, d.get.name,
        d.enumerable, d.configurable].join("/"));
      out.push("lengths=" + [
        Selection.prototype.getRangeAt.length,
        Selection.prototype.collapse.length,
        Selection.prototype.extend.length,
        Selection.prototype.setBaseAndExtent.length,
        Selection.prototype.containsNode.length,
        Selection.prototype.modify.length,
        Selection.prototype.setPosition.length].join(","));
      out.push("getSelection=" + [
        getSelection.name, getSelection.length,
        Object.getOwnPropertyDescriptor(
          globalThis, "getSelection").enumerable,
        document.getSelection.name,
        document.createRange.name].join("/"));
      try { Selection.prototype.removeAllRanges.call({});
        out.push("brand:no"); }
      catch (e) { out.push("brand:" + e.name + ":" +
        e.message); }
      try {
        Object.getOwnPropertyDescriptor(
          Selection.prototype, "rangeCount").get.call({});
        out.push("getterbrand:no");
      } catch (e) { out.push("getterbrand:" + e.name); }
      return out.join("|");
    "##,
    ),
    (
        "selection-behaviour",
        r##"
      var s = getSelection();
      var a = document.getElementById("a");
      var t = a.firstChild;
      var out = [[s.rangeCount, s.type, s.direction,
        s.anchorNode, s.anchorOffset, s.isCollapsed,
        String(s)].join("/")];
      s.setBaseAndExtent(t, 4, t, 1);
      out.push("backward=" + [s.anchorOffset, s.focusOffset,
        String(s), s.type, s.direction, s.rangeCount,
        s.getRangeAt(0) === s.getRangeAt(0)].join("/"));
      s.extend(t, 5);
      out.push("extend=" + [s.anchorOffset, s.focusOffset,
        String(s), s.direction].join("/"));
      s.collapse(t, 2);
      out.push("collapse=" + [s.isCollapsed, s.type,
        s.rangeCount].join("/"));
      s.collapse(null);
      out.push("collapse-null=" + [s.rangeCount, s.type,
        s.anchorNode].join("/"));
      s.setPosition(t, 3);
      out.push("setPosition=" + [s.anchorOffset,
        s.isCollapsed].join("/"));
      s.empty();
      out.push("empty=" + s.rangeCount);
      var r1 = document.createRange();
      r1.selectNodeContents(a);
      var r2 = document.createRange();
      r2.selectNodeContents(document.getElementById("p"));
      s.addRange(r1); s.addRange(r2); s.addRange(r1);
      out.push("add=" + [s.rangeCount,
        s.getRangeAt(1) === r2, String(s)].join("/"));
      s.removeRange(r1);
      out.push("remove=" + [s.rangeCount, String(s),
        s.anchorNode === document.getElementById("p")]
        .join("/"));
      try { s.getRangeAt(5); out.push("badrange:no"); }
      catch (e) { out.push("badrange:" + e.name); }
      try { s.addRange({}); out.push("badadd:no"); }
      catch (e) { out.push("badadd:" + e.name + ":" +
        e.message); }
      s.selectAllChildren(a);
      out.push("contains=" + [s.containsNode(t),
        s.containsNode(a), s.containsNode(a, 1),
        s.containsNode(document.getElementById("p"))]
        .join("/"));
      s.collapseToStart();
      out.push("toStart=" + [s.isCollapsed,
        s.anchorNode === a, s.anchorOffset].join("/"));
      s.selectAllChildren(a);
      s.collapseToEnd();
      out.push("toEnd=" + [s.isCollapsed,
        s.anchorNode === a, s.anchorOffset].join("/"));
      s.removeAllRanges();
      try { s.collapseToStart(); out.push("nostart:no"); }
      catch (e) { out.push("nostart:" + e.name); }
      return out.join("|");
    "##,
    ),
    (
        "selection-modify-delete",
        r##"
      var s = getSelection();
      var a = document.getElementById("a");
      var t = a.firstChild;
      var out = [];
      s.collapse(t, 1);
      s.modify("extend", "forward", "character");
      out.push("char=" + [s.anchorOffset, s.focusOffset,
        String(s)].join("/"));
      s.modify("extend", "forward", "word");
      out.push("word=" + [s.anchorOffset, s.focusOffset,
        String(s)].join("/"));
      s.modify("move", "backward", "character");
      out.push("move=" + [s.anchorOffset, s.focusOffset,
        s.isCollapsed].join("/"));
      s.modify("extend", "backward", "word");
      out.push("backword=" + [s.anchorOffset, s.focusOffset,
        String(s), s.direction].join("/"));
      s.modify("move", "forward", "document");
      out.push("document=" + [s.focusNode.data,
        s.focusOffset, s.isCollapsed].join("/"));
      s.modify("move", "backward", "documentboundary");
      out.push("docstart=" + [s.focusNode === t,
        s.focusOffset].join("/"));
      s.selectAllChildren(document.getElementById("p"));
      s.deleteFromDocument();
      out.push("delete=" + [
        document.getElementById("p").textContent.length,
        s.isCollapsed, String(s)].join("/"));
      return out.join("|");
    "##,
    ),
    (
        "datatransfer",
        r##"
      var dt = new DataTransfer();
      var out = [[dt instanceof DataTransfer,
        Object.prototype.toString.call(dt),
        dt.constructor === DataTransfer,
        Object.keys(dt).join(","), dt.dropEffect,
        dt.effectAllowed, dt.types.length,
        dt.items instanceof DataTransferItemList,
        dt.files instanceof FileList, dt.items.length,
        dt.files.length, dt.items === dt.items,
        dt.files === dt.files].join("/")];
      out.push("members=" + Object.getOwnPropertyNames(
        DataTransfer.prototype).sort().join(","));
      dt.setData("text", "hello");
      dt.setData("TEXT/PLAIN", "world");
      dt.setData("url", "https://example.com/");
      dt.setData("text/html", "<b>x</b>");
      out.push("data=" + [dt.getData("text"),
        dt.getData("text/plain"), dt.getData("URL"),
        dt.getData("text/uri-list"), dt.getData("missing"),
        dt.types.join(","), Object.isFrozen(dt.types),
        dt.types === dt.types].join("/"));
      out.push("items=" + [dt.items.length,
        dt.items[0] instanceof DataTransferItem,
        Object.prototype.toString.call(dt.items[0]),
        dt.items[0].kind, dt.items[0].type,
        dt.items[0] === dt.items[0],
        dt.items.item(1).type, dt.items.item(9)].join("/"));
      var dup = dt.items.add("again", "text/plain");
      var added = dt.items.add("data", "application/x-test");
      out.push("add=" + [dup, added === dt.items[3],
        dt.getData("application/x-test"), dt.types.join(",")]
        .join("/"));
      var file = new File(["hi"], "a.txt",
        { type: "text/plain" });
      var fileItem = dt.items.add(file);
      out.push("file=" + [fileItem.kind, fileItem.type,
        fileItem.getAsFile() === file, dt.files.length,
        dt.files[0] === file, dt.files.item(0) === file,
        dt.types.join(",")].join("/"));
      dt.clearData("text");
      out.push("clear-one=" + [dt.getData("text/plain"),
        dt.types.join(","), dt.items.length].join("/"));
      dt.clearData();
      out.push("clear-strings=" + [dt.types.join(","),
        dt.items.length, dt.files.length].join("/"));
      dt.items.remove(0);
      out.push("remove=" + [dt.items.length,
        dt.files.length, dt.types.length].join("/"));
      dt.items.add("x", "text/plain");
      dt.items.clear();
      out.push("clear=" + [dt.items.length, dt.types.length]
        .join("/"));
      dt.dropEffect = "copy";
      dt.effectAllowed = "copyMove";
      out.push("effects=" + dt.dropEffect + "/" +
        dt.effectAllowed);
      try { dt.dropEffect = "bogus"; out.push("badenum:no"); }
      catch (e) { out.push("badenum:" + e.name + ":" +
        e.message); }
      try { dt.effectAllowed = "bogus";
        out.push("badenum2:no"); }
      catch (e) { out.push("badenum2:" + e.name); }
      dt.setDragImage(document.getElementById("a"), 1, 2);
      out.push("dragimage=ok");
      try { dt.setDragImage({}, 0, 0);
        out.push("baddragimage:no"); }
      catch (e) { out.push("baddragimage:" + e.name); }
      try { DataTransfer.prototype.setData.call({}, "t", "x");
        out.push("brand:no"); }
      catch (e) { out.push("brand:" + e.name + ":" +
        e.message); }
      class MyDT extends DataTransfer {}
      var sub = new MyDT();
      sub.setData("text/plain", "sub");
      out.push("sub=" + [sub instanceof MyDT,
        sub instanceof DataTransfer, sub.getData("text")]
        .join("/"));
      return out.join("|");
    "##,
    ),
    (
        "drag-clip-input-events",
        r##"
      var dt = new DataTransfer();
      dt.setData("text/plain", "payload");
      var out = [];
      var de = new DragEvent("dragstart", {
        dataTransfer: dt, clientX: 5, clientY: 6,
        bubbles: true, cancelable: true });
      out.push([de instanceof DragEvent,
        de instanceof MouseEvent, de instanceof UIEvent,
        de instanceof Event,
        Object.prototype.toString.call(de),
        de.constructor === DragEvent, de.dataTransfer === dt,
        de.clientX, de.clientY, de.type, de.bubbles,
        Object.keys(de).join(",")].join("/"));
      out.push("dragchain=" +
        (Object.getPrototypeOf(DragEvent.prototype) ===
          MouseEvent.prototype) + "/" +
        (Object.getPrototypeOf(DragEvent) === MouseEvent));
      var de2 = new DragEvent("drag");
      out.push("dragdefault=" + de2.dataTransfer);
      var ce = new ClipboardEvent("paste",
        { clipboardData: dt, bubbles: true });
      out.push([ce instanceof ClipboardEvent,
        ce instanceof Event,
        Object.prototype.toString.call(ce),
        ce.clipboardData === dt, ce.type].join("/"));
      out.push("clipdefault=" +
        new ClipboardEvent("copy").clipboardData);
      try { new DragEvent("drag", { dataTransfer: {} });
        out.push("baddt:no"); }
      catch (e) { out.push("baddt:" + e.name + ":" +
        e.message); }
      try { new ClipboardEvent("paste",
          { clipboardData: "x" });
        out.push("badcd:no"); }
      catch (e) { out.push("badcd:" + e.name); }
      var t = document.getElementById("a").firstChild;
      var sr = new StaticRange({ startContainer: t,
        startOffset: 0, endContainer: t, endOffset: 2 });
      var ie = new InputEvent("beforeinput", {
        data: "x", inputType: "insertText",
        isComposing: true, bubbles: true, cancelable: true,
        targetRanges: [sr] });
      out.push([ie instanceof InputEvent,
        ie instanceof UIEvent, ie instanceof Event,
        Object.prototype.toString.call(ie), ie.data,
        ie.inputType, ie.isComposing, ie.detail, ie.view,
        ie.getTargetRanges().length,
        ie.getTargetRanges()[0] === sr,
        ie.getTargetRanges() === ie.getTargetRanges()]
        .join("/"));
      out.push("inputchain=" +
        (Object.getPrototypeOf(InputEvent.prototype) ===
          UIEvent.prototype) + "/" +
        (Object.getPrototypeOf(InputEvent) === UIEvent));
      var ie2 = new InputEvent("input");
      out.push("inputdefault=" + [ie2.data, ie2.inputType,
        ie2.isComposing, ie2.getTargetRanges().length]
        .join("/"));
      try { new InputEvent("input",
          { targetRanges: [{}] });
        out.push("badranges:no"); }
      catch (e) { out.push("badranges:" + e.name); }
      class MyDrag extends DragEvent {}
      var sub = new MyDrag("dragstart", { dataTransfer: dt });
      out.push("sub=" + [sub instanceof MyDrag,
        sub instanceof DragEvent,
        sub.dataTransfer === dt].join("/"));
      return out.join("|");
    "##,
    ),
    (
        "clipboard-shape",
        r##"
      var c = navigator.clipboard;
      var out = [[c instanceof Clipboard,
        c instanceof EventTarget,
        Object.prototype.toString.call(c),
        c.constructor === Clipboard,
        navigator.clipboard === c, Object.keys(c).join(",")]
        .join("/")];
      out.push("chain=" +
        (Object.getPrototypeOf(Clipboard.prototype) ===
          EventTarget.prototype) + "/" +
        (Object.getPrototypeOf(Clipboard) === EventTarget));
      out.push("members=" + Object.getOwnPropertyNames(
        Clipboard.prototype).sort().join(","));
      out.push("lengths=" + [c.read.length, c.readText.length,
        c.write.length, c.writeText.length].join(","));
      var navDesc = Object.getOwnPropertyDescriptor(
        Navigator.prototype, "clipboard");
      out.push("navdesc=" + [typeof navDesc.get,
        navDesc.enumerable, navDesc.configurable,
        Object.prototype.hasOwnProperty.call(
          navigator, "clipboard")].join("/"));
      var item = new ClipboardItem({
        "text/plain": "hello",
        "text/html": new Blob(["<b>hi</b>"],
          { type: "text/html" }) });
      out.push("item=" + [item instanceof ClipboardItem,
        Object.prototype.toString.call(item),
        item.types.join(","), Object.isFrozen(item.types),
        item.presentationStyle].join("/"));
      var styled = new ClipboardItem(
        { "image/png": new Blob(["x"], { type: "image/png" }) },
        { presentationStyle: "inline" });
      out.push("styled=" + styled.presentationStyle);
      out.push("supports=" + [
        ClipboardItem.supports("text/plain"),
        ClipboardItem.supports("image/png"),
        ClipboardItem.supports("application/x-nope"),
        ClipboardItem.supports("web application/x-custom")]
        .join(","));
      function attempt(label, fn) {
        try { fn(); out.push(label + ":no-throw"); }
        catch (e) { out.push(label + ":" + e.name + ":" +
          e.message); }
      }
      attempt("empty", function () { new ClipboardItem({}); });
      attempt("unsupported", function () {
        new ClipboardItem({ "application/x-nope": "x" });
      });
      attempt("badstyle", function () {
        new ClipboardItem({ "text/plain": "x" },
          { presentationStyle: "bogus" });
      });
      return out.join("|");
    "##,
    ),
    (
        "exec-caret",
        r##"
      var out = [];
      var s = getSelection();
      s.selectAllChildren(document.getElementById("a"));
      out.push([document.execCommand("copy"),
        document.execCommand("cut"),
        document.execCommand("paste"),
        document.execCommand("bogus"),
        document.queryCommandSupported("copy"),
        document.queryCommandSupported("paste"),
        document.queryCommandSupported("selectAll"),
        document.queryCommandSupported("bogus"),
        document.queryCommandEnabled("copy"),
        document.queryCommandEnabled("selectAll"),
        document.queryCommandState("copy"),
        document.queryCommandValue("copy")].join("/"));
      out.push("selectall=" +
        document.execCommand("selectAll") + ":" + String(s));
      out.push("lengths=" + [document.execCommand.length,
        document.queryCommandSupported.length,
        document.caretRangeFromPoint.length,
        document.caretPositionFromPoint.length].join(","));
      var range = document.caretRangeFromPoint(1, 1);
      out.push("caretRange=" + (range === null ? "null" :
        [range instanceof Range, range.collapsed,
         range.startContainer.nodeType,
         range.startOffset].join("/")));
      var pos = document.caretPositionFromPoint(1, 1);
      out.push("caretPos=" + (pos === null ? "null" :
        [pos instanceof CaretPosition,
         Object.prototype.toString.call(pos),
         pos.offsetNode.nodeType, pos.offset,
         pos.getClientRect() instanceof DOMRect].join("/")));
      return out.join("|");
    "##,
    ),
];

const ASYNC: &[(&str, &str)] = &[
    (
        "selectionchange",
        r##"
      var changes = [];
      document.addEventListener("selectionchange",
        function (e) {
          changes.push(e.type + ":" + e.bubbles + ":" +
            (e.target === document) + ":" +
            getSelection().rangeCount);
        });
      var handlerCalls = 0;
      document.onselectionchange = function () {
        handlerCalls++;
      };
      var s = getSelection();
      var t = document.getElementById("a").firstChild;
      s.collapse(t, 1);
      s.extend(t, 3);
      Promise.resolve().then(function () {
        T("coalesced", function () {
          return changes.join(",") + "/" + handlerCalls;
        });
        s.removeAllRanges();
        return Promise.resolve();
      }).then(function () {
        return Promise.resolve();
      }).then(function () {
        T("second", function () {
          return changes.join(",") + "/" + handlerCalls +
            "/" + (typeof document.onselectionchange);
        });
        document.onselectionchange = null;
        s.collapse(t, 0);
        return Promise.resolve();
      }).then(function () {
        return Promise.resolve();
      }).then(function () {
        T("handler-cleared", function () {
          return handlerCalls + "/" + changes.length +
            "/" + document.onselectionchange;
        });
      });
    "##,
    ),
    (
        "clipboard-rejects",
        r##"
      function attempt(label, promise) {
        promise.then(function () {
          T(label, function () { return "resolved"; });
        }, function (e) {
          T(label, function () {
            return e.name + ":" + e.message;
          });
        });
      }
      attempt("readText", navigator.clipboard.readText());
      attempt("read", navigator.clipboard.read());
      attempt("writeText",
        navigator.clipboard.writeText("hello"));
      attempt("write", navigator.clipboard.write([
        new ClipboardItem({ "text/plain": "hello" })]));
      attempt("write-bad", navigator.clipboard.write(["x"]));
      attempt("brand",
        Clipboard.prototype.readText.call({}));
      navigator.permissions.query({ name: "clipboard-read" })
        .then(function (status) {
          T("perm-read", function () { return status.state; });
        });
      navigator.permissions.query({ name: "clipboard-write" })
        .then(function (status) {
          T("perm-write", function () { return status.state; });
        });
    "##,
    ),
    (
        "clipboard-item-gettype",
        r##"
      var item = new ClipboardItem({
        "text/plain": "hello",
        "text/html": Promise.resolve(
          new Blob(["<b>hi</b>"], { type: "text/html" })) });
      item.getType("text/plain").then(function (blob) {
        T("plain", function () {
          return [blob instanceof Blob, blob.type, blob.size]
            .join("/");
        });
        return blob.text();
      }).then(function (text) {
        T("plain-text", function () { return text; });
      });
      item.getType("text/html").then(function (blob) {
        return blob.text();
      }).then(function (text) {
        T("html-text", function () { return text; });
      });
      item.getType("image/png").then(function () {
        T("missing", function () { return "resolved"; });
      }, function (e) {
        T("missing", function () {
          return e.name + ":" + e.message;
        });
      });
    "##,
    ),
    (
        "datatransfer-item-async",
        r##"
      var dt = new DataTransfer();
      dt.setData("text/plain", "payload");
      var file = new File(["hi"], "a.txt",
        { type: "text/plain" });
      dt.items.add(file);
      var calls = [];
      dt.items[0].getAsString(function (data) {
        calls.push("string:" + data + ":" +
          (this === dt.items[0]));
      });
      dt.items[1].getAsString(function (data) {
        calls.push("file:" + data);
      });
      Promise.resolve().then(function () {
        return Promise.resolve();
      }).then(function () {
        T("getAsString", function () {
          return calls.join(",");
        });
      });
      try {
        dt.items[0].getAsString("nope");
        T("badcallback", function () { return "no-throw"; });
      } catch (e) {
        T("badcallback", function () { return e.name; });
      }
    "##,
    ),
    (
        "event-dispatch",
        r##"
      var a = document.getElementById("a");
      var seen = [];
      a.addEventListener("dragstart", function (e) {
        e.dataTransfer.setData("text/plain", "dragged");
        seen.push("drag:" + e.type + ":" +
          e.dataTransfer.getData("text"));
      });
      a.addEventListener("paste", function (e) {
        seen.push("paste:" +
          e.clipboardData.getData("text/plain"));
      });
      a.addEventListener("beforeinput", function (e) {
        seen.push("beforeinput:" + e.inputType + ":" +
          e.data + ":" + e.getTargetRanges().length);
      });
      var dt = new DataTransfer();
      a.dispatchEvent(new DragEvent("dragstart",
        { dataTransfer: dt, bubbles: true }));
      var paste = new DataTransfer();
      paste.setData("text/plain", "pasted");
      a.dispatchEvent(new ClipboardEvent("paste",
        { clipboardData: paste, bubbles: true }));
      var t = a.firstChild;
      a.dispatchEvent(new InputEvent("beforeinput", {
        data: "z", inputType: "insertText", bubbles: true,
        cancelable: true,
        targetRanges: [new StaticRange({
          startContainer: t, startOffset: 0,
          endContainer: t, endOffset: 1 })] }));
      T("dispatch", function () { return seen.join("|"); });
      T("dt-after", function () {
        return dt.getData("text/plain");
      });
    "##,
    ),
    (
        "selection-async-ops",
        r##"
      var s = getSelection();
      var changes = 0;
      document.addEventListener("selectionchange",
        function () { changes++; });
      document.execCommand("selectAll");
      T("selectall", function () { return String(s); });
      var t = document.getElementById("a").firstChild;
      s.collapse(t, 0);
      s.modify("extend", "forward", "word");
      T("modify", function () {
        return [s.anchorOffset, s.focusOffset, String(s)]
          .join("/");
      });
      Promise.resolve().then(function () {
        return Promise.resolve();
      }).then(function () {
        T("changes", function () { return changes; });
      });
    "##,
    ),
];

#[test]
fn selection_sync_differential() {
    let (mut _guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, SYNC, 0);
    report("sync", SYNC.len(), &mismatches);
}

#[test]
fn selection_async_differential() {
    let (mut _guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, ASYNC, 1);
    report("async", ASYNC.len(), &mismatches);
}

#[test]
fn selection_reset_restores_shape() {
    let (mut _guard, mut realm) = realm();
    tok_setup(&mut realm);
    let script = "typeof Range + '/' + \
        typeof StaticRange + '/' + \
        typeof DataTransfer + '/' + \
        (new Range()).collapsed + '/' + \
        (navigator.clipboard instanceof Clipboard)";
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
    assert!(format!("{after:?}").contains("function/function/function/true/true"));
}
