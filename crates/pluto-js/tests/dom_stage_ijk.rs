//! DOM stages I/J/K differential tests (observers, custom
//! elements/shadow, range/selection), in their own test
//! process on purpose: tok-js pools are bump-allocated with
//! no GC (CAP_FN 4096 compiled functions and friends), one
//! realm per process, and the A-H differential suite in
//! `tok_realm::tests` already brings the shared realm close
//! to a pool cap -- adding I/J/K there traps the engine
//! ("index out of bounds") in a later test. A fresh process
//! is also the honest fresh-tab shape the QuickJS side gets
//! per script. See TOK-JS-EMBEDDING.md stages I/J/K.

use std::sync::Mutex;

use pluto_js::{EvalKind, JsEngine, JsValue, RealmConfig, TabJs, TokJsRealm};

// One realm per process: serialise through one lock.
static LOCK: Mutex<()> = Mutex::new(());

fn realm() -> (std::sync::MutexGuard<'static, ()>, TokJsRealm) {
    let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    (guard, TokJsRealm::new().expect("claim tok-js realm"))
}

const DIFF_DOC: &str = "<!doctype html><html><head><title>Test Page</title></head><body><div id=\"app\" class=\"root main\" data-user-id=\"42\" data-role=\"admin\"><p id=\"para\" class=\"item lead\">Hello <b>bold</b></p><button id=\"btn\">Click</button><!--note--></div><ul id=\"list\"><li class=\"item\">one</li><li class=\"item\">two</li><li class=\"item\">three</li></ul></body></html>";

fn diff_wrap(script: &str) -> String {
    format!(
        "(function () {{ try {{ var __r = (function () {{ {script} }})(); \
         return 'ok:' + String(__r); }} catch (e) {{ \
         return 'throw:' + (e && e.name) + ':' + (e && e.message) + \
         ':' + (e && e.code); }} }})()"
    )
}

/// The identical TestHost both engines run against: fixed
/// 100x50 geometry at 0,0, scroll content 400x300 (so the
/// scroll clamp has range), and a computed-style cache for
/// #app (stage C getComputedStyle).
fn diff_host() -> pluto_js::bindings::test_host::TestHost {
    use pluto_js::host::DomHost as _;
    let mut host = pluto_js::bindings::test_host::TestHost::from_html(DIFF_DOC);
    host.metrics_scroll_size.set(Some((400.0, 300.0)));
    if let Some(app) = host.get_element_by_id("app") {
        host.computed_styles.insert(
            app,
            vec![
                ("color".to_string(), "red".to_string()),
                ("background-color".to_string(), "rgb(1, 2, 3)".to_string()),
                ("font-size".to_string(), "16px".to_string()),
                ("display".to_string(), "block".to_string()),
            ],
        );
    }
    host
}

fn diff_quick(script: &str) -> String {
    let mut tab = TabJs::new(&RealmConfig::default()).expect("quickjs tab");
    tab.set_dom_host(Box::new(diff_host()));
    let value = tab
        .eval_value(&diff_wrap(script))
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    let console = tab.take_console_lines();
    format!("{value:?}|{console:?}")
}

fn diff_tok(realm: &mut TokJsRealm, script: &str) -> String {
    realm.set_dom_host(Box::new(diff_host()));
    // The tok realm persists across scripts (one per
    // process): drop timers a previous script scheduled
    // and unpin any virtual clock so each script starts
    // from the QuickJS fresh-tab state as closely as the
    // realm allows.
    realm.set_virtual_clock(false);
    realm.set_visible(true);
    realm.take_script_errors();
    realm.take_console_lines();
    // Stage I/J/K state is realm-global too: observers,
    // custom-element definitions, selection (the reset
    // also drops timers and drains event errors).
    realm.reset_observers_custom_elements_selection();
    let value = realm
        .eval_expr(&diff_wrap(script))
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    let console = realm.take_console_lines();
    // Recorded listener errors are host-side state; the
    // reset drains them (and window.event/onerror).
    realm.reset_observers_custom_elements_selection();
    realm.clear_dom_host();
    format!("{value:?}|{console:?}")
}

/// Run every differential script on both engines; returns
/// `(name, quick, tok)` for the mismatches.
fn run_differential(
    realm: &mut TokJsRealm,
    scripts: &[(&str, &str)],
) -> Vec<(String, String, String)> {
    let mut mismatches = Vec::new();
    for (name, script) in scripts {
        let quick = diff_quick(script);
        let tok = diff_tok(realm, script);
        if quick != tok {
            mismatches.push((name.to_string(), quick, tok));
        }
    }
    mismatches
}

fn diff_async_wrap(script: &str) -> String {
    format!(
        "globalThis.__diffOut = []; \
         (function () {{ var out = globalThis.__diffOut; \
         try {{ {script} }} catch (e) {{ \
         out.push('throw:' + (e && e.name) + ':' + \
         (e && e.message)); }} }})();"
    )
}

fn diff_async_quick(script: &str) -> String {
    let mut tab = TabJs::new(&RealmConfig::default()).expect("quickjs tab");
    tab.set_dom_host(Box::new(diff_host()));
    let _ = tab.eval_script(&diff_async_wrap(script), "diff.js");
    let idle = tab.run_until_idle();
    let value = tab
        .eval_value("__diffOut.join('|')")
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    let console = tab.take_console_lines();
    // TabJs drains script errors into the console capture
    // as ("error", stack) lines; tok-js records the bare
    // message in script_errors. Compare counts and levels,
    // not stack text.
    let errors = tab.script_errors().len()
        + console.iter().filter(|(level, _)| level == "error").count();
    let console: Vec<_> = console
        .into_iter()
        .map(|(level, message)| {
            if level == "error" {
                (level, "<error>".to_string())
            } else {
                (level, message)
            }
        })
        .collect();
    format!(
        "{value:?}|{console:?}|errors={errors}|idle_ok={}",
        idle.is_ok()
    )
}

fn diff_async_tok(realm: &mut TokJsRealm, script: &str) -> String {
    realm.set_dom_host(Box::new(diff_host()));
    realm.set_visible(true);
    realm.take_script_errors();
    realm.take_console_lines();
    realm.reset_observers_custom_elements_selection();
    // Virtual clock: deterministic stepping, no sleeps.
    realm.set_virtual_clock(true);
    let _ = realm.eval(EvalKind::Classic, &diff_async_wrap(script), "diff.js");
    // The script-task turn boundary (microtask checkpoint
    // + rendering opportunity), as TabJs::eval_script.
    let _ = realm.script_task_checkpoint();
    let idle = realm.run_until_idle();
    let value = realm
        .eval_expr("__diffOut.join('|')")
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    let console = realm.take_console_lines();
    let errors = realm.take_script_errors().len()
        + console.iter().filter(|(level, _)| level == "error").count();
    let console: Vec<_> = console
        .into_iter()
        .map(|(level, message)| {
            if level == "error" {
                (level, "<error>".to_string())
            } else {
                (level, message)
            }
        })
        .collect();
    realm.set_virtual_clock(false);
    realm.reset_observers_custom_elements_selection();
    realm.clear_dom_host();
    format!(
        "{value:?}|{console:?}|errors={errors}|idle_ok={}",
        idle.is_ok()
    )
}

// --- Stages I/J/K: observers, custom elements/shadow,
// range/selection ---
//
// Sync scripts run through run_differential; async ones
// (mutation/slotchange delivery, whenDefined) through the
// stage-D async harness; resize/intersection initial
// delivery through the host-step harness below, which
// drives one resize step + one intersection gather/deliver
// on both engines, twice (initial entry, then quiet).

fn diff_host_step_quick(script: &str) -> String {
    use pluto_js::observers::{ComputedIntersection, MarginValue};
    let mut tab = TabJs::new(&RealmConfig::default()).expect("quickjs tab");
    tab.set_dom_host(Box::new(diff_host()));
    let _ = tab.eval_script(&diff_async_wrap(script), "diff.js");
    for _ in 0..2 {
        tab.run_resize_observers();
        // Geometry the worker step would measure from the
        // TestHost: every target [0,0,100,50], root the
        // element's box or the 1024x768 viewport, rootMargin
        // expanded exactly as the tok prelude expands it.
        let mut geometry = std::collections::HashMap::new();
        for (id, target, root, margin) in tab.intersection_observation_targets() {
            let root_rect = if root.is_some() {
                [0.0, 0.0, 100.0, 50.0]
            } else {
                [0.0, 0.0, 1024.0, 768.0]
            };
            let resolve = |value: MarginValue, whole: f64| match value {
                MarginValue::Px(v) => v,
                MarginValue::Percent(f) => f * whole,
            };
            let top = resolve(margin.top, root_rect[3]);
            let right = resolve(margin.right, root_rect[2]);
            let bottom = resolve(margin.bottom, root_rect[3]);
            let left = resolve(margin.left, root_rect[2]);
            let bounds = [
                root_rect[0] - left,
                root_rect[1] - top,
                root_rect[2] + left + right,
                root_rect[3] + top + bottom,
            ];
            let target_rect: [f64; 4] = [0.0, 0.0, 100.0, 50.0];
            let x1 = target_rect[0].max(bounds[0]);
            let y1 = target_rect[1].max(bounds[1]);
            let x2 = (target_rect[0] + target_rect[2]).min(bounds[0] + bounds[2]);
            let y2 = (target_rect[1] + target_rect[3]).min(bounds[1] + bounds[3]);
            let (intersection_rect, ratio) = if x2 > x1 && y2 > y1 {
                (
                    [x1, y1, x2 - x1, y2 - y1],
                    ((x2 - x1) * (y2 - y1)) / (target_rect[2] * target_rect[3]),
                )
            } else {
                ([0.0, 0.0, 0.0, 0.0], 0.0)
            };
            geometry.insert(
                (id, target),
                ComputedIntersection {
                    target_rect,
                    root_bounds: bounds,
                    intersection_rect,
                    ratio,
                    is_intersecting: ratio > 0.0,
                },
            );
        }
        tab.run_intersection_observers_with_geometry(&geometry, 0.0, (0.0, 0.0));
        tab.deliver_pending_intersection_entries();
    }
    let idle = tab.run_until_idle();
    let value = tab
        .eval_value("__diffOut.join('|')")
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    let console = tab.take_console_lines();
    let errors = tab.script_errors().len()
        + console.iter().filter(|(level, _)| level == "error").count();
    let console: Vec<_> = console
        .into_iter()
        .map(|(level, message)| {
            if level == "error" {
                (level, "<error>".to_string())
            } else {
                (level, message)
            }
        })
        .collect();
    format!(
        "{value:?}|{console:?}|errors={errors}|idle_ok={}",
        idle.is_ok()
    )
}

fn diff_host_step_tok(realm: &mut TokJsRealm, script: &str) -> String {
    realm.set_dom_host(Box::new(diff_host()));
    realm.reset_dom_state();
    realm.set_visible(true);
    realm.take_script_errors();
    realm.take_console_lines();
    realm.reset_observers_custom_elements_selection();
    realm.set_virtual_clock(true);
    let _ = realm.eval(EvalKind::Classic, &diff_async_wrap(script), "diff.js");
    let _ = realm.script_task_checkpoint();
    for _ in 0..2 {
        realm.run_resize_observers();
        realm.run_intersection_observers();
        realm.deliver_pending_intersection_entries();
    }
    let idle = realm.run_until_idle();
    let value = realm
        .eval_expr("__diffOut.join('|')")
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    let console = realm.take_console_lines();
    let errors = realm.take_script_errors().len()
        + console.iter().filter(|(level, _)| level == "error").count();
    let console: Vec<_> = console
        .into_iter()
        .map(|(level, message)| {
            if level == "error" {
                (level, "<error>".to_string())
            } else {
                (level, message)
            }
        })
        .collect();
    realm.set_virtual_clock(false);
    realm.reset_observers_custom_elements_selection();
    realm.clear_dom_host();
    format!(
        "{value:?}|{console:?}|errors={errors}|idle_ok={}",
        idle.is_ok()
    )
}

fn run_differential_host_step(
    realm: &mut TokJsRealm,
    scripts: &[(&str, &str)],
) -> Vec<(String, String, String)> {
    let mut mismatches = Vec::new();
    for (name, script) in scripts {
        let quick = diff_host_step_quick(script);
        let tok = diff_host_step_tok(realm, script);
        if quick != tok {
            mismatches.push((name.to_string(), quick, tok));
        }
    }
    mismatches
}

/// Async differential match, tolerating the known QuickJS
/// unhandled-rejection over-report (stage E note in
/// run_differential_ef): observable output identical,
/// QuickJS's only extra output is error reports.
fn async_match(quick: &str, tok: &str) -> bool {
    if quick == tok {
        return true;
    }
    if !tok.contains("|[]|errors=0|") {
        return false;
    }
    let stripped = quick
        .split("|errors=")
        .next()
        .unwrap_or(quick)
        .rsplit_once("|[")
        .map(|(value, _)| format!("{value}|[]|errors=0|idle_ok=true"));
    stripped.as_deref() == Some(tok)
}

fn report_differential(
    stage: &str,
    total: usize,
    mismatches: &[(String, String, String)],
) {
    println!(
        "dom stage {stage} differential: {}/{} scripts match",
        total - mismatches.len(),
        total
    );
    for (name, quick, tok) in mismatches {
        println!("MISMATCH {name}\n  quick: {quick}\n  tok:   {tok}");
    }
    assert!(mismatches.is_empty(), "stage {stage} mismatches above");
}

const DOM_STAGE_I_SYNC: &[(&str, &str)] = &[
    (
        "mutation-childlist-takerecords",
        r##"
      var app = document.getElementById('app');
      var seen = [];
      var mo = new MutationObserver(function (records, observer) {
        seen.push('cb:' + records.length + ':' + (observer === mo));
      });
      mo.observe(app, { childList: true });
      var span = document.createElement('span');
      app.appendChild(span);
      var records = mo.takeRecords();
      var r = records[0];
      var out = [records.length, r.type, r.target === app,
        r.addedNodes.length, r.addedNodes[0] === span,
        r.removedNodes.length, r.previousSibling.nodeType,
        r.nextSibling, r.attributeName, r.oldValue,
        Array.isArray(r.addedNodes), mo.takeRecords().length,
        seen.length];
      app.removeChild(span);
      var r2 = mo.takeRecords()[0];
      out.push(r2.type, r2.removedNodes[0] === span,
        r2.addedNodes.length);
      return out.join(',');
        "##,
    ),
    (
        "mutation-attributes-oldvalue-filter",
        r##"
      var app = document.getElementById('app');
      var mo = new MutationObserver(function () {});
      mo.observe(app, { attributes: true, attributeOldValue: true,
        attributeFilter: ['title', 'id'] });
      app.setAttribute('title', 'one');
      app.setAttribute('title', 'two');
      app.setAttribute('data-x', 'ignored');
      app.removeAttribute('title');
      var records = mo.takeRecords();
      return records.map(function (r) {
        return [r.type, r.attributeName, r.oldValue,
          r.attributeNamespace].join(':');
      }).join(',');
        "##,
    ),
    (
        "mutation-characterdata-subtree",
        r##"
      var para = document.getElementById('para');
      var mo = new MutationObserver(function () {});
      mo.observe(para, { characterData: true, subtree: true,
        characterDataOldValue: true });
      para.firstChild.data = 'Changed ';
      para.querySelector('b').firstChild.data = 'BOLD';
      var records = mo.takeRecords();
      var out = records.map(function (r) {
        return [r.type, r.target.data, r.oldValue].join(':');
      });
      var mo2 = new MutationObserver(function () {});
      mo2.observe(para, { characterData: true });
      para.firstChild.data = 'Again ';
      out.push('nosub:' + mo2.takeRecords().length);
      return out.join(',');
        "##,
    ),
    (
        "mutation-observe-errors",
        r##"
      var out = [];
      function grab(label, fn) {
        try { fn(); out.push(label + ':no-throw'); }
        catch (e) { out.push(label + ':' + e.name + ':' + e.message); }
      }
      grab('nonew', function () { MutationObserver(function () {}); });
      grab('nocb', function () { new MutationObserver('x'); });
      var mo = new MutationObserver(function () {});
      grab('notarget', function () { mo.observe(null, { childList: true }); });
      grab('plainobj', function () { mo.observe({}, { childList: true }); });
      grab('noopts', function () {
        mo.observe(document.getElementById('app'), {});
      });
      grab('detached', function () {
        mo.observe(document.createElement('div'), { childList: true });
      });
      grab('filteronly', function () {
        mo.observe(document.getElementById('app'),
          { attributeFilter: ['id'] });
      });
      var app = document.getElementById('app');
      app.setAttribute('id', 'app2');
      app.setAttribute('title', 'x');
      out.push('filter-records:' + mo.takeRecords().length);
      return out.join(',');
        "##,
    ),
    (
        "mutation-disconnect-reobserve",
        r##"
      var app = document.getElementById('app');
      var mo = new MutationObserver(function () {});
      mo.observe(app, { childList: true });
      app.appendChild(document.createElement('i'));
      mo.disconnect();
      var out = [mo.takeRecords().length];
      app.appendChild(document.createElement('i'));
      out.push(mo.takeRecords().length);
      mo.observe(app, { attributes: true });
      app.setAttribute('title', 't');
      out.push(mo.takeRecords().length);
      mo.disconnect();
      mo.disconnect();
      out.push('ok');
      return out.join(',');
        "##,
    ),
    (
        "mutation-subtree-scope",
        r##"
      var app = document.getElementById('app');
      var list = document.getElementById('list');
      var deep = new MutationObserver(function () {});
      deep.observe(document.body, { childList: true, subtree: true });
      var shallow = new MutationObserver(function () {});
      shallow.observe(document.body, { childList: true });
      list.appendChild(document.createElement('li'));
      app.setAttribute('title', 'x');
      return [deep.takeRecords().length,
        shallow.takeRecords().length].join(',');
        "##,
    ),
    (
        "resize-ctor-observe-errors",
        r##"
      var out = [];
      function grab(label, fn) {
        try { fn(); out.push(label + ':no-throw'); }
        catch (e) { out.push(label + ':' + e.name + ':' + e.message); }
      }
      grab('nonew', function () { ResizeObserver(function () {}); });
      grab('nocb', function () { new ResizeObserver(1); });
      var ro = new ResizeObserver(function () {});
      grab('text', function () {
        ro.observe(document.getElementById('para').firstChild);
      });
      grab('badbox', function () {
        ro.observe(document.getElementById('app'), { box: 'margin-box' });
      });
      grab('goodbox', function () {
        ro.observe(document.getElementById('app'),
          { box: 'border-box' });
      });
      grab('nonstringbox', function () {
        ro.observe(document.getElementById('btn'), { box: 42 });
      });
      ro.unobserve(document.getElementById('app'));
      ro.unobserve(document.getElementById('list'));
      ro.disconnect();
      out.push('ok');
      return out.join(',');
        "##,
    ),
    (
        "intersection-ctor-errors",
        r##"
      var out = [];
      function grab(label, fn) {
        try { fn(); out.push(label + ':no-throw'); }
        catch (e) { out.push(label + ':' + e.name + ':' + e.message); }
      }
      grab('nonew', function () { IntersectionObserver(function () {}); });
      grab('nocb', function () { new IntersectionObserver(null); });
      grab('badmargin', function () {
        new IntersectionObserver(function () {},
          { rootMargin: '10em' });
      });
      grab('badmargin2', function () {
        new IntersectionObserver(function () {},
          { rootMargin: '1px 2px 3px 4px 5px' });
      });
      grab('threshold-range', function () {
        new IntersectionObserver(function () {}, { threshold: 1.5 });
      });
      grab('threshold-neg', function () {
        new IntersectionObserver(function () {},
          { threshold: [0, -0.1] });
      });
      grab('root-text', function () {
        new IntersectionObserver(function () {},
          { root: document.getElementById('para').firstChild });
      });
      grab('root-plain', function () {
        new IntersectionObserver(function () {}, { root: {} });
      });
      grab('good', function () {
        var io = new IntersectionObserver(function () {},
          { rootMargin: '10px 5%', threshold: [0.5, 0, 0.5],
            root: document.getElementById('app') });
        io.disconnect();
      });
      grab('threshold-string-ignored', function () {
        new IntersectionObserver(function () {},
          { threshold: '0.5' });
      });
      var io = new IntersectionObserver(function () {});
      grab('observe-text', function () {
        io.observe(document.getElementById('para').firstChild);
      });
      return out.join(',');
        "##,
    ),
    (
        // Observer record: move = removal + addition records.
        "mutation-move-records",
        r##"
      var app = document.getElementById('app');
      var list = document.getElementById('list');
      var btn = document.getElementById('btn');
      var mo = new MutationObserver(function () {});
      mo.observe(document.body, { childList: true, subtree: true });
      list.appendChild(btn);
      var records = mo.takeRecords();
      return records.map(function (r) {
        return [r.type, r.target.id || r.target.nodeName,
          r.addedNodes.length, r.removedNodes.length,
          r.addedNodes[0] === btn, r.removedNodes[0] === btn]
          .join(':');
      }).join(',');
        "##,
    ),
    (
        // Observer record: overlapping registrations dedup to
        // one record, oldValue kept; old-value-only options
        // imply their type; explicit false + oldValue throws.
        "mutation-overlap-and-implied-options",
        r##"
      var app = document.getElementById('app');
      var out = [];
      var mo = new MutationObserver(function () {});
      mo.observe(document.body,
        { attributes: true, subtree: true });
      mo.observe(app, { attributeOldValue: true });
      app.setAttribute('class', 'changed');
      var records = mo.takeRecords();
      out.push(records.length, records[0].oldValue);
      var mo2 = new MutationObserver(function () {});
      mo2.observe(app, { attributeFilter: [] });
      app.setAttribute('title', 'x');
      out.push('empty-filter:' + mo2.takeRecords().length);
      function grab(label, fn) {
        try { fn(); out.push(label + ':no-throw'); }
        catch (e) { out.push(label + ':' + e.name); }
      }
      grab('attr-false-old', function () {
        mo.observe(app,
          { attributes: false, attributeOldValue: true });
      });
      grab('attr-false-filter', function () {
        mo.observe(app,
          { attributes: false, attributeFilter: ['id'] });
      });
      grab('char-false-old', function () {
        mo.observe(app,
          { characterData: false,
            characterDataOldValue: true });
      });
      return out.join(',');
        "##,
    ),
    (
        // Observer record: transient observer watches the
        // removed subtree (same task).
        "mutation-transient-removed-subtree",
        r##"
      var app = document.getElementById('app');
      var para = document.getElementById('para');
      var mo = new MutationObserver(function () {});
      mo.observe(document.body, { childList: true,
        attributes: true, characterData: true, subtree: true });
      app.removeChild(para);
      para.setAttribute('class', 'detached');
      para.firstChild.data = 'gone';
      var records = mo.takeRecords();
      return records.map(function (r) { return r.type; })
        .join(',');
        "##,
    ),
    (
        // Observer record: fragment append, textContent,
        // innerHTML, append/prepend/replaceChildren each queue
        // one coalesced childList record.
        "mutation-coalesced-bulk-ops",
        r##"
      var app = document.getElementById('app');
      var mo = new MutationObserver(function () {});
      mo.observe(app, { childList: true });
      var frag = document.createDocumentFragment();
      frag.appendChild(document.createElement('i'));
      frag.appendChild(document.createElement('b'));
      app.appendChild(frag);
      var out = [];
      var r = mo.takeRecords();
      out.push('frag:' + r.length + ':' + r[0].addedNodes.length);
      app.textContent = 'hello';
      r = mo.takeRecords();
      out.push('text:' + r.length + ':' +
        r[0].removedNodes.length + ':' + r[0].addedNodes.length);
      app.innerHTML = '<span>a</span><span>b</span>';
      r = mo.takeRecords();
      out.push('html:' + r.length + ':' +
        r[0].removedNodes.length + ':' + r[0].addedNodes.length);
      app.append(document.createElement('u'), 'tail');
      r = mo.takeRecords();
      out.push('append:' + r.length + ':' +
        r[0].addedNodes.length);
      app.prepend(document.createElement('s'));
      r = mo.takeRecords();
      out.push('prepend:' + r.length + ':' +
        r[0].addedNodes.length + ':' +
        (r[0].nextSibling === app.children[1]));
      app.replaceChildren(document.createElement('em'));
      r = mo.takeRecords();
      out.push('replace:' + r.length + ':' +
        r[0].removedNodes.length + ':' + r[0].addedNodes.length);
      app.textContent = '';
      r = mo.takeRecords();
      out.push('clear:' + r.length + ':' +
        r[0].removedNodes.length + ':' + r[0].addedNodes.length +
        ':' + app.childNodes.length);
      return out.join(',');
        "##,
    ),
    (
        "observer-ctor-shape",
        r##"
      var mo = new MutationObserver(function () {});
      var ro = new ResizeObserver(function () {});
      var io = new IntersectionObserver(function () {});
      return [typeof MutationObserver, typeof ResizeObserver,
        typeof IntersectionObserver,
        mo instanceof MutationObserver,
        ro instanceof ResizeObserver,
        io instanceof IntersectionObserver,
        typeof mo.observe, typeof mo.disconnect,
        typeof mo.takeRecords, typeof ro.observe,
        typeof ro.unobserve, typeof io.observe,
        typeof io.takeRecords, typeof io.unobserve].join(',');
        "##,
    ),
];

const DOM_STAGE_I_ASYNC: &[(&str, &str)] = &[
    (
        "mutation-delivery-microtask",
        r##"
      var app = document.getElementById('app');
      var mo = new MutationObserver(function (records, observer) {
        out.push('mo:' + records.length + ':' + records[0].type +
          ':' + (observer === mo) + ':' + (this === window));
      });
      mo.observe(app, { childList: true, attributes: true });
      app.appendChild(document.createElement('span'));
      app.setAttribute('title', 'x');
      out.push('sync');
      Promise.resolve().then(function () { out.push('promise'); });
        "##,
    ),
    (
        "mutation-two-observers-order",
        r##"
      var app = document.getElementById('app');
      var a = new MutationObserver(function (r) {
        out.push('a:' + r.length);
      });
      var b = new MutationObserver(function (r) {
        out.push('b:' + r.length);
      });
      a.observe(app, { childList: true });
      b.observe(app, { attributes: true });
      app.setAttribute('title', 'x');
      app.appendChild(document.createElement('i'));
      out.push('sync');
        "##,
    ),
    (
        "mutation-callback-throws",
        r##"
      var app = document.getElementById('app');
      var bad = new MutationObserver(function () {
        out.push('bad');
        throw new Error('mo-boom');
      });
      var good = new MutationObserver(function () {
        out.push('good');
      });
      bad.observe(app, { childList: true });
      good.observe(app, { childList: true });
      app.appendChild(document.createElement('i'));
      out.push('sync');
        "##,
    ),
    (
        "mutation-in-callback-redelivers",
        r##"
      var app = document.getElementById('app');
      var n = 0;
      var mo = new MutationObserver(function (records) {
        n++;
        out.push('round' + n + ':' + records.length);
        if (n === 1) {
          app.appendChild(document.createElement('i'));
        }
      });
      mo.observe(app, { childList: true });
      app.appendChild(document.createElement('i'));
        "##,
    ),
    (
        // Observer record: mutation delivery is a microtask —
        // it lands before the next animation frame callback.
        "mutation-delivery-before-raf",
        r##"
      var app = document.getElementById('app');
      var mo = new MutationObserver(function (records) {
        out.push('mo:' + records.length);
      });
      mo.observe(app, { childList: true });
      requestAnimationFrame(function () { out.push('raf'); });
      app.appendChild(document.createElement('i'));
      out.push('sync');
        "##,
    ),
    (
        // Observer record: transient registration ends at the
        // microtask checkpoint — a later mutation inside the
        // removed subtree queues nothing.
        "mutation-transient-expires-at-checkpoint",
        r##"
      var app = document.getElementById('app');
      var para = document.getElementById('para');
      var mo = new MutationObserver(function (records) {
        out.push('mo:' + records.map(function (r) {
          return r.type;
        }).join('+'));
      });
      mo.observe(document.body,
        { childList: true, attributes: true, subtree: true });
      app.removeChild(para);
      para.setAttribute('class', 'same-task');
      Promise.resolve().then(function () {
        para.setAttribute('class', 'later-task');
        out.push('later');
      });
      out.push('sync');
        "##,
    ),
];

const DOM_STAGE_I_HOST: &[(&str, &str)] = &[
    (
        "resize-initial-entry",
        r##"
      var app = document.getElementById('app');
      var ro = new ResizeObserver(function (entries, observer) {
        var e = entries[0];
        out.push('ro:' + entries.length + ':' +
          (e.target === app) + ':' + (observer === ro) + ':' +
          (this === window));
        out.push('rect:' + e.contentRect.x + ',' + e.contentRect.y +
          ',' + e.contentRect.width + ',' + e.contentRect.height +
          ',' + e.contentRect.top + ',' + e.contentRect.left +
          ',' + e.contentRect.right + ',' + e.contentRect.bottom);
        out.push('border:' + e.borderBoxSize.length + ':' +
          e.borderBoxSize[0].inlineSize + ',' +
          e.borderBoxSize[0].blockSize);
        out.push('content:' + e.contentBoxSize[0].inlineSize +
          ',' + e.contentBoxSize[0].blockSize);
        out.push('device:' +
          e.devicePixelContentBoxSize[0].inlineSize + ',' +
          e.devicePixelContentBoxSize[0].blockSize);
      });
      ro.observe(app);
      out.push('sync');
        "##,
    ),
    (
        "resize-unobserve-disconnect",
        r##"
      var app = document.getElementById('app');
      var btn = document.getElementById('btn');
      var ro = new ResizeObserver(function (entries) {
        out.push('ro:' + entries.map(function (e) {
          return e.target.id;
        }).join('+'));
      });
      ro.observe(app);
      ro.observe(btn);
      ro.unobserve(btn);
      var ro2 = new ResizeObserver(function () {
        out.push('ro2-fired');
      });
      ro2.observe(app);
      ro2.disconnect();
      out.push('sync');
        "##,
    ),
    (
        "intersection-initial-entry",
        r##"
      var app = document.getElementById('app');
      var io = new IntersectionObserver(function (entries, observer) {
        var e = entries[0];
        out.push('io:' + entries.length + ':' +
          (e.target === app) + ':' + (observer === io) + ':' +
          typeof e.time);
        out.push('ratio:' + e.intersectionRatio + ':' +
          e.isIntersecting);
        out.push('root:' + e.rootBounds.x + ',' + e.rootBounds.y +
          ',' + e.rootBounds.width + ',' + e.rootBounds.height);
        out.push('bounding:' + e.boundingClientRect.width + ',' +
          e.boundingClientRect.height + ',' +
          e.boundingClientRect.right + ',' +
          e.boundingClientRect.bottom);
        out.push('rect:' + e.intersectionRect.width + ',' +
          e.intersectionRect.height);
      });
      io.observe(app);
      out.push('sync');
        "##,
    ),
    (
        "intersection-root-margin-threshold",
        r##"
      var app = document.getElementById('app');
      var btn = document.getElementById('btn');
      var io = new IntersectionObserver(function (entries) {
        entries.forEach(function (e) {
          out.push('io:' + e.target.id + ':' +
            e.intersectionRatio + ':' + e.isIntersecting +
            ':' + e.rootBounds.x + ',' + e.rootBounds.y +
            ',' + e.rootBounds.width + ',' +
            e.rootBounds.height + ':' +
            e.intersectionRect.width + ',' +
            e.intersectionRect.height);
        });
      }, { root: app, rootMargin: '-25px 10px',
           threshold: [0, 0.5, 1] });
      io.observe(btn);
      out.push('sync');
        "##,
    ),
    (
        "intersection-takerecords-unobserve",
        r##"
      var app = document.getElementById('app');
      var io = new IntersectionObserver(function () {
        out.push('io-fired');
      });
      io.observe(app);
      var io2 = new IntersectionObserver(function () {
        out.push('io2-fired');
      });
      io2.observe(app);
      io2.unobserve(app);
      out.push('sync');
        "##,
    ),
];

#[test]
fn dom_stage_i_differential() {
    let (_g, mut realm) = realm();
    let mut mismatches = run_differential(&mut realm, DOM_STAGE_I_SYNC);
    for (name, script) in DOM_STAGE_I_ASYNC {
        let quick = diff_async_quick(script);
        let tok = diff_async_tok(&mut realm, script);
        if !async_match(&quick, &tok) {
            mismatches.push((name.to_string(), quick, tok));
        }
    }
    mismatches.extend(run_differential_host_step(
        &mut realm,
        DOM_STAGE_I_HOST,
    ));
    let total = DOM_STAGE_I_SYNC.len()
        + DOM_STAGE_I_ASYNC.len()
        + DOM_STAGE_I_HOST.len();
    report_differential("I", total, &mismatches);
}

const DOM_STAGE_J_SYNC: &[(&str, &str)] = &[
    (
        "ce-define-get-errors",
        r##"
      var out = [];
      function grab(label, fn) {
        try { fn(); out.push(label + ':no-throw'); }
        catch (e) {
          out.push(label + ':' + e.name + ':' + e.message);
        }
      }
      class MyEl extends HTMLElement {}
      grab('badname', function () {
        customElements.define('nohyphen', MyEl);
      });
      grab('reserved', function () {
        customElements.define('font-face', MyEl);
      });
      grab('uppercase', function () {
        customElements.define('My-El', MyEl);
      });
      grab('notctor', function () {
        customElements.define('x-a', {});
      });
      grab('extends', function () {
        customElements.define('x-b', MyEl, { extends: 'div' });
      });
      customElements.define('my-el', MyEl);
      out.push('get:' + (customElements.get('my-el') === MyEl));
      out.push('get-missing:' + customElements.get('x-missing'));
      out.push('getname:' + customElements.getName(MyEl));
      out.push('getname-missing:' +
        customElements.getName(class extends HTMLElement {}));
      grab('dup-name', function () {
        customElements.define('my-el',
          class extends HTMLElement {});
      });
      grab('dup-ctor', function () {
        customElements.define('my-el-2', MyEl);
      });
      grab('registry-ctor', function () {
        new CustomElementRegistry();
      });
      grab('illegal-this', function () {
        customElements.define.call({}, 'x-c', MyEl);
      });
      return out.join(',');
        "##,
    ),
    (
        "ce-upgrade-existing",
        r##"
      document.body.innerHTML =
        '<x-up id="u" title="hi"></x-up><x-up id="v"></x-up>';
      var log = [];
      class XUp extends HTMLElement {
        static get observedAttributes() { return ['title']; }
        constructor() { super(); log.push('ctor:' + this.id); }
        connectedCallback() { log.push('conn:' + this.id); }
        attributeChangedCallback(name, oldV, newV) {
          log.push('attr:' + this.id + ':' + name + ':' +
            oldV + '->' + newV);
        }
      }
      customElements.define('x-up', XUp);
      var u = document.getElementById('u');
      log.push('instance:' + (u instanceof XUp) + ':' +
        (u instanceof HTMLElement));
      return log.join(',');
        "##,
    ),
    (
        "ce-create-append-remove-move",
        r##"
      var log = [];
      class XLife extends HTMLElement {
        connectedCallback() { log.push('conn'); }
        disconnectedCallback() { log.push('disconn'); }
      }
      customElements.define('x-life', XLife);
      var el = document.createElement('x-life');
      log.push('created:' + (el instanceof XLife) + ':' +
        el.isConnected);
      document.body.appendChild(el);
      document.body.removeChild(el);
      document.body.appendChild(el);
      document.getElementById('app').appendChild(el);
      el.remove();
      return log.join(',');
        "##,
    ),
    (
        "ce-attribute-changed-paths",
        r##"
      var log = [];
      class XAttr extends HTMLElement {
        static get observedAttributes() {
          return ['title', 'class', 'data-on'];
        }
        attributeChangedCallback(name, oldV, newV) {
          log.push(name + ':' + oldV + '->' + newV);
        }
      }
      customElements.define('x-attr', XAttr);
      var el = document.createElement('x-attr');
      document.body.appendChild(el);
      el.setAttribute('title', 'a');
      el.setAttribute('title', 'a');
      el.title = 'b';
      el.removeAttribute('title');
      el.classList.add('on');
      el.dataset.on = 'yes';
      delete el.dataset.on;
      el.toggleAttribute('title');
      el.setAttribute('other', 'ignored');
      return log.join(',');
        "##,
    ),
    (
        "ce-direct-construction",
        r##"
      var log = [];
      class XDirect extends HTMLElement {
        constructor() {
          super();
          this.made = true;
          log.push('ctor:' + this.tagName);
        }
        connectedCallback() { log.push('conn'); }
      }
      customElements.define('x-direct', XDirect);
      var el = new XDirect();
      log.push('instance:' + (el instanceof XDirect) + ':' +
        el.made + ':' + el.isConnected);
      document.body.appendChild(el);
      var out = [log.join('+')];
      try { new HTMLElement(); out.push('no-throw'); }
      catch (e) { out.push(e.name + ':' + e.message); }
      try {
        new (class extends HTMLElement {})();
        out.push('no-throw');
      } catch (e) { out.push(e.name + ':' + e.message); }
      return out.join(',');
        "##,
    ),
    (
        "ce-throwing-ctor-callback",
        r##"
      var log = [];
      class XBad extends HTMLElement {
        constructor() { super(); throw new Error('ctor-boom'); }
      }
      document.body.innerHTML = '<x-bad></x-bad>';
      customElements.define('x-bad', XBad);
      log.push('defined');
      var el = document.createElement('x-bad');
      log.push('created:' + el.tagName);
      class XThrow extends HTMLElement {
        connectedCallback() { throw new Error('conn-boom'); }
      }
      customElements.define('x-throw', XThrow);
      var el2 = document.createElement('x-throw');
      document.body.appendChild(el2);
      log.push('appended:' + el2.isConnected);
      return log.join(',');
        "##,
    ),
    (
        "ce-upgrade-detached-subtree",
        r##"
      var log = [];
      var holder = document.createElement('div');
      holder.innerHTML = '<x-sub></x-sub>';
      class XSub extends HTMLElement {
        constructor() { super(); log.push('ctor'); }
        connectedCallback() { log.push('conn'); }
      }
      customElements.define('x-sub', XSub);
      log.push('after-define:' + log.length);
      customElements.upgrade(holder);
      log.push('after-upgrade:' + log.length);
      document.body.appendChild(holder);
      return log.join(',');
        "##,
    ),
    (
        "shadow-open-basic",
        r##"
      var host = document.createElement('div');
      document.body.appendChild(host);
      var root = host.attachShadow({ mode: 'open' });
      var out = [root === host.shadowRoot, root.host === host,
        root.mode, root.nodeType,
        root instanceof ShadowRoot,
        root instanceof DocumentFragment];
      root.innerHTML = '<p id="in">shadow</p><span>x</span>';
      out.push(root.innerHTML);
      out.push(root.querySelector('#in').textContent);
      out.push(root.getElementById('in').textContent);
      out.push(document.getElementById('in'));
      var extra = document.createElement('i');
      extra.textContent = 'y';
      root.appendChild(extra);
      out.push(root.textContent);
      out.push(host.textContent);
      return out.join(',');
        "##,
    ),
    (
        "shadow-closed-and-errors",
        r##"
      var out = [];
      function grab(label, fn) {
        try { fn(); out.push(label + ':no-throw'); }
        catch (e) {
          out.push(label + ':' + e.name + ':' + e.message);
        }
      }
      var host = document.createElement('div');
      grab('noopts', function () { host.attachShadow(); });
      grab('badmode', function () {
        host.attachShadow({ mode: 'ajar' });
      });
      grab('bad-slot-assignment', function () {
        host.attachShadow({ mode: 'open',
          slotAssignment: 'auto' });
      });
      var root = host.attachShadow({ mode: 'closed' });
      out.push('closed:' + host.shadowRoot + ':' + root.mode +
        ':' + (root.host === host));
      root.innerHTML = '<b>secret</b>';
      out.push(root.textContent);
      grab('second', function () {
        host.attachShadow({ mode: 'open' });
      });
      grab('input-host', function () {
        document.createElement('input')
          .attachShadow({ mode: 'open' });
      });
      return out.join(',');
        "##,
    ),
    (
        "template-content",
        r##"
      var tpl = document.createElement('template');
      tpl.id = 'tpl';
      tpl.innerHTML = '<li class="row">item</li>';
      document.body.appendChild(tpl);
      var out = [tpl.content.nodeType,
        tpl.content === tpl.content,
        tpl.content.querySelector('.row').textContent,
        document.getElementById('app').content];
      var clone = tpl.content.cloneNode(true);
      document.getElementById('list').appendChild(clone);
      out.push(document.getElementById('list').textContent);
      out.push(tpl.content.childNodes.length);
      return out.join(',');
        "##,
    ),
    (
        "slot-assigned",
        r##"
      var host = document.createElement('div');
      host.innerHTML =
        '<span slot="head">H</span><p>body</p>text';
      document.body.appendChild(host);
      var root = host.attachShadow({ mode: 'open' });
      root.innerHTML =
        '<slot name="head"></slot><slot>fallback</slot>';
      var slots = root.querySelectorAll('slot');
      var out = [slots.length, slots[0].name, slots[1].name];
      out.push(slots[0].assignedNodes().length,
        slots[0].assignedNodes()[0].textContent);
      out.push(slots[1].assignedNodes().length,
        slots[1].assignedElements().length,
        slots[1].assignedElements()[0].tagName);
      out.push(slots[0].assignedNodes({ flatten: true }).length);
      out.push(host.children[0].assignedSlot === slots[0]);
      out.push(host.children[1].assignedSlot === slots[1]);
      out.push(document.getElementById('app').assignedSlot);
      slots[0].name = 'other';
      out.push(slots[0].assignedNodes().length,
        host.children[0].assignedSlot);
      return out.join(',');
        "##,
    ),
    (
        "shadow-event-retarget-composed",
        r##"
      var host = document.createElement('div');
      host.id = 'host';
      document.body.appendChild(host);
      var root = host.attachShadow({ mode: 'open' });
      root.innerHTML = '<button id="inner">go</button>';
      var inner = root.getElementById('inner');
      var log = [];
      inner.addEventListener('ping', function (e) {
        log.push('inner:' + e.target.id + ':' +
          e.currentTarget.id);
      });
      root.addEventListener('ping', function (e) {
        log.push('root:' + e.target.id);
      });
      host.addEventListener('ping', function (e) {
        log.push('host:' + e.target.id + ':' +
          e.composedPath().map(function (n) {
            return n.id || n.nodeName;
          }).join('>'));
      });
      document.addEventListener('ping', function (e) {
        log.push('doc:' + e.target.id);
      });
      window.addEventListener('ping', function (e) {
        log.push('win:' + e.target.id);
      });
      inner.dispatchEvent(new Event('ping',
        { bubbles: true, composed: true }));
      return log.join(',');
        "##,
    ),
    (
        "shadow-event-noncomposed",
        r##"
      var host = document.createElement('div');
      document.body.appendChild(host);
      var root = host.attachShadow({ mode: 'open' });
      root.innerHTML = '<button id="inner">go</button>';
      var inner = root.getElementById('inner');
      var log = [];
      inner.addEventListener('ping', function () {
        log.push('inner');
      });
      root.addEventListener('ping', function (e) {
        log.push('root:' + e.target.id);
      });
      host.addEventListener('ping', function () {
        log.push('host');
      });
      document.addEventListener('ping', function () {
        log.push('doc');
      });
      inner.dispatchEvent(new Event('ping', { bubbles: true }));
      log.push('after');
      return log.join(',');
        "##,
    ),
    (
        "shadow-assigned-event-path",
        r##"
      var host = document.createElement('div');
      host.id = 'host';
      host.innerHTML = '<button id="light">go</button>';
      document.body.appendChild(host);
      var root = host.attachShadow({ mode: 'open' });
      root.innerHTML = '<div id="wrap"><slot></slot></div>';
      var light = document.getElementById('light');
      var log = [];
      light.addEventListener('ping', function (e) {
        log.push('light:' + e.target.id);
      });
      root.querySelector('slot').addEventListener('ping',
        function (e) { log.push('slot:' + e.target.id); });
      root.getElementById('wrap').addEventListener('ping',
        function (e) { log.push('wrap:' + e.target.id); });
      host.addEventListener('ping', function (e) {
        log.push('host:' + e.target.id);
      });
      light.dispatchEvent(new Event('ping',
        { bubbles: true, composed: true }));
      return log.join(',');
        "##,
    ),
    (
        "shadow-root-node-connected",
        r##"
      var host = document.createElement('div');
      document.body.appendChild(host);
      var root = host.attachShadow({ mode: 'open' });
      root.innerHTML = '<p id="in">x</p>';
      var inner = root.getElementById('in');
      var out = [inner.isConnected,
        inner.getRootNode() === root,
        inner.getRootNode({ composed: true }) === document,
        inner.getRootNode({ composed: false }) === root,
        root.isConnected,
        root.getRootNode() === root,
        root.getRootNode({ composed: true }) === document,
        host.getRootNode() === document];
      host.remove();
      out.push(inner.isConnected, root.isConnected);
      return out.join(',');
        "##,
    ),
    (
        "shadow-manual-assign",
        r##"
      var host = document.createElement('div');
      host.innerHTML = '<span id="a">A</span><span id="b">B</span>';
      document.body.appendChild(host);
      var root = host.attachShadow({ mode: 'open',
        slotAssignment: 'manual', delegatesFocus: true,
        clonable: true, serializable: true });
      var out = [root.delegatesFocus, root.clonable,
        root.serializable, root.slotAssignment];
      root.innerHTML =
        '<button id="btn">go</button><slot id="s1"></slot>' +
        '<slot id="s2">fb</slot>';
      var s1 = root.getElementById('s1');
      var s2 = root.getElementById('s2');
      out.push(s1.assignedNodes().length,
        s2.assignedNodes({ flatten: true })[0].textContent);
      s1.assign(host.children[1], host.children[0]);
      out.push(s1.assignedNodes().map(function (n) {
        return n.id;
      }).join(''), host.children[0].assignedSlot === s1);
      s2.assign(host.children[0]);
      out.push(s1.assignedNodes().length,
        s2.assignedNodes().length);
      try { s1.assign(document.body); out.push('outside:no'); }
      catch (e) { out.push('outside:' + e.name); }
      var named = document.createElement('div');
      document.body.appendChild(named);
      var namedRoot = named.attachShadow({ mode: 'open' });
      namedRoot.innerHTML = '<slot></slot>';
      try {
        namedRoot.querySelector('slot').assign(named);
        out.push('named:no');
      } catch (e) { out.push('named:' + e.name); }
      host.focus();
      out.push(document.activeElement === host);
      var clone = host.cloneNode(true);
      out.push(clone.shadowRoot !== null,
        clone.shadowRoot.querySelector('button').textContent,
        clone.shadowRoot.slotAssignment);
      return out.join(',');
        "##,
    ),
    (
        "shadow-declarative-innerhtml",
        r##"
      var host = document.createElement('div');
      document.body.appendChild(host);
      host.innerHTML =
        '<x-card id="card"><template shadowrootmode="open">' +
        '<p id="in">inside</p><slot></slot></template>' +
        '<span>light</span></x-card>' +
        '<x-inner id="xi"><template shadowrootmode="closed">' +
        '<b>s</b></template></x-inner>';
      var card = document.getElementById('card');
      var xi = document.getElementById('xi');
      var out = [card.shadowRoot !== null,
        card.shadowRoot.getElementById('in').textContent,
        card.querySelector('template'),
        card.shadowRoot.querySelector('slot')
          .assignedNodes()[0].textContent,
        xi.shadowRoot,
        xi.innerHTML.indexOf('template')];
      return out.join(',');
        "##,
    ),
    (
        "shadow-closed-composed-path",
        r##"
      var host = document.createElement('div');
      host.id = 'ch';
      document.body.appendChild(host);
      var root = host.attachShadow({ mode: 'closed' });
      root.innerHTML = '<button id="cb">go</button>';
      var cb = root.getElementById('cb');
      var log = [];
      cb.addEventListener('ping', function (e) {
        log.push('inside:' + e.composedPath().map(
          function (n) { return n.id || n.nodeName || 'window'; }
        ).join('>'));
      });
      host.addEventListener('ping', function (e) {
        log.push('outside:' + e.target.id + ':' +
          e.composedPath().map(
            function (n) { return n.id || n.nodeName || 'window'; }
          ).join('>'));
      });
      cb.dispatchEvent(new Event('ping',
        { bubbles: true, composed: true }));
      return log.join(',');
        "##,
    ),
    (
        "ce-inside-shadow",
        r##"
      var log = [];
      class XInner extends HTMLElement {
        connectedCallback() { log.push('conn'); }
        disconnectedCallback() { log.push('disconn'); }
      }
      customElements.define('x-inner', XInner);
      var host = document.createElement('div');
      document.body.appendChild(host);
      var root = host.attachShadow({ mode: 'open' });
      root.innerHTML = '<x-inner></x-inner>';
      log.push('after-innerhtml');
      host.remove();
      log.push('after-remove');
      return log.join(',');
        "##,
    ),
];

const DOM_STAGE_J_ASYNC: &[(&str, &str)] = &[
    (
        "ce-whendefined",
        r##"
      customElements.whenDefined('x-later').then(function (ctor) {
        out.push('resolved:' + (ctor === XLater));
      });
      customElements.whenDefined('bad name').then(
        function () { out.push('bad-resolved'); },
        function (e) { out.push('bad-rejected:' + e.name); });
      class XLater extends HTMLElement {}
      customElements.define('x-later', XLater);
      customElements.whenDefined('x-later').then(function (ctor) {
        out.push('already:' + (ctor === XLater));
      });
      out.push('sync');
        "##,
    ),
    (
        "slotchange-delivery",
        r##"
      var host = document.createElement('div');
      document.body.appendChild(host);
      var root = host.attachShadow({ mode: 'open' });
      root.innerHTML = '<slot></slot>';
      var slot = root.querySelector('slot');
      slot.addEventListener('slotchange', function (e) {
        out.push('slotchange:' + (e.target === slot) + ':' +
          e.bubbles + ':' + e.composed + ':' +
          slot.assignedNodes().length);
      });
      host.appendChild(document.createElement('span'));
      out.push('sync');
      Promise.resolve().then(function () { out.push('promise'); });
        "##,
    ),
];

#[test]
fn dom_stage_j_differential() {
    let (_g, mut realm) = realm();
    let mut mismatches = run_differential(&mut realm, DOM_STAGE_J_SYNC);
    for (name, script) in DOM_STAGE_J_ASYNC {
        let quick = diff_async_quick(script);
        let tok = diff_async_tok(&mut realm, script);
        if !async_match(&quick, &tok) {
            mismatches.push((name.to_string(), quick, tok));
        }
    }
    let total = DOM_STAGE_J_SYNC.len() + DOM_STAGE_J_ASYNC.len();
    report_differential("J", total, &mismatches);
}

const DOM_STAGE_K_SYNC: &[(&str, &str)] = &[
    (
        "range-defaults-ctor",
        r##"
      var r = document.createRange();
      var out = [r.startContainer === document,
        r.startOffset, r.endContainer === document,
        r.endOffset, r.collapsed,
        r.commonAncestorContainer === document,
        r instanceof Range, r.toString()];
      out.push(Range.START_TO_START, Range.START_TO_END,
        Range.END_TO_END, Range.END_TO_START);
      try { new Range(); out.push('no-throw'); }
      catch (e) { out.push(e.name + ':' + e.message); }
      try { r.setStart.call({}, document.body, 0);
        out.push('no-throw'); }
      catch (e) { out.push(e.name + ':' + e.message); }
      return out.join(',');
        "##,
    ),
    (
        "range-setstart-setend-crossing",
        r##"
      var para = document.getElementById('para');
      var text = para.firstChild;
      var r = document.createRange();
      r.setStart(text, 2);
      r.setEnd(text, 5);
      var out = [r.toString(), r.collapsed,
        r.commonAncestorContainer === text];
      r.setStart(text, 6);
      out.push(r.startOffset, r.endOffset, r.collapsed);
      r.setEnd(text, 1);
      out.push(r.startOffset, r.endOffset, r.toString());
      r.setStart(para, 0);
      r.setEnd(para, 2);
      out.push(r.toString(), r.commonAncestorContainer === para);
      return out.join(',');
        "##,
    ),
    (
        "range-boundary-errors",
        r##"
      var out = [];
      function grab(label, fn) {
        try { fn(); out.push(label + ':no-throw'); }
        catch (e) {
          out.push(label + ':' + e.name + ':' + e.message);
        }
      }
      var r = document.createRange();
      var para = document.getElementById('para');
      grab('offset-big', function () { r.setStart(para, 99); });
      grab('not-node', function () { r.setStart({}, 0); });
      grab('doctype', function () {
        r.setStart(document.doctype, 0);
      });
      grab('neg-offset', function () { r.setStart(para, -1); });
      grab('frac-offset', function () { r.setStart(para, 1.9); });
      out.push('frac:' + r.startOffset);
      grab('nan-offset', function () { r.setStart(para, NaN); });
      out.push('nan:' + r.startOffset);
      grab('string-offset', function () {
        r.setStart(para, '1');
      });
      out.push('string:' + r.startOffset);
      return out.join(',');
        "##,
    ),
    (
        "range-before-after",
        r##"
      var para = document.getElementById('para');
      var btn = document.getElementById('btn');
      var app = document.getElementById('app');
      var r = document.createRange();
      r.setStartBefore(para);
      r.setEndAfter(btn);
      var out = [r.startContainer === app, r.startOffset,
        r.endContainer === app, r.endOffset, r.toString()];
      r.setStartAfter(para);
      r.setEndBefore(btn);
      out.push(r.collapsed, r.startOffset, r.endOffset);
      try { r.setStartBefore(document.documentElement);
        out.push('no-throw'); }
      catch (e) { out.push(e.name + ':' + e.message); }
      try { r.setStartBefore(document);
        out.push('no-throw'); }
      catch (e) { out.push(e.name + ':' + e.message); }
      return out.join(',');
        "##,
    ),
    (
        "range-select-collapse-clone",
        r##"
      var para = document.getElementById('para');
      var r = document.createRange();
      r.selectNode(para);
      var out = [r.startContainer.id, r.startOffset,
        r.endOffset, r.toString()];
      r.selectNodeContents(para);
      out.push(r.startContainer === para, r.endOffset,
        r.toString());
      var clone = r.cloneRange();
      out.push(clone !== r, clone.toString());
      clone.collapse(true);
      out.push(clone.collapsed, clone.startOffset,
        clone.endOffset, r.collapsed);
      clone.selectNodeContents(para);
      clone.collapse(false);
      out.push(clone.startOffset, clone.endOffset);
      clone.selectNodeContents(para);
      clone.collapse('yes');
      out.push('nonbool:' + clone.startOffset + ',' +
        clone.endOffset);
      return out.join(',');
        "##,
    ),
    (
        "range-tostring-across-elements",
        r##"
      var app = document.getElementById('app');
      var r = document.createRange();
      r.selectNodeContents(app);
      var out = [r.toString()];
      var para = document.getElementById('para');
      var btn = document.getElementById('btn');
      r.setStart(para.firstChild, 3);
      r.setEnd(btn.firstChild, 2);
      out.push(r.toString());
      out.push(r.commonAncestorContainer === app);
      var detached = document.createElement('div');
      detached.innerHTML = '<p>lost</p>';
      var r2 = document.createRange();
      r2.selectNodeContents(detached);
      out.push('detached:' + JSON.stringify(r2.toString()));
      return out.join(',');
        "##,
    ),
    (
        "range-clone-contents",
        r##"
      var para = document.getElementById('para');
      var r = document.createRange();
      r.setStart(para.firstChild, 2);
      r.setEnd(para.querySelector('b').firstChild, 3);
      var frag = r.cloneContents();
      var out = [frag.nodeType, frag.textContent,
        para.textContent];
      var holder = document.createElement('div');
      holder.appendChild(frag);
      out.push(holder.innerHTML);
      var r2 = document.createRange();
      r2.selectNodeContents(document.getElementById('list'));
      var frag2 = r2.cloneContents();
      out.push(frag2.childNodes.length, frag2.textContent);
      return out.join(',');
        "##,
    ),
    (
        "range-extract-delete",
        r##"
      var para = document.getElementById('para');
      var r = document.createRange();
      r.setStart(para.firstChild, 2);
      r.setEnd(para.querySelector('b').firstChild, 2);
      var frag = r.extractContents();
      var out = [frag.textContent, para.innerHTML,
        r.collapsed, r.startOffset];
      var list = document.getElementById('list');
      var r2 = document.createRange();
      r2.setStart(list, 0);
      r2.setEnd(list, 2);
      var ret = r2.deleteContents();
      out.push(String(ret), list.textContent, r2.collapsed);
      var r3 = document.createRange();
      var btn = document.getElementById('btn');
      r3.setStart(btn.firstChild, 1);
      r3.setEnd(btn.firstChild, 4);
      r3.deleteContents();
      out.push(btn.textContent);
      return out.join(',');
        "##,
    ),
    (
        "range-insert-node",
        r##"
      var para = document.getElementById('para');
      var r = document.createRange();
      r.setStart(para.firstChild, 5);
      r.collapse(true);
      var mark = document.createElement('mark');
      mark.textContent = 'X';
      r.insertNode(mark);
      var out = [para.innerHTML];
      var frag = document.createDocumentFragment();
      var i1 = document.createElement('i');
      i1.textContent = '1';
      var i2 = document.createElement('i');
      i2.textContent = '2';
      frag.appendChild(i1);
      frag.appendChild(i2);
      var r2 = document.createRange();
      r2.setStart(para, 0);
      r2.collapse(true);
      r2.insertNode(frag);
      out.push(para.innerHTML, frag.childNodes.length);
      try { r.insertNode(document); out.push('no-throw'); }
      catch (e) { out.push(e.name + ':' + e.message); }
      try { r.insertNode(para); out.push('no-throw'); }
      catch (e) { out.push(e.name + ':' + e.message); }
      return out.join(',');
        "##,
    ),
    (
        "range-surround-contents",
        r##"
      var para = document.getElementById('para');
      var r = document.createRange();
      r.setStart(para.firstChild, 2);
      r.setEnd(para.firstChild, 5);
      var mark = document.createElement('mark');
      r.surroundContents(mark);
      var out = [para.innerHTML, r.toString(),
        r.startContainer === para];
      var r2 = document.createRange();
      r2.setStart(para.firstChild, 1);
      r2.setEnd(para.querySelector('mark').firstChild, 1);
      try {
        r2.surroundContents(document.createElement('u'));
        out.push('no-throw');
      } catch (e) { out.push(e.name + ':' + e.message); }
      try {
        r.surroundContents(document.createTextNode('x'));
        out.push('no-throw');
      } catch (e) { out.push(e.name + ':' + e.message); }
      return out.join(',');
        "##,
    ),
    (
        "range-compare-boundary-points",
        r##"
      var para = document.getElementById('para');
      var btn = document.getElementById('btn');
      var a = document.createRange();
      a.selectNodeContents(para);
      var b = document.createRange();
      b.setStart(para, 0);
      b.setEnd(btn, 1);
      var out = [
        a.compareBoundaryPoints(Range.START_TO_START, b),
        a.compareBoundaryPoints(Range.START_TO_END, b),
        a.compareBoundaryPoints(Range.END_TO_END, b),
        a.compareBoundaryPoints(Range.END_TO_START, b),
        b.compareBoundaryPoints(Range.START_TO_START, a),
        b.compareBoundaryPoints(Range.END_TO_END, a)];
      try { a.compareBoundaryPoints(9, b);
        out.push('no-throw'); }
      catch (e) { out.push(e.name + ':' + e.message); }
      try { a.compareBoundaryPoints(0, {});
        out.push('no-throw'); }
      catch (e) { out.push(e.name + ':' + e.message); }
      var detached = document.createElement('div');
      var c = document.createRange();
      c.selectNodeContents(detached);
      try { a.compareBoundaryPoints(0, c);
        out.push('no-throw'); }
      catch (e) { out.push(e.name + ':' + e.message); }
      return out.join(',');
        "##,
    ),
    (
        "range-rects",
        r##"
      var para = document.getElementById('para');
      var r = document.createRange();
      r.selectNodeContents(para);
      var rects = r.getClientRects();
      var box = r.getBoundingClientRect();
      var out = [Array.isArray(rects), rects.length,
        rects[0].x, rects[0].y, rects[0].width,
        rects[0].height, rects[0].right, rects[0].bottom,
        box.width, box.height];
      var empty = document.createRange();
      empty.setStart(para, 0);
      empty.collapse(true);
      var emptyBox = empty.getBoundingClientRect();
      out.push(empty.getClientRects().length,
        emptyBox.width, emptyBox.height);
      return out.join(',');
        "##,
    ),
    (
        "selection-singleton-addrange",
        r##"
      var sel = window.getSelection();
      var out = [sel === document.getSelection(),
        sel === getSelection(), sel instanceof Selection,
        sel.rangeCount, sel.type, sel.anchorNode,
        sel.anchorOffset, sel.isCollapsed, sel.direction,
        JSON.stringify(sel.toString())];
      var para = document.getElementById('para');
      var r = document.createRange();
      r.selectNodeContents(para);
      sel.addRange(r);
      out.push(sel.rangeCount, sel.type, sel.isCollapsed,
        sel.anchorNode === para, sel.anchorOffset,
        sel.focusNode === para, sel.focusOffset,
        sel.direction, sel.getRangeAt(0) === r,
        sel.toString());
      sel.addRange(r);
      out.push(sel.rangeCount);
      try { new Selection(); out.push('no-throw'); }
      catch (e) { out.push(e.name + ':' + e.message); }
      return out.join(',');
        "##,
    ),
    (
        "selection-collapse-extend",
        r##"
      var sel = getSelection();
      var para = document.getElementById('para');
      var text = para.firstChild;
      sel.collapse(text, 2);
      var out = [sel.type, sel.anchorOffset, sel.focusOffset,
        sel.rangeCount];
      sel.extend(text, 5);
      out.push(sel.type, sel.anchorOffset, sel.focusOffset,
        sel.direction, sel.toString());
      sel.extend(text, 1);
      out.push(sel.direction, sel.anchorOffset,
        sel.focusOffset, sel.toString());
      sel.collapseToStart();
      out.push(sel.isCollapsed, sel.anchorOffset);
      sel.selectAllChildren(para);
      sel.collapseToEnd();
      out.push(sel.isCollapsed, sel.anchorNode === para,
        sel.anchorOffset);
      sel.setBaseAndExtent(text, 4, text, 1);
      out.push(sel.direction, sel.toString(),
        sel.anchorOffset, sel.focusOffset);
      return out.join(',');
        "##,
    ),
    (
        "selection-selectall-delete-contains",
        r##"
      var sel = getSelection();
      var list = document.getElementById('list');
      sel.selectAllChildren(list);
      var out = [sel.toString(), sel.rangeCount,
        sel.containsNode(list.firstChild),
        sel.containsNode(list),
        sel.containsNode(list, true),
        sel.containsNode(document.getElementById('app'))];
      sel.deleteFromDocument();
      out.push(list.childNodes.length, sel.isCollapsed,
        JSON.stringify(sel.toString()));
      var para = document.getElementById('para');
      sel.selectAllChildren(para);
      out.push(sel.containsNode(para.firstChild),
        sel.containsNode(para.querySelector('b')));
      return out.join(',');
        "##,
    ),
    (
        "selection-remove-ranges",
        r##"
      var sel = getSelection();
      var para = document.getElementById('para');
      var btn = document.getElementById('btn');
      var r1 = document.createRange();
      r1.selectNodeContents(para);
      var r2 = document.createRange();
      r2.selectNodeContents(btn);
      sel.addRange(r1);
      sel.addRange(r2);
      var out = [sel.rangeCount, sel.toString(),
        sel.getRangeAt(1) === r2];
      sel.removeRange(r1);
      out.push(sel.rangeCount, sel.toString(),
        sel.anchorNode === btn, sel.getRangeAt(0) === r2);
      sel.removeRange(r2);
      out.push(sel.rangeCount, sel.type, sel.anchorNode);
      sel.addRange(r1);
      sel.removeAllRanges();
      out.push(sel.rangeCount, sel.isCollapsed);
      try { sel.collapseToStart(); out.push('no-throw'); }
      catch (e) { out.push(e.name + ':' + e.message); }
      try { sel.getRangeAt(0); out.push('no-throw'); }
      catch (e) { out.push(e.name + ':' + e.message); }
      sel.extend(para, 0);
      out.push('extend-empty-ok:' + sel.rangeCount);
      return out.join(',');
        "##,
    ),
];

#[test]
fn dom_stage_k_differential() {
    let (_g, mut realm) = realm();
    let mismatches = run_differential(&mut realm, DOM_STAGE_K_SYNC);
    report_differential("K", DOM_STAGE_K_SYNC.len(), &mismatches);
}

#[test]
fn dom_stage_ijk_tok_only() {
    let (_g, mut realm) = realm();
    realm.set_dom_host(Box::new(diff_host()));
    realm.reset_observers_custom_elements_selection();
    realm.set_virtual_clock(true);
    // Tok-only spec surface QuickJS lacks: intersectsNode /
    // comparePoint / isPointInRange /
    // createContextualFragment, TreeWalker/NodeIterator/
    // NodeFilter, selectionchange, Selection.empty/
    // setPosition/modify. Plus the CE upgrade identity
    // divergence (pre-upgrade reference !== post-upgrade
    // wrapper; both keep working) and the realm reset.
    realm
        .eval(
            EvalKind::Classic,
            r##"
      globalThis.__ijk = [];
      var out = globalThis.__ijk;
      var para = document.getElementById('para');
      var r = document.createRange();
      r.selectNodeContents(para);
      out.push(r.intersectsNode(para),
        r.intersectsNode(document.getElementById('btn')),
        r.comparePoint(para.firstChild, 0),
        r.comparePoint(document.getElementById('btn'), 0),
        r.isPointInRange(para.firstChild, 3));
      var frag = r.createContextualFragment('<b>ctx</b> tail');
      out.push(frag.nodeType, frag.textContent,
        frag.childNodes.length);
      var walker = document.createTreeWalker(
        document.getElementById('list'), NodeFilter.SHOW_ELEMENT);
      var tags = [];
      var node;
      while ((node = walker.nextNode())) tags.push(node.tagName);
      out.push(tags.join('+'), walker.root.id,
        walker.whatToShow === NodeFilter.SHOW_ELEMENT);
      var texts = document.createNodeIterator(
        para, NodeFilter.SHOW_TEXT);
      var seen = [];
      while ((node = texts.nextNode())) seen.push(node.data);
      out.push(seen.join('+'));
      var filtered = document.createTreeWalker(
        document.getElementById('app'), NodeFilter.SHOW_ALL,
        { acceptNode: function (n) {
            return n.id === 'btn' ? NodeFilter.FILTER_REJECT
                                  : NodeFilter.FILTER_ACCEPT;
          } });
      var ids = [];
      while ((node = filtered.nextNode())) {
        if (node.id) ids.push(node.id);
      }
      out.push(ids.join('+'));
      out.push(NodeFilter.FILTER_ACCEPT, NodeFilter.FILTER_REJECT,
        NodeFilter.FILTER_SKIP, NodeFilter.SHOW_ALL);
      // selectionchange (async, coalesced, on document).
      var changes = 0;
      document.addEventListener('selectionchange', function () {
        changes++;
      });
      var sel = getSelection();
      var text = para.firstChild;
      sel.collapse(text, 1);
      sel.extend(text, 4);
      sel.empty();
      out.push('sel:' + sel.rangeCount);
      sel.setPosition(text, 2);
      out.push('pos:' + sel.anchorOffset);
      sel.modify('extend', 'forward', 'character');
      out.push('mod-char:' + sel.focusOffset + ':' +
        sel.toString());
      sel.modify('move', 'forward', 'word');
      out.push('mod-word:' + sel.anchorOffset + ':' +
        sel.isCollapsed);
      Promise.resolve().then(function () {
        out.push('selectionchange:' + changes);
      });
      // CE identity divergence: the pre-upgrade reference
      // keeps working but is not the upgraded wrapper.
      document.body.innerHTML = '<x-ident id="xi"></x-ident>';
      var before = document.getElementById('xi');
      var clicks = 0;
      before.addEventListener('click', function () { clicks++; });
      before.expando = 7;
      class XIdent extends HTMLElement {}
      customElements.define('x-ident', XIdent);
      var after = document.getElementById('xi');
      out.push('identity:' + (before === after) + ':' +
        (after instanceof XIdent) + ':' + after.expando);
      after.dispatchEvent(new Event('click'));
      out.push('listener-carried:' + clicks);
            "##,
            "ijk.js",
        )
        .unwrap();
    realm.script_task_checkpoint().unwrap();
    realm.run_until_idle().unwrap();
    assert_eq!(
        realm.eval_expr("__ijk.join('|')").unwrap(),
        JsValue::String(
            "true|false|0|1|true|11|ctx tail|2|LI+LI+LI|list|true|\
             Hello +bold|para|1|2|3|4294967295|sel:0|pos:2|\
             mod-char:3:l|mod-word:5:true|identity:false:true:7|\
             listener-carried:1|selectionchange:1"
                .into()
        )
    );
    // Realm reset: definitions, observers, selection gone.
    realm.reset_observers_custom_elements_selection();
    assert_eq!(
        realm
            .eval_expr(
                "[String(customElements.get('x-ident')), \
                  getSelection().rangeCount].join(',')"
            )
            .unwrap(),
        JsValue::String("undefined,0".into())
    );
    // Host drag-selection install/clear (fresh host: the
    // script replaced body content, #para is gone).
    realm.set_dom_host(Box::new(diff_host()));
    realm.reset_observers_custom_elements_selection();
    let para_key = realm
        .with_dom_host(|host| host.get_element_by_id("para"))
        .flatten()
        .expect("para key");
    assert!(realm.set_selection_from_boundaries((para_key, 0), (para_key, 2)));
    assert_eq!(
        realm.eval_expr("getSelection().toString()").unwrap(),
        JsValue::String("Hello bold".into())
    );
    assert!(!realm.set_selection_from_boundaries((para_key, 99), (para_key, 0)));
    realm.clear_selection();
    assert_eq!(
        realm.eval_expr("getSelection().rangeCount").unwrap(),
        JsValue::Number(0.0)
    );
    realm.reset_timers();
    realm.set_virtual_clock(false);
    realm.reset_observers_custom_elements_selection();
    realm.clear_dom_host();
    realm.reset_dom_state();
}
