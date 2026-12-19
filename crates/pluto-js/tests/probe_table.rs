//! ES probe table + test262-style subset (C12), in their
//! own test process: tok-js pools are bump-allocated with
//! no GC, and stage M's core prelude on top of the A-H
//! lib suite overflowed them in the shared unit-test realm
//! (the dom_stage_ijk.rs precedent). Moved verbatim from
//! tok_realm::tests; standings in TOK-JS-EMBEDDING.md.

use std::sync::Mutex;

use pluto_js::{EvalKind, JsEngine, JsValue, TokJsRealm};

static LOCK: Mutex<()> = Mutex::new(());

fn realm() -> (std::sync::MutexGuard<'static, ()>, TokJsRealm) {
    let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    (guard, TokJsRealm::new().expect("claim tok-js realm"))
}

// ---- ES probe vs QuickJS (C12) ----

#[test]
fn probe_table_tok_vs_quickjs() {
    let (_g, mut r) = realm();
    let tok = pluto_js::probe::probe_engine_with(&mut r);
    let quick = pluto_js::probe::probe_engine();
    println!("probe results (tok-js vs QuickJS-NG):");
    assert_eq!(tok.len(), quick.len());
    for (t, q) in tok.iter().zip(quick.iter()) {
        assert_eq!(t.name, q.name);
        println!(
            "  {:<28} tok {:<4} quick {:<4} {}",
            t.name,
            if t.passed { "PASS" } else { "FAIL" },
            if q.passed { "PASS" } else { "FAIL" },
            t.detail
        );
    }
    let tok_passed = tok.iter().filter(|i| i.passed).count();
    let quick_passed = quick.iter().filter(|i| i.passed).count();
    println!(
        "  tok-js {tok_passed}/{}  quickjs {quick_passed}/{}",
        tok.len(),
        quick.len()
    );
    // QuickJS baseline the programme is measured against.
    assert_eq!((quick_passed, quick.len()), (14, 16));
    // tok-js realm score (parse-gaps stage): modules /
    // top-level await / async rows run in-realm and
    // Array.fromAsync landed; only temporal / decorators
    // fail, absent in both engines.
    let find = |name: &str| tok.iter().find(|i| i.name == name).unwrap();
    for name in [
        "modules",
        "top-level-await",
        "async-generators",
        "bigint",
        "proxy",
        "test262: promise-ordering",
        "test262: async-await",
        "test262: classes",
        "test262: generators",
        "test262: destructuring",
        "test262: optional-chaining",
        "test262: nullish-coalescing",
        "test262: promise-all",
    ] {
        assert!(find(name).passed, "{name}: {}", find(name).detail);
    }
    assert!(
        find("array-fromAsync").passed,
        "array-fromAsync: {}",
        find("array-fromAsync").detail
    );
    for name in ["temporal", "decorators"] {
        assert!(!find(name).passed, "{name} unexpectedly passes");
    }
    assert_eq!(tok_passed, 14);
}

/// Curated Test262-style subset (C12): behaviour checks for
/// the ES2020+ surface tok-js landed, each an expression that
/// must evaluate to `true` (entries prefixed `await ` run
/// inside an async IIFE and are read back after draining
/// jobs). Run against both engines; the table is printed
/// with `--nocapture` and the standings recorded in
/// TOK-JS-EMBEDDING.md. Known-absent rows are included and
/// expected to fail on tok-js -- they are the honest gap
/// list, not hidden.
#[test]
fn test262_style_subset() {
    const SUBSET: &[(&str, &str)] = &[
        (
            "optional-call",
            "(() => { const o = { f: () => 7 }; return o.f?.() === 7 && o.g?.() === undefined; })()",
        ),
        (
            "logical-assign",
            "(() => { let a = null, b = 0, c = 1; a ??= 5; b ||= 6; c &&= 7; return a === 5 && b === 6 && c === 7; })()",
        ),
        (
            "numeric-separators",
            "1_000_000 === 1000000 && 0xFF_FF === 65535",
        ),
        (
            "bigint-ops",
            "10n * 10n === 100n && (2n ** 64n).toString() === '18446744073709551616'",
        ),
        (
            "bigint-mix-throws",
            "(() => { try { return 1n + 1 === 2; } catch (e) { return e.name === 'TypeError'; } })()",
        ),
        (
            "class-private",
            "(() => { class C { #x = 41; get() { return this.#x + 1; } } return new C().get() === 42; })()",
        ),
        (
            "class-static",
            "(() => { class C { static make() { return 42; } } return C.make() === 42; })()",
        ),
        (
            "string-replaceAll",
            "'a-b-a'.replaceAll('a', 'x') === 'x-b-x'",
        ),
        (
            "string-at",
            "'hello'.at(-1) === 'o' && 'hello'.at(9) === undefined",
        ),
        ("array-at", "[1,2,3].at(-2) === 2"),
        (
            "array-flatMap",
            "[1,2].flatMap(x => [x, x * 10]).join(',') === '1,10,2,20'",
        ),
        (
            "object-fromEntries",
            "Object.fromEntries([['a', 1], ['b', 2]]).b === 2",
        ),
        (
            "object-hasOwn",
            "Object.hasOwn({ a: 1 }, 'a') && !Object.hasOwn({ a: 1 }, 'b')",
        ),
        (
            "promise-allSettled",
            "await Promise.allSettled([Promise.resolve(1), Promise.reject(new Error('x'))]).then(r => r[0].status === 'fulfilled' && r[1].status === 'rejected')",
        ),
        (
            "promise-any",
            "await (Promise.any([Promise.reject(new Error('x')), Promise.resolve(42)]).then(v => v === 42))",
        ),
        (
            "promise-finally",
            "await Promise.resolve(42).finally(() => {}).then(v => v === 42)",
        ),
        (
            "async-await",
            "await (async () => { const v = await Promise.resolve(41); return v + 1 === 42; })()",
        ),
        (
            "async-generator",
            "await (async () => { async function* g() { yield 1; yield 2; } let s = 0; for await (const v of g()) s += v; return s === 3; })()",
        ),
        (
            "generator-yield-star",
            "(() => { function* a() { yield 1; yield 2; } function* b() { yield* a(); yield 3; } return [...b()].join(',') === '1,2,3'; })()",
        ),
        (
            "symbol-for",
            "Symbol.for('k') === Symbol.for('k') && Symbol.keyFor(Symbol.for('k')) === 'k'",
        ),
        (
            "symbol-iterator",
            "(() => { const o = { [Symbol.iterator]: function* () { yield 1; yield 2; } }; return [...o].join(',') === '1,2'; })()",
        ),
        (
            "proxy-traps",
            "(() => { const p = new Proxy({ x: 1 }, { get(t, k) { return k === 'x' ? 42 : t[k]; }, has(t, k) { return k === 'y'; } }); return p.x === 42 && 'y' in p; })()",
        ),
        (
            "proxy-revocable",
            "(() => { const r = Proxy.revocable({ x: 1 }, {}); r.revoke(); try { return r.proxy.x === 1; } catch (e) { return e.name === 'TypeError'; } })()",
        ),
        (
            "reflect",
            "(() => { const o = { x: 1 }; return Reflect.get(o, 'x') === 1 && Reflect.set(o, 'y', 2) && o.y === 2 && Reflect.ownKeys(o).length === 2; })()",
        ),
        (
            "map-set",
            "(() => { const m = new Map([['a', 1]]); const s = new Set([1, 1, 2]); return m.get('a') === 1 && s.size === 2 && s.has(2); })()",
        ),
        (
            "weakmap",
            "(() => { const k = {}; const w = new WeakMap(); w.set(k, 42); return w.get(k) === 42; })()",
        ),
        (
            "date-utc-iso",
            "new Date(Date.UTC(2026, 0, 2, 3, 4, 5)).toISOString() === '2026-01-02T03:04:05.000Z'",
        ),
        (
            "regexp-named-groups",
            "(() => { const m = /(?<y>\\d{4})-(?<m>\\d{2})/.exec('2026-12'); return m.groups.y === '2026' && m.groups.m === '12'; })()",
        ),
        (
            "regexp-dotall-sticky",
            "/a.b/s.test('a\\nb') && (() => { const r = /a/y; r.lastIndex = 1; return r.test('ba'); })()",
        ),
        (
            "string-matchAll",
            "[...'a1b2'.matchAll(/[a-z](\\d)/g)].map(m => m[1]).join(',') === '1,2'",
        ),
        (
            "destructuring-rest",
            "(() => { const { a = 5, ...rest } = { b: 1 }; return a === 5 && rest.b === 1; })()",
        ),
        ("spread-call", "Math.max(...[1, 9, 3]) === 9"),
        (
            "tagged-template",
            "(() => { const tag = (s, v) => s[0] + v + s[1]; return tag`x${42}y` === 'x42y'; })()",
        ),
        (
            "object-defineProperty-getter",
            "(() => { const o = {}; let n = 0; Object.defineProperty(o, 'x', { get() { return ++n; } }); return o.x === 1 && o.x === 2; })()",
        ),
        (
            "object-freeze",
            "(() => { const o = Object.freeze({ x: 1 }); try { o.x = 2; } catch (e) {} return o.x === 1 && Object.isFrozen(o); })()",
        ),
        (
            "array-from-mapfn",
            "Array.from({ length: 3 }, (_, i) => i * i).join(',') === '0,1,4'",
        ),
        (
            "string-codePoint",
            "'\\u{1F600}'.codePointAt(0) === 0x1F600 && String.fromCodePoint(0x1F600).length === 2",
        ),
        (
            "utf16-length",
            "'\\u{1F600}'.length === 2 && '\\u{1F600}'.charCodeAt(0) === 0xD83D",
        ),
        (
            "number-isSafeInteger",
            "Number.isSafeInteger(9007199254740991) && !Number.isSafeInteger(9007199254740992)",
        ),
        ("error-cause", "new Error('x', { cause: 42 }).cause === 42"),
        ("globalThis", "globalThis.globalThis === globalThis"),
        (
            "typed-array",
            "(() => { const a = new Uint8Array([1, 2, 3]); return a.length === 3 && a[1] === 2; })()",
        ),
        (
            "array-findLast",
            "[1, 2, 3, 2].findLast(x => x === 2) === 2",
        ),
        (
            "array-toSorted",
            "[3, 1, 2].toSorted().join(',') === '1,2,3'",
        ),
        (
            "string-normalize",
            "'e\\u0301'.normalize('NFC') === '\\u00e9'",
        ),
        (
            "weakref",
            "(() => { const r = new WeakRef({ x: 42 }); return r.deref().x === 42; })()",
        ),
        ("structuredClone", "structuredClone({ a: [1] }).a[0] === 1"),
        ("queueMicrotask", "typeof queueMicrotask === 'function'"),
    ];
    fn run<E: JsEngine>(realm: &mut E, source: &str) -> bool {
        if let Some(expr) = source.strip_prefix("await ") {
            let script = format!(
                "globalThis.__subset_v = undefined; \
                 (async () => {{ globalThis.__subset_v = await ({expr}); }})();"
            );
            if realm.eval(EvalKind::Classic, &script, "subset.js").is_err() {
                return false;
            }
            if realm.drain_jobs().is_err() {
                return false;
            }
            matches!(
                realm.eval(EvalKind::Classic, "globalThis.__subset_v", "subset.js"),
                Ok(JsValue::Bool(true))
            )
        } else {
            matches!(
                realm.eval(EvalKind::Classic, source, "subset.js"),
                Ok(JsValue::Bool(true))
            )
        }
    }
    let (_g, mut tok) = realm();
    let mut quick =
        pluto_js::TabRealm::new(&pluto_js::RealmConfig::default()).expect("quickjs realm");
    let (mut tok_pass, mut quick_pass) = (0usize, 0usize);
    let mut tok_failures = Vec::new();
    println!("test262-style subset ({} rows):", SUBSET.len());
    for (name, source) in SUBSET {
        let t = run(&mut tok, source);
        let q = run(&mut quick, source);
        tok_pass += usize::from(t);
        quick_pass += usize::from(q);
        if !t {
            tok_failures.push(*name);
        }
        println!(
            "  {:<28} tok {:<4} quick {:<4}",
            name,
            if t { "PASS" } else { "FAIL" },
            if q { "PASS" } else { "FAIL" }
        );
    }
    println!(
        "  tok-js {tok_pass}/{}  quickjs {quick_pass}/{}  tok failures: {tok_failures:?}",
        SUBSET.len(),
        SUBSET.len()
    );
    // Every row is a landed-surface behaviour except the
    // known-absent tail; the exact failure list is asserted
    // so a regression (or a fix) updates the standings docs.
    assert_eq!(tok_failures, EXPECTED_TOK_SUBSET_FAILURES);
}

/// Subset rows tok-js does not pass yet (C12 standings;
/// update with TOK-JS-EMBEDDING.md when one lands).
/// Stage L landed typed-array + structuredClone in the
/// prelude; the parse-gaps stage landed logical assignment,
/// class private fields, tagged templates, String.normalize
/// and WeakRef in the engine, so every row passes now.
const EXPECTED_TOK_SUBSET_FAILURES: &[&str] = &[];
