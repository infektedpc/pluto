# Embedding tok-js in Pluto (2026-12-15)

tok-js is a JavaScript engine + baseline JIT written in Tok
(`~/workspace/tok-js/js.tok`, 27,626 lines; 1.54 MB CLI binary). Pluto's JS today is
QuickJS-NG via rquickjs: a good interpreter, no JIT. The plan is
tok-js behind Pluto's existing `JsEngine` trait, in stages, with
QuickJS as the default until each stage proves parity. This file is
the contract both sides build against.

## What exists today

- tok-js: lexer/Pratt parser, bytecode VM, hidden classes + inline
  caches, rope strings, mark-sweep GC, closures, classes (incl.
  `super`), JSON, Promise/Map/Set/Date/RegExp/Symbol/accessors/
  async/generators/modules/BigInt/Proxy/UTF-16, differential tests
  vs Node (36/36), baseline x86-64 JIT (function + OSR, regalloc,
  Math intrinsics).
  Embed seam in Tok: `jsInit()` once, `jsEval(src) -> bool` per
  script, `jsEvalClassicAwait` (sloppy global scope + top-level
  await), module host API (`jsModuleDefine/Alias/Start/Poll/Eval`,
  `jsEvalModule`, `jsModuleMissingSpecifier`), globals persist
  across evals; errors return with
  `jsLastErrorKind()` (1 exception, 2 parse, 3 deadline, 4 memory,
  5 unhandled rejection, 6 pending on a host event), completion
  via `jsCompletionTag/Num/Obj`,
  budgets via `jsSetDeadlineMs`/`jsSetMemoryLimit`, console via the
  `pluto_console(level, msg)` host extern.
- Pluto: `JsEngine` trait (`src/engine.rs`) with no QuickJS types in
  the public API; `TabRealm` is the QuickJS implementation; the
  event loop (`TabJs`) is host-owned; one renderer process per tab,
  which fits tok-js's global-state/single-realm shape.
- Pluto host trampoline: `src/tok_host.rs` provides
  `tok_jit_alloc` / `tok_jit_seal` / `tok_jit_call_d` as Rust
  `#[no_mangle]` symbols, W^X (RW alloc, seal to RX), tested.

## The ABI tok-js must export (Tok side)

Tok gained `export fn` + `--lib` on 2026-12-15 (both compilers,
fixpoint intact), so the static-lib path exists. The Pluto-side
wrapper (`tok/tokjs.tok.in`) exports the ABI below as built in
stages 1–2 (slice parameters cross as `(ptr, len)` i64 pairs):

```c
// lifecycle: one realm per renderer process (no shutdown/reset yet)
long tokjs_init(void);                    // 0 ok; idempotent

// evaluation: source is UTF-8 bytes, not NUL-terminated.
// returns status: 0 ok, 1 JS exception, 2 parse error,
// 3 deadline interrupt, 4 memory limit, 5 unhandled rejection.
// The realm survives every status. eval_expr parenthesises.
long tokjs_eval(const char *src, long len);
long tokjs_eval_expr(const char *src, long len);
long tokjs_last_status(void);

// completion value of the last eval (last expression statement)
// tag: 0 undef 1 null 2 bool 3 num 4 str 5 obj 6 arr 7 fn 8 builtin
long   tokjs_last_tag(void);
double tokjs_last_num(void);
long   tokjs_last_obj(void);
long   tokjs_last_str(char *buf, long cap);    // bytes written
long   tokjs_last_error(char *buf, long cap);  // bytes written

// modules + classic-await (stage D). Same status codes, plus
// 6 = still pending on a host event (resumes on settle + drain;
// loop hosts use start/poll). define: 1 defined, 0 refused
// (already instantiated -- dedup by resolved specifier).
// start/poll: 0 evaluated, 1 pending, -status on error.
long tokjs_eval_await(const char *src, long len);
long tokjs_module_define(const char *spec, long slen,
                         const char *src, long len);
long tokjs_module_alias(const char *spec, long slen,
                        const char *target, long tlen);
long tokjs_eval_module(const char *spec, long slen,
                       const char *src, long len);
long tokjs_module_start(const char *entry, long len);
long tokjs_module_poll(const char *entry, long len);
long tokjs_module_missing(char *buf, long cap); // bytes written

// promise microtasks: jobs run (>= 0), or -status on interrupt
// (remaining jobs stay queued). eval already drains after each
// script; this is for host-queued / throw-orphaned jobs.
long tokjs_drain_jobs(void);

// budgets: Pluto's realm contract (see RealmConfig). The deadline
// is a per-eval/drain budget in ms (0 = disarmed), checked on VM
// ticks and via a JIT back-edge counter that bails to the
// interpreter for the exact wall-clock check; the interrupt is
// uncatchable. The memory limit caps the tokjs_memory_used()
// arena estimate (checked on VM ticks; 0 = no cap).
void tokjs_set_deadline_ms(long ms);
void tokjs_set_memory_limit(long bytes);
long tokjs_memory_used(void);

// host functions: Tok declares these extern, Rust implements them.
// Console is built (levels 0 log 1 info 2 debug 3 warn 4 error,
// message without trailing newline, captured as (level, message)
// pairs like BindingState::console_lines).
extern void pluto_console(long level, const char *msg, long len);

// DOM family 1 (C11): window/document/location/navigator basics.
// The engine's __tokHost bridge builtin crosses to these; Pluto's
// JS prelude (tok/dom_prelude.js, embedded by build.rs, installed
// once by tokjs_init) captures the bridge in a closure, deletes
// the global, and defines the family objects over it. String
// getters copy out and return the full byte length (engine
// retries with a bigger buffer). Setters/navigate return 1 when
// accepted/recorded, 0 when refused/ignored (no head,
// unparseable URL -- the QuickJS bindings' semantics). Host state
// is TokDomState in src/tok_host.rs; TokJsRealm exposes it
// (dom_state/set_dom_state/take_navigations) plus
// dispatch_host_event(window|document, type) for host-fired
// events into addEventListener/on* listeners.
extern long pluto_host_title(char *buf, long cap);
extern long pluto_host_set_title(const char *v, long len);
extern long pluto_host_url(char *buf, long cap);
extern long pluto_host_navigate(const char *v, long len, long replace);
extern long pluto_host_reload(void);
extern long pluto_host_user_agent(char *buf, long cap);
extern long pluto_host_language(char *buf, long cap);
extern long pluto_host_online(void);
extern long pluto_host_ready_state(char *buf, long cap);
extern long pluto_host_window_name(char *buf, long cap);
extern long pluto_host_set_window_name(const char *v, long len);
```

Value crossing: tag/num/obj triples (tok-js's representation; Tok
has no bit ops, so no NaN-boxing). Strings cross as (ptr,len) into
a caller buffer or via a copy-out call — never as a pointer into
tok-js's arena that Pluto holds across a GC.

JIT: tok-js emits machine code into `tok_jit_alloc` memory, calls
`tok_jit_seal` before first execution (W^X), and calls through
`tok_jit_call2`. Deadline: native code decrements a shared
back-edge counter on unconditional back-edges, the do-while
conditional back-edge, tail calls and function entry; exhaustion
bails (status 2) to the interpreter, which checks the wall clock
exactly and throws the uncatchable interrupt if past it. Pluto's
script budget (`DEFAULT_SCRIPT_BUDGET`, 5 s) is armed per eval
from `RealmConfig`; bench cost measured nil (loop-sum 39.8 ms
with the budget armed vs 39 ms stage 1). Long builtin loops
(regex, sort) are not deadline-checked.

## JsEngine mapping (Pluto side)

| JsEngine method | tok-js | notes |
|---|---|---|
| `eval(Classic)` | `tokjs_eval` | completion value via `tokjs_last_value` |
| `eval(ClassicAwait)` | `tokjs_eval_await` | sloppy global scope + TLA, run to settlement draining microtasks, returns `undefined` (TabRealm parity); pending-on-host-event is `JsError::Internal`/`pending`, not watchdog — realm not poisoned, script resumes on settle + `drain_jobs` |
| `eval(Module)` / `eval_module` | `tokjs_eval_module` | define + evaluate to settlement; dedup by resolved URL (re-eval no-op); link errors are exceptions with no side effects |
| `install_module_loader` | sync `ModuleSources` | same contract as TabRealm: host pre-fetches, engine never fetches. Realm syncs define/alias into tok-js when the shared map's generation changes (checked at every eval entry, hash-skipping unchanged sources), so late inserts are honoured; dynamic `import()` sees the graph. Exact top-level import-map entries only — scopes/prefix mappings deopt |
| `start_module` / `poll_module` | `tokjs_module_start/poll` | TabRealm signatures; loop-driven TLA on host events |
| `compile_*` / `eval_*_bytecode` | — | honest deopt stays: no bytecode serialisation: cache source hash, re-eval |
| `drain_jobs` | `tokjs_drain_jobs` | eval drains its own jobs; host drain for orphaned/host-queued |
| `memory_usage_bytes` | `tokjs_memory_used` | arena-estimate bytes |

Deopt rule, same as every tier decision in Pluto: anything tok-js
cannot run yet runs in QuickJS. Page semantics never change because
of the engine swap; a script tok-js rejects is a QuickJS script.

## Known tok-js gaps vs QuickJS (honest list)

Engine surface is now broad (Promise/Map/Set/Date/RegExp/Symbol/
accessors/async/generators/modules/BigInt/Proxy/UTF-16/super/
optional-call all landed 2026-12-15; modules/TLA/classic-await
wired into the realm in final stage D). Remaining engine gaps:
private fields, logical assignment, tagged templates, TypedArrays,
`String.prototype.normalize`, WeakRef, structuredClone, Temporal,
decorators, `Array.fromAsync`, labels, `eval`. Realm gaps are
separate: DOM beyond family 1 (node tree, constructors, timers,
history, storage, fetch, …) is unbuilt — each family lands
against `pluto_host_*` externs + prelude, QuickJS deopt
meanwhile (update 2026-12-16: DOM programme stages A–H below
land node/events/CSSOM/timers/fetch/XHR/storage/history/
forms/canvas; observers/shadow/range/streams/workers remain);
bytecode stays deopt; import-map scopes/prefix
mappings unhonoured. Arena caps are the hard ceiling (64 MiB
Tok arena, ~1.3 MiB scratch headroom now mark/reset-disciplined
per eval, 32k live objects, 256 modules, no realm reset — a
navigated document reusing a module URL gets the old module).
Final bench 2026-12-15: vs Node v24 wall geomean **0.64x**
(startup 4.82 ms vs 86.15 ms median) but startup-subtracted
compute geomean **2.92x** behind V8 (gc 30.9x, strings 12.4x,
arrays 3.49x, closures 3.02x, fib 1.50x, jitloop 1.17x, loop
0.94x, objects 0.80x; median of 7, outputs identical). Vs
QuickJS (tok_bench release, best of 5, n=10M): loop-sum
18.1 ms vs 416.7 (**23.1x**), fib-iter 207.1 vs 401.1
(**1.94x**), poly 144.4 vs 345.4 (**2.39x**).

## Probe standings (C12 + final stage D, 2026-12-15)

`probe.rs` generalised over `JsEngine`
(`probe_engine_with`); same 16 rows against both realms
(`tok_realm::tests::probe_table_tok_vs_quickjs`, `--nocapture`
prints the table):

| row | tok-js | QuickJS |
|---|---|---|
| modules | PASS | PASS |
| top-level-await | PASS | PASS |
| async-generators | PASS | PASS |
| bigint | PASS | PASS |
| proxy | PASS | PASS |
| temporal | FAIL | FAIL |
| array-fromAsync | FAIL | PASS |
| decorators | FAIL | FAIL |
| test262: promise-ordering | PASS | PASS |
| test262: async-await | PASS | PASS |
| test262: classes | PASS | PASS |
| test262: generators | PASS | PASS |
| test262: destructuring | PASS | PASS |
| test262: optional-chaining | PASS | PASS |
| test262: nullish-coalescing | PASS | PASS |
| test262: promise-all | PASS | PASS |
| **total** | **13/16** | **14/16** |

Stage D wiring modules/TLA/classic-await into `TokJsRealm` was
the single biggest probe lever: +5 rows, 8/16 → **13/16**. The
only remaining failures are absent in the engine: temporal and
decorators (also absent in QuickJS) and `Array.fromAsync`
(QuickJS-only).

Curated Test262-style subset (`tok_realm::tests::test262_style_subset`,
48 behaviour rows run on both engines): **tok-js 41/48, QuickJS
46/48**. tok-js failures: logical-assign, class-private,
tagged-template, typed-array, string-normalize, weakref,
structuredClone (the last two also fail on QuickJS). The exact
failure list is asserted in the test so standings cannot drift
silently.

## Stages

1. **Embed proof — DONE 2026-12-15 (local, unpushed).**
   `TokJsRealm` (`src/tok_realm.rs`) implements `JsEngine`
   eval-only behind the `tok-js` cargo feature; `build.rs` runs
   tokc `--lib` → asm → cc → static lib (feature off = no Tok
   toolchain needed, QuickJS default; x86_64 Linux only, other
   targets fail the build honestly). Wrapper
   `tok/tokjs.tok.in` wraps scripts in JS try/catch so exceptions
   return as errors; JIT code runs in-process through
   `src/tok_host.rs` (alloc/seal/call_d/call2/libm_addr, W^X —
   tok-js JIT stage 2 already calls `tok_jit_seal`, no RWX
   interim needed). Bench: `examples/tok_bench.rs`.
   Stage-1 gaps (all closed in stage 2, below), precisely:
   * **Syntax errors exit the process** (js.tok lexer/parser
     `exit(1)`); uncaught JS exceptions would too without the
     wrapper's try/catch. Parse-error returns are tok-js-side
     stage-2 work. Do not feed page scripts to this realm yet.
   * **Completion value** is `globalThis.__tokjs_result`
     (undefined unless assigned); `eval_expr` wraps an expression
     properly. General completion needs engine support.
   * **console.log writes to stdout** (tok-js `print`); host
     callback redirection is stage-2 host ABI.
   * **No deadline/memory budgets** (no exports yet); one realm
     per process, enforced; no reset — globals persist across
     realm drop/recreate.
2. **Host ABI — console/budgets/drain DONE 2026-12-15 (local,
   unpushed); DOM family 1 DONE (C11, local, unpushed).**
   Parse-error returns + completion value (tok-js side),
   `pluto_console` capture, `tokjs_drain_jobs`, deadline (VM +
   JIT back-edges) and memory limit wired from `RealmConfig`.
   DOM family 1 = window/document/location/navigator basics:
   design chosen by evidence — a JS prelude in the wrapper
   (`tok/dom_prelude.js`) over one engine bridge builtin
   (`__tokHost`, captured in a closure and deleted before page
   code) crossing to `pluto_host_*` externs + `TokDomState` in
   `src/tok_host.rs`, rather than a new host-object kind in the
   arena (identity is then ordinary JS object identity:
   `window === globalThis`, `window.location ===
   document.location`; getters read host state fresh; navigation
   requests are recorded for the shell, never performed
   in-realm; host events fire via `dispatch_host_event`).
   Semantics mirror the QuickJS bindings (live UA from
   `pluto_net::user_agent_for_url`, unparseable navigation
   ignored, no-head title set throws the same TypeError).
   Production wiring still owed: fill `TokDomState` from the tab
   `DomHost` and drain navigations into `request_navigation`.
   Remaining: timers (event loop already host-owned), then DOM
   families 2+ (node tree first) against the same bridge
   pattern. The 17 rquickjs-coupled binding files are the work;
   each family lands with tests on both engines.
3. **JIT hardening.** W^X seal and deadline back-edge checks are
   wired; shape-guarded loads / OSR / Math intrinsics / regalloc
   landed in tok-js JIT stage 2. Next: elements kinds, inlining,
   generational GC.
4. **Modules + classic-await — DONE 2026-12-15 (final stage D,
   local, unpushed).** Engine `jsEvalClassicAwait` (sloppy global
   scope, async top context, kind-6 pending with GC-rooted
   promise), wrapper exports for define/alias/start/poll/eval/
   missing-specifier, `TokJsRealm::install_module_loader` syncing
   Pluto's `ModuleSources` (generation + source-hash gated) with
   TabRealm-shaped `start_module`/`poll_module`; bytecode deopt
   stays. Probe 8/16 → 13/16. The realm suite also exposed an
   arena-exhaustion hang (scratch allocs leaking per eval against
   ~1.3 MiB headroom): entry + big-site `arena_mark`/`arena_reset`
   discipline in the engine, pinned by host + realm tests.
5. **Default flip.** Only when the probe passes and the binding
   tests are green on tok-js. QuickJS stays as the deopt path
   until then, and probably after. Remaining programme: DOM
   families 2+ and production `TokDomState` wiring, engine
   surface gaps (TypedArrays, private fields, tagged templates,
   logical assignment, normalize, WeakRef, structuredClone,
   Temporal/decorators/fromAsync), arena-cap funding or a
   context-struct refactor for realm reset/multi-realm.

## Final standings + push order (2026-12-15)

tok-js: 27,626 lines of Tok, 1.54 MB binary, ~5 ms startup,
differential vs Node 36/36, host ABI all-pass, probe 13/16 vs
QuickJS 14/16, Test262-style subset 41/48 vs 46/48, bench above.
Pluto: `TokJsRealm` behind the off-by-default `tok-js` feature
covers classic/classic-await/module eval, module graph from
`ModuleSources`, loop-driven start/poll, DOM family 1, console,
budgets, drain; bytecode + DOM families 2+ + engine gaps deopt
to QuickJS, which stays default. **Push order: tok-lang already
pushed; tok-js first, then Pluto, each only on Erin's word.
Nothing in stage D is pushed.**

## DOM bindings programme (2026-12-16, Erin: "adding all the DOM stuff now")

Goal: decouple DOM bindings from rquickjs family by family until
the tok-js default flip is boring. Default does NOT flip in this
programme; each family is differential-proven (same script on
QuickJS realm vs tok-js realm, same observable result), existing
binding tests stay green feature-off, feature-on counts reported.

### Stage 1 inventory (binding families, lines, page-visible APIs)

| file | lines | page-visible surface |
|---|---|---|
| dom.rs | 9,773 | Node/Element/Document tree, attributes, classList/dataset, queries, innerHTML, style helpers, collections, URL, console, window, constructors |
| service_worker.rs | 4,632 | SW registration/lifecycle, Cache Storage (worker realm too) |
| fetch.rs | 2,478 | fetch/Request/Response/Headers, streams plumbing |
| worker.rs | 2,209 | dedicated Worker, postMessage, structured clone |
| events.rs | 2,169 | Event/EventTarget, Mouse/Keyboard/Pointer/etc, dispatch/bubbling |
| range.rs | 1,803 | Range, Selection, TreeWalker/NodeIterator |
| xhr.rs | 1,352 | XMLHttpRequest |
| media.rs | 1,290 | HTMLMediaElement, canvas helpers |
| mod.rs | 1,235 | install orchestration, BindingState |
| subtle.rs | 1,185 | crypto.subtle |
| permissions.rs | 1,152 | navigator.permissions, geolocation-ish, location/navigator extras |
| forms.rs | 1,111 | FormData, form controls |
| storage.rs | 934 | local/session storage, cookies |
| observers.rs | 855 | Mutation/Intersection/ResizeObserver |
| eventsource.rs | 763 | EventSource (SSE) |
| custom_elements.rs | 664 | customElements, shadow DOM |
| websocket.rs | 641 | WebSocket |
| streams.rs | 618 | Readable/Writable/TransformStream |
| blob.rs | 409 | Blob/File/FileReader, object URLs |
| indexed_db.rs | 361 | IndexedDB |
| fonts.rs | 311 | document.fonts |
| text_encoding.rs | 307 | TextEncoder/Decoder |
| history.rs | 241 | history push/replace/traversal |
| webgl.rs | 223 | WebGL1 context |
| api178.rs | 54 | deep JS API surface additions |
| performance.rs | 20 | performance timeline |

(tests.rs 8,839 + test_host.rs 2,992 + tests_canvas/media/webgl
are test infrastructure, not bindings. `DomHost` in `src/host.rs`
is already engine-neutral: generational `DomKey` handles,
validate-on-crossing, no engine types — the seam this programme
builds on. The rquickjs coupling is the binding layer above it.)

Ranked order by real-page impact: (A) generic host ABI +
Node/Element core + Document queries; (B) events full dispatch;
(C) CSSOM style + geometry; (D) timers/rAF; (E) fetch/XHR;
(F) storage/history/location completion; (G) forms/inputs;
(H) canvas 2d; (I) observers; (J) custom elements/shadow;
(K) range/selection; (L) blob/text-encoding/streams/websocket/
eventsource; (M) worker/service-worker/indexeddb/subtle/webgl/
media/fonts/permissions/api178 (realm-shared where possible).
Page proof + flip-readiness report last.

### Generic host ABI (stage A design)

One new extern, op-coded, so new families need no js.tok change:
`pluto_host_call(op, a, b, c, out) -> i64` where `a` is a DomKey
handle (slotmap FFI bits as i64, 0 = null), `b`/`c` are UTF-8
string args, `out` is a copy-out buffer. Return: handle/status/
count as i64, or for string ops the full byte length (negative =
absent/null; engine retries with a bigger buffer, family-1
pattern). List ops return space-separated handles as a string.
JS side: `__tokHost(op, a, b, c, wantStr)` in js.tok (legacy ops
1–11 unchanged); prelude captures it, identity cache
handle→wrapper object, prototypes in JS. Rust side: process-wide
`Box<dyn DomHost + Send>` in `src/tok_host.rs`, installed via
`TokJsRealm::set_dom_host`; ops dispatch to DomHost methods.
Callbacks JS→host (event listeners) stay in JS: host fires via
`__plutoFireEvent`-style entry points, generalised per family.

### Stage A — DONE 2026-12-16 (local, unpushed)

Generic ABI + Node/Element core + Document queries,
differential-proven: **34/34 scripts** identical on QuickJS
(`TabJs` + `TestHost`) vs tok-js (`TokJsRealm` + identical
`TestHost` through `pluto_host_call`), completion value +
console lines compared (`tok_realm::tests::dom_stage_a_differential`,
reusable harness `run_differential`). Counts: feature-off
**418/0/2** (baseline unchanged), feature-on **442/0/2**
(baseline 440 + 2 stage-A tests), tok-js differential vs Node
**36/36** + host ABI test all-pass, CLI builds/runs (shim stub
returns -1). js.tok: `extern pluto_host_call(op, a, b, c, out)`,
`__tokHost` ops >= 1000 cross generically (wantStr = string
copy-out with buffer-retry, negative = JS null; else i64 as
number), legacy ops 1–11 byte-identical. Rust:
`pluto_host_call` in `src/tok_host.rs` dispatching to a
process-wide `Mutex<Option<Box<dyn DomHost + Send>>>`
(`set_dom_host`/`clear_dom_host`/`with_dom_host`, mirrored on
`TokJsRealm`); handle = DomKey slotmap FFI bits as i64
(`data().as_ffi()`/`KeyData::from_ffi`, 0 = null — versions are
odd so a live key never encodes as 0, generation preserved so
stale handles validate false; exact as a JS number while
version < 2^21). No host / unknown op / panicking host method
returns -1 (absent), never a crash (`catch_unwind` at the C
boundary). Op 1001 reports a host generation counter bumped on
install/clear so the JS identity cache drops wrappers minted
against a swapped host. With a host installed it is also the
source of truth for `document.title`/`location.href` (family-1
externs consult it first; `TokDomState` is the no-host
fallback; navigation recording still goes through
`TokDomState` until production wiring).

Op table (a = handle, b/c = strings, second handle as decimal
string in b/c; S = string copy-out, negative = null; list =
space-separated handles; tree status 0 ok, 1
HierarchyRequestError, 2 NotFoundError, 3 stale, 4
InvalidStateError, 5 NotSupportedError):

| op | call | op | call |
|---|---|---|---|
| 1000 | validate(a) → 0/1 | 1019 | has_attribute(a,b) |
| 1001 | host_generation → i64 | 1020 | attribute_names(a) S (\n-joined) |
| 1002 | document_node → handle | 1021 | create_element(b) |
| 1003 | document_element(a=doc) | 1022 | create_text_node(b) |
| 1004 | body(a=doc) | 1023 | create_comment(b) |
| 1005 | head(a=doc) | 1024 | create_document_fragment |
| 1006 | parent(a) | 1025 | append_child(a,b=child) status |
| 1007 | children(a) S list | 1026 | insert_before(a,b=child,c=sib\|"0") |
| 1008 | node_type(a) → i64\|-1 | 1027 | remove_child(a,b=child) status |
| 1009 | node_name(a) S | 1028 | replace_child(a,b=new,c=old) |
| 1010 | tag_name(a) S (raw) | 1029 | get_element_by_id(a=doc,b) |
| 1011 | namespace_uri(a) S | 1030 | query_selector(a,b) |
| 1012 | text_content(a) S | 1031 | query_selector_all(a,b) S list |
| 1013 | set_text_content(a,b) 1/0 | 1032 | collection_items(a,b=kind,c=arg\narg2) S |
| 1014 | character_data(a) S | 1033 | inner_html(a) S |
| 1015 | set_character_data(a,b) 1/0 | 1034 | set_inner_html(a,b) 1/0 |
| 1016 | get_attribute(a,b) S | 1035 | clone_node(a,b="1" deep) |
| 1017 | set_attribute(a,b,c) 1/0 | 1036 | matches(a,b=selector) 0/1 |
| 1018 | remove_attribute(a,b) 1/0 | | |

Prelude surface: Node/Element/HTMLElement/Text/Comment/
Document/DocumentFragment/EventTarget/DOMTokenList/
HTMLCollection/NodeList + per-tag `HTML*Element` constructors
(illegal-constructor shape, Text/Comment real), identity cache
(`document.body === document.body`, parentNode identity),
nodeType/nodeName/tagName/namespaceURI, parent/child/sibling
traversal (+ element variants), childNodes Array snapshot,
children/getElementsByTagName/ClassName live HTMLCollection
proxies (length/item/namedItem/index/named/iterator/ownKeys),
appendChild/insertBefore/removeChild/replaceChild/remove/
append/prepend/before/after/replaceWith with QuickJS
DOMException shapes, textContent, innerHTML, attributes
(get/set/remove/has/names/toggle + NamedNodeMap-shaped
`attributes`), id/className/lang/hreflang reflection,
classList, dataset Proxy, createElement/TextNode/Comment/
DocumentFragment, documentElement/head/body, getElementById,
querySelector(All) (document/element/fragment scope),
matches/closest, contains, isConnected, ownerDocument,
cloneNode, hasChildNodes, getRootNode,
compareDocumentPosition, normalize, CharacterData.data,
DOMException, Event/CustomEvent constructors + target-only
node listeners (bubbling is stage B).

Gaps / divergences (honest list):

- `outerHTML` does not exist on either engine (no `DomHost`
  support; pinned by a differential script). `localName`,
  `CharacterData.length` likewise absent, mirroring QuickJS.
- classList `replace`/`length`/`item`/iterator/`toString` are
  tok-js-only spec surface the QuickJS token list lacks yet
  (task-required `replace`; tested tok-only, not differential).
- QuickJS departures mirrored exactly: childNodes/
  querySelectorAll plain Arrays (not NodeList), invalid
  selector → null/[]/false, `HTMLElement.prototype ===
  Element.prototype`, Text/Comment share one prototype
  (comment `instanceof Text` is true), children collection
  includes text/comment nodes when the host's
  `collection_items("children")` default does (TestHost),
  `matches`/`closest` on a detached element match nothing
  (host query over the document), append/prepend/before/
  after/replaceWith on Element only, `textContent = null`
  writes `"null"`, createElement rejects `_` in tag names.
- Node event listeners are target-only in stage A (full
  dispatch landed in stage B, below).
- Production wiring still owed: install the tab `DomHost` via
  `set_dom_host` and drain `TokDomState` navigations into it;
  until then the core is proven against `TestHost` only, and
  the default engine does not flip.
- Detached-document parts (documentElement/body/head/
  getElementById) walk the given document handle, ready for
  `createHTMLDocument`, but that constructor itself is a later
  family; `ownerDocument` for detached-tree nodes falls back
  to the main document (QuickJS records per-tree owners).


### Stage B — DONE 2026-12-16 (local, unpushed)

Events, full dispatch, differential-proven: **37/37 new
scripts** (`tok_realm::tests::dom_stage_b_differential`,
`DOM_STAGE_B_SCRIPTS`) plus a host-fired-events test, on top
of stage A's 34/34. Counts: feature-off **418/0/2**
(unchanged), feature-on **444/0/2** (442 + 2 stage-B tests).
js.tok untouched. New host ops 1037–1044 (is_disabled,
input_type, form_checked -1|0|1, set_form_checked,
form_owner, active_element, focus_element, blur_element);
everything else is prelude JS over the stage-A ABI.

Surface: real `EventTarget` constructor (standalone targets
never propagate; `window instanceof EventTarget` is false,
Node/Element/Document/Text true, QuickJS parity),
`Event`/`CustomEvent` plus every subclass the QuickJS realm
provides — UI/Focus/Mouse/Wheel/Keyboard/Composition/Touch/
Gamepad/Input/PopState/HashChange/PageTransition/
SecurityPolicyViolation (events.rs), Message/Error (worker.rs),
Pointer/Drag/Clipboard/Storage/PromiseRejection/
BeforeUnload/Animation/Transition/DeviceMotion/
DeviceOrientation (api178.js eventClass defaults, no
coercion) — with the same init-dict fields, defaults,
prototype chains, `init*Event` methods and
requires-new behaviour. No `ProgressEvent`/`SubmitEvent`/
`CloseEvent` constructors exist in QuickJS; none here
(pinned). Full propagation: capture window→document→…→parent,
target phase (capture+bubble in registration order), bubble
to window; `eventPhase`, `composedPath()` (full path during
dispatch, `[]` after), `target`/`srcElement`/`currentTarget`
lifecycle (currentTarget null and phase 0 after),
`window.event` set/restored incl. nested dispatch and the
script-replaced `[Replaceable]` case, redispatch rules
(nested redispatch and uninitialized `createEvent` events
throw `InvalidStateError`; redispatch after completion
allowed, flags cleared, `defaultPrevented` persists;
stop-before-dispatch runs no listeners).
`addEventListener` options capture/once/passive with
QuickJS parsing (boolean/number/string = capture, options
getters read first and their throws swallowed, primitive
listeners silently ignored), default-passive
touchstart/touchmove/wheel/mousewheel on window/document/
html/body, passive `preventDefault` ignored, duplicate
registration no-op, `removeEventListener` capture matching,
`handleEvent` objects (looked up at dispatch, `this` = the
object). `on*` handler properties: the 66
`GLOBAL_EVENT_HANDLER_NAMES` on Element and Document
prototypes, registration-order interleaving, reassignment
moves to the end, non-function assignment removes; the
window wires only onpopstate/onhashchange/onmessage/onload/
onstorage plus a plain writable `onerror` (QuickJS parity —
`window.onresize` etc. are expandos that never fire).
Listener exceptions never stop dispatch and never throw to
the dispatcher: recorded as `event listener threw: {message}`
(console.error too, matching QuickJS) and drained host-side
via `TokJsRealm::take_event_errors`. `Element.click()`
(MouseEvent, disabled no-op, checkbox/radio pre-click
activation with input/change post steps and canceled-click
restore, plain-`Event` clicks do not activate),
`focus()`/`blur()` + `document.activeElement` + `checked`
(the forms surface activation needs), `document.createEvent`
legacy interface mapping. Host-fired events generalised:
`__plutoFireEvent(target, type, init)` where target is
`"window"`/`"document"`/element handle and init carries
bubbles/cancelable/composed overrides, a `ctor` name
(Mouse/Keyboard/Input typed-external shape) and extra fields
copied onto the event (storage shape); Rust side
`dispatch_host_event` (unchanged signature),
`dispatch_host_event_init`, `dispatch_host_event_at(DomKey,
…)`. Defaults mirror QuickJS `dispatch_external`: cancelable,
composed except load/error/media/slotchange, and
`isTrusted=false` — QuickJS has no trusted path, so neither
does this.

QuickJS departures mirrored exactly (differential-pinned):
detached-tree dispatch path still starts at the window
(document not in path); invoke snapshots per node, so a
listener removed mid-dispatch still runs and one added to
the same node does not (added to a not-yet-visited ancestor
does); `once` removal drops every once record for the
function, capture and bubble alike; an `on*` replace/remove
drops every record for the old function including
`addEventListener` registrations, and handler+listener
same-function registration dedups; radio-group activation
only unchecks already-wrapped group members.

Gaps / divergences (honest list):

- `Event.timeStamp` was `Date.now()` at stage B; stage D
  switched it to the performance clock (below).
- No shadow-DOM retargeting or composed-path truncation
  (stage J); without shadow trees `composed` does not change
  the path on either engine.
- `focusin`/`focusout` are not fired by `focus()`/`blur()`
  (QuickJS fires only plain blur/focus); `relatedTarget` on
  host-fired focus events is unset, as in QuickJS.
- Forms surface beyond `checked`/`focus`/`blur` (value,
  validity, submit, …) is stage G; `checked` setter uses
  JS truthiness where QuickJS's `bool::from_js` may differ
  for exotic values.
- Window/document listeners clear when the DomHost is
  swapped (new document); element listeners die with their
  wrappers. Production wiring (install tab host, fire shell
  input through `dispatch_host_event_at`) still owed, as in
  stage A; default engine does not flip.

### Stage C — DONE 2026-12-16 (local, unpushed)

CSSOM style + geometry + window metrics, differential-proven:
**29/29 new scripts** (`tok_realm::tests::dom_stage_c_differential`,
`DOM_STAGE_C_SCRIPTS`) on top of A 34/34 + B 37/37. The
differential `TestHost` now also carries scroll content
400×300 and a computed-style cache for `#app` on both engines
(fixed 100×50 geometry at 0,0; viewport defaults 1024×768,
DPR 1 match). New host ops 1045–1056 (below); js.tok
untouched. f64 values cross as JSON number strings (the i64
return cannot carry them); ops marked * are answered from
realm state (`TokDomState` viewport fields, pluto-css
property knowledge, `pluto_html::media_matches`) with no
`DomHost` installed.

| op | call | op | call |
|---|---|---|---|
| 1045 | style_text(a) S | 1051 | geometry(a) S JSON [x,y,w,h] |
| 1046 | set_style_text(a,b) 1/0 | 1052 | box_metrics(a) S JSON object |
| 1047 | known_property(b) 1/0 * | 1053 | set_scroll_offset(a,b=x,c=y) |
| 1048 | style_value_valid(b,c) 1/0 * | 1054 | request_viewport_scroll(b=x,c=y) |
| 1049 | computed_styles(a) S JSON pairs | 1055 | viewport_metrics S JSON * |
| 1050 | computed_style(a,b) S | 1056 | media_matches(b) 1/0 * |

Surface: `element.style` (cached Proxy over the host style
text, `install_style_helpers` shape: known camelCase/kebab
names + `cssFloat` route live, unknown names are expandos,
`has`/`deleteProperty` traps), `cssText` get/set verbatim,
`getPropertyValue`/`setProperty`/`removeProperty` with
QuickJS parsing quirks (split on `;`, first duplicate wins,
name lower-cased so `setProperty('backgroundColor', …)`
stores `backgroundcolor`, empty value removes, grammar-checked
invalid values silently ignored via
`pluto_css::grammar_checked_value`, no shorthand expansion);
`getComputedStyle(el[, pseudo])` snapshot object (kebab +
camelCase own properties from `DomHost::computed_styles`,
pseudo ignored, live `getPropertyValue` from
`computed_style`, non-Node argument throws the QuickJS
TypeError); geometry (`getBoundingClientRect` plain object,
`getClientRects` api178 list shape, offset/client/scroll
sizes rounded, `offsetParent`, fractional `scrollTop/Left`
with clamp + non-number ignored + `<html>`/`<body>` routing
to the viewport, element/window `scrollTo`/`scrollBy` (+
window `scroll`) with options-object parsing and the QuickJS
arg-count throw, `scrollIntoView` ancestor walk mirroring
dom.rs exactly); `DOMRect`/`DOMRectReadOnly` (api178 classes:
`Number(x) || 0`, min/max edges, `toJSON`, `fromRect`);
window metrics (`innerWidth/Height`, `outerWidth/Height`,
`devicePixelRatio`, `screenX/Y/Left/Top`, `scrollX/Y`,
`pageXOffset/YOffset`, `screen` viewport-sized + depth 24 +
api178 orientation, `visualViewport` + `VisualViewport`/
`ScreenOrientation` illegal constructors, resize/scroll
forwarding) from new `TokDomState` fields
(`viewport_width/height`, `device_pixel_ratio`, defaults
1024×768/1.0) with `TokJsRealm::set_viewport` /
`set_device_pixel_ratio` setters mirroring `TabJs`;
`matchMedia` evaluated fresh per call against
`pluto_html::media_matches` (the QuickJS evaluator).

QuickJS departures mirrored exactly (differential-pinned):
rect is a plain object (`instanceof DOMRect` false), computed
style is not a `CSSStyleDeclaration` (no `cssText`/
`setProperty`), matchMedia listeners/`onchange` never fire
(no resize path back into the realm on either engine),
`scrollTop = '12'` is ignored (only numbers coerce),
`scrollIntoView(false)`/bogus modes follow dom.rs parsing,
screen reports the window size not the display.

Tok-only spec surface QuickJS does not have yet (documented
divergence, pinned in `dom_stage_cd_tok_only`, not
differential): `style.length`/`item(i)`/index access/
`getPropertyPriority` (priority tracked JS-side +
`!important` suffix parsed; `cssText`/`getPropertyValue`
stay QuickJS-verbatim), `clientTop`/`clientLeft`,
`element.scroll()`, and the `CSSStyleDeclaration`
constructor (illegal-constructor shape; `el.style instanceof
CSSStyleDeclaration`).

### Stage D — DONE 2026-12-16 (local, unpushed)

Timers/rAF/idle + performance, differential-proven: **15/15
new async scripts** (`dom_stage_d_differential`; harness
drives QuickJS `TabJs::run_until_idle` on the wall clock with
small delays and tok-js on a virtual clock stepped deadline
to deadline — ordering log + console + error count compared,
absolute timestamps never) plus exact virtual-timestamp /
hidden-tab / no-host pins in `dom_stage_cd_tok_only`. New
host ops 1057–1061, all realm-state (no `DomHost` needed):
1057 performance_now S, 1058 timer_schedule(b=delay,
c=timeout|interval|idle) → id, 1059 timer_cancel,
1060 raf_register → id, 1061 raf_cancel. js.tok untouched.

Design: scheduling is host-owned in `TokLoopState`
(`src/tok_host.rs`), mirroring `event_loop::LoopState` —
shared timeout/interval id space (cross-cancel works),
idle callbacks ride the wheel as delay-0 timers re-tagged at
fire time, intervals re-arm before firing with nesting + 1,
HTML nesting clamp (≥ 4 ms past five levels, repeats count),
rAF only at a rendering opportunity (frame due at 16 ms
cadence + visible, shared frame timestamp), `performance.now()`
ms since loop creation quantized to 5 µs. Callbacks live in
prelude Maps (the QuickJS registry shape); `TokJsRealm`
pumps turns like `TabJs`: `run_turn` (one timer/idle task →
microtask checkpoint → rendering opportunity),
`run_until_idle` (wall-clock sleep to next deadline, 30 s
bound; virtual clock steps instead), `advance_time(ms)`
(virtual, deadline-stepping so `performance.now()` inside a
callback reads its deadline), `script_task_checkpoint`
(end-of-script-task checkpoint + frame, reproducing the
`TabJs::eval_script` turn boundary so sync/promise/
microtask/rAF/timeout ordering matches), `set_visible`,
`set_virtual_clock`, `reset_timers`, `script_errors`.
Throwing callbacks are recorded (`script_errors`, drained as
`("error", message)` console lines like `TabJs`) and never
stop the loop. Semantics mirror `tab.rs`
`install_globals_in`: function-only handlers (string handlers
throw TypeError), extra `setTimeout` arguments ignored,
callbacks `this === window` with no arguments (rAF timestamp,
idle deadline `{didTimeout: false, timeRemaining()}` capped
50 ms), delay coercion via `Number` (null/undefined/negative/
NaN/infinite → 0), clears accept null/unknown/string ids,
`queueMicrotask` via promise job with the QuickJS TypeError,
`garbageCollect` no-op. `Event.timeStamp` now reads the
performance clock, closing the stage B gap (differential-
pinned in stage C). `performance` subset: `now`,
`timeOrigin`, `toJSON`, `mark`/`measure`/`clearMarks`/
`clearMeasures`/`getEntries*` + `PerformanceEntry` (illegal
direct construction)/`PerformanceMark`/`PerformanceMeasure`
(performance.js semantics; no `new.target` in tok-js, so an
internal flag carries the illegal-constructor check).

Gaps / divergences (honest list, C + D):

- No `PerformanceObserver`, resource/navigation timing
  entries, or `reportError` yet (performance.js full timeline
  is a later family); `performance.getEntries()` therefore
  lacks the navigation entry QuickJS produces.
- matchMedia change events never fire (QuickJS parity, above);
  a resize path into the realm would light both up together.
- Timer error messages are the bare `e.message` (QuickJS
  carries its formatted stack in `script_errors`/console);
  `window.onerror` is not consulted by the tok pump yet
  (QuickJS `record_or_propagate` calls it and honours a
  `true` return).
- No navigation epoch: scheduled timers survive host swaps
  until `reset_timers`; production wiring must clear them at
  the navigation boundary (and install the tab `DomHost`,
  fill viewport/DPR/visibility, and drive `run_turn` from
  the tab loop — all still owed; default engine does not
  flip).
- `run_until_idle` with only hidden-tab rAF queued returns
  instead of sleeping to the 30 s timeout (QuickJS behaviour
  there is a hang-then-error; a visible frame is the host's
  next drive either way).
- Computed style is only as complete as the host's
  `computed_styles` cache (QuickJS parity); pseudo-element
  styles are ignored on both engines.
- AST pool: js.tok never rewinds `astN`, so node use was
  cumulative across host evals and the grown prelude plus the
  differential scripts exhausted `CAP_AST` in the full suite
  (`die("program too large (AST)")`). AST nodes are
  compile-time scratch (bytecode fids are what closures and
  pending coroutines retain), so Pluto's wrapper
  (`tok/tokjs.tok.in`, js.tok untouched) rewinds the pool and
  clears `astDone` at each host entry point. A single program
  or module graph over `CAP_AST` nodes still dies, as before.
  Counts after C + D: feature-off **418/0/2** (unchanged),
  feature-on **447/0/2** (444 + C differential + D
  differential + `dom_stage_cd_tok_only`).

### Stage E — DONE 2026-12-16 (local, unpushed)

fetch/XHR, differential-proven: **30/30 new async scripts**
(`dom_stage_e_differential`, `DOM_STAGE_E_SCRIPTS`) on top of
A–D. One deterministic mock `FetchBackend` (fixed routes:
text/JSON/404/redirect-landed/binary/echo/opaque/slow/
network-error/mid-error/CSP-blocked) serves BOTH engines —
the same trait object shape `TabJs::set_fetch_backend` and
`TokJsRealm::set_fetch_backend` take — and the stage-D async
harness compares ordering log + console + error count.
Counts: feature-off **418/0/2** (unchanged), feature-on
**450/0/2** (447 + E differential + F differential +
`dom_stage_ef_tok_only`). js.tok untouched.

Design: the tok-js path goes through the SAME backend and
gates as QuickJS, never a bypass. `fetch()`/XHR `send()` in
the prelude cross op 1062 with a JSON request; `src/tok_host.rs`
builds the identical `FetchRequest` (url/method/headers/body/
mode/credentials threaded verbatim — pinned by a backend-log
assert in `dom_stage_ef_tok_only`) and calls
`start_stream_fetch` on the installed `Arc<dyn FetchBackend>`.
In production that is the pluto-net backend, where CSP
`connect-src`, CORS preflight/opaque filtering, the blocker
and credentials rules are authoritative; the realm-side gate
is the same pass-through as `check_fetch_allowed` (its
`TODO(M10): CSP` is unchanged on both engines). Stream
events return over the backend's mpsc channel; the realm
pump delivers one per turn (`__plutoFetchEvent`, Networking
priority ahead of timers, microtask checkpoint after), so
fetch resolves at headers, chunks feed the body, done/error
finish it — the QuickJS loop shape. `run_until_idle` counts
in-flight fetches as work and blocks on the channel when
only network work remains (wall clock even on the virtual
timer clock). Bodies cross the ABI base64 (binary intact).
CSP-blocked differential: the mock fails `/csp-blocked` in
the backend as `FetchError::Network("blocked by Content
Security Policy")`, pinning the realm-visible shape
(`TypeError: network error: …`) on both engines; the exact
production string is pluto-net's, not the realm's.

Op table (from 1062; E ops are realm-state, events return
through the pump, not an op):

| op | call | op | call |
|---|---|---|---|
| 1062 | fetch_start(b=JSON request) → id\|0 | 1067 | history_info S JSON |
| 1063 | fetch_cancel(b=id) 1/0 | 1068 | history_push_replace(b=JSON) S |
| 1064 | storage_op(b=kind,c=JSON) S | 1069 | history_traversal(b=delta) |
| 1065 | cookie_get S | 1070 | resolve_url(b=input) S |
| 1066 | cookie_set(b=text) 1/0 | | |

Surface: `Headers` (get/has/set/append/delete, keys/values/
entries/forEach/iterator with QuickJS normalisation,
api178 `getSetCookie`), `Request` (url/method/headers/
signal, clone-without-body), `Response` (status/statusText
with QuickJS default fill/ok/type/url/redirected/headers,
text/json/blob/arrayBuffer, clone tee of a live body,
api178 `Response.json/redirect/error`), `fetch()` promise
(string/Request/`{url}` input, init method/headers/body/
mode/credentials/signal with QuickJS validation messages;
cache/redirect/etc. accepted, backend decides),
`AbortController`/`AbortSignal` (aborted, onabort, reason +
`abort/timeout/any` api178 shapes, throwIfAborted; abort
rejects pending fetches and errors live bodies with the
plain-Error `AbortError` shape QuickJS `make_dom_error`
produces), `XMLHttpRequest` (open/send/setRequestHeader
with forbidden-header filtering, readyState machine +
readystatechange/loadstart/progress/load/loadend/error/
abort/timeout in QuickJS order, responseText/response,
responseType `""`/`text`/`json`, status/statusText,
getResponseHeader(s) with Set-Cookie filtering,
withCredentials, timeout on the timer wheel, abort,
re-open terminates silently, user/password Basic auth).

QuickJS departures mirrored exactly (differential-pinned):
no `formData()`/`bodyUsed` on Response (repeated `text()`
reads the same buffer; clone is the tee), `blob()` is a
plain `{size,type}` object, XHR `responseType`
arraybuffer/blob/document throw TypeError at set time, no
XHR `upload` object, progress events are plain `Event`s
with `loaded`/`total`, synchronous XHR throws
`InvalidAccessError`, fetch of a relative URL keeps
`response.url` relative, a backend-followed redirect still
reports `redirected: false` (the backend does not surface
the final URL to either realm yet).

Gaps / divergences (honest list):

- tok-js has no `ArrayBuffer`/TypedArrays yet:
  `arrayBuffer()` resolves a `{byteLength}` object and body
  reader chunks are `{byteLength}` objects (QuickJS:
  real ArrayBuffer/Uint8Array). `Response.body` is a
  minimal reader stream (getReader/read/releaseLock/cancel/
  locked); there is no `ReadableStream` global until stage
  L, and no BYOB/pipe/tee methods.
- `AbortSignal` is an EventTarget here (`addEventListener`
  works, `AbortSignal.any` works); QuickJS's signal is not,
  so its api178 `any()` throws. Tok-only pinned.
- XHR `send(FormData/URLSearchParams)` throws the QuickJS
  body TypeError (those globals are stages G/L); string and
  null bodies match.
- Virtual-clock tests + a slow network route + a long XHR
  timeout can order differently than wall clock (the virtual
  clock jumps to the timeout deadline); production wall
  clock is correct, and the differential timeout script
  (10 ms vs 80 ms route) agrees on both.
- QuickJS-side quirk recorded, not mirrored: a `fetch()`
  that rejects synchronously (validation failure, already-
  aborted signal) also surfaces as an unhandled rejection
  on the QuickJS side even with a same-tick rejection
  handler (an internal promise in `bindings/fetch.rs` is
  left unhandled); tok-js reports nothing. The harness
  normalises exactly that shape. `AbortController()` is
  callable without `new` on QuickJS (rquickjs class shape)
  and mirrored; `Response`/`AbortSignal` do throw.
- Production wiring owed: install the tab fetch backend
  via `set_fetch_backend` and drive `run_turn` from the tab
  loop; until then fetch/XHR are proven against the mock
  only, and the default engine does not flip.

### Stage F — DONE 2026-12-16 (local, unpushed)

Storage/history/location completion, differential-proven:
**17/17 new scripts** (`dom_stage_f_differential`,
`DOM_STAGE_F_SCRIPTS`, same harness; a cookie-jar TestHost
wrapper serves both engines). Ops 1064–1070 above; js.tok
untouched.

Surface: `localStorage`/`sessionStorage` over the SAME
`StorageBackend` trait QuickJS uses (partitioned
(top-level site, origin), 5 MiB quota), keyed by the fetch
backend's document origin exactly like
`bindings::storage::storage_key` — no origin/opaque origin
is `SecurityError` for every op except `length` (reads 0);
quota is `QuotaExceededError` with the QuickJS message;
get/set/remove/clear/key/length with DOMString coercion and
insertion-order keys. `document.cookie` get/set through
`DomHost::document_cookie/set_document_cookie` (no host:
get `""`, set throws the QuickJS TypeError). `history`:
length/state (JSON state subset — undefined/function store
as null, fresh parse per read), pushState/replaceState
resolving against the effective base URL with same-origin
`SecurityError` shapes (code 18, exact messages), updating
the host document URL at once and recording on the host;
back/forward/go record traversal requests
(`take_history_traversals` + host forwarding);
`scrollRestoration` (api178 shape). Host firing:
`dispatch_popstate(state_json)` (sets `history.state`,
`PopStateEvent`), `dispatch_hashchange(old,new)`
(`HashChangeEvent`), `dispatch_storage_event(...)`
(cross-tab shape, `storageArea` identity). Location
completion: `ancestorOrigins` (api178 empty list shape);
assign/replace/reload/part setters were family 1.

QuickJS departures mirrored exactly: same-realm storage
writes fire NO `storage` event (cross-tab delivery is the
backend/shell pump), history state is JSON not structured
clone, `location.assign`/hash set do not change `href`
synchronously.

Tok-only spec surface QuickJS lacks (documented divergence,
pinned in `dom_stage_ef_tok_only`, not differential):
`Storage`/`History` constructors (illegal-constructor
shape; QuickJS has plain objects, no globals), named
storage property access via Proxy (`localStorage.theme`,
`in`, `delete`, `Object.keys`).

Gaps: tok-js's string builder caps at 2 MiB, so a single
storage value (or any string) over that dies in the engine
(`string builder overflow`, then a hang — an engine `die()`
path, not a JS exception); the quota differential reaches
the 5 MiB host quota with 64 KiB chunks instead. And
`Object.keys(localStorage)` mis-enumerated when the Proxy
descriptor trap re-entered the host mid-enumeration (a
tok-js bug; `Reflect.ownKeys` was correct) — the prelude
keeps a capped value mirror of its own writes so the
descriptor trap answers without a host call for those keys;
pre-populated backend keys still take the host path.

Production wiring owed: install the profile storage
backend (`set_storage_backend`), drain traversals into the
shell, fire popstate/hashchange/storage from shell commits
and the backend's `drain_storage_events`, reset
storage/history at the navigation boundary. Default engine
does not flip.

### Stage G — DONE 2026-12-16 (local, unpushed)

Forms/inputs, differential-proven: **26/26 sync scripts**
(`dom_stage_g_differential`, `DOM_STAGE_G_SCRIPTS`) + **3/3
async body scripts** (`dom_stage_g_body_differential`, XHR
`send(FormData/URLSearchParams)` on the stage-E harness) on
top of A–F. Counts: feature-off **418/0/2** (unchanged),
feature-on **454/0/2** (450 + G + G-body + H +
`dom_stage_gh_tok_only`). js.tok untouched. One generic op
from 1071: `1071 form_op(a, b=kind, c=arg) S JSON` (kinds:
value/defaultValue/setValue/isControl/selectedIndex/
setSelectedIndex/entries/reset/selection/setSelection/
customValidity/setCustomValidity/validity/firstInvalid/
requestSubmit/documentForms/labels/labelControl), dispatching
to the `DomHost` form methods; validity flags + messages are
computed host-side by `bindings::forms::validity_of` itself,
so both engines agree flag for flag. Prelude part 3 (below).

Surface mirrors QuickJS `bindings/forms.rs` exactly,
including where it lives: the form APIs are on
`Element.prototype` (a div reads `value`/`validity` null,
`options`/`elements` empty), per-tag prototypes are the
stage-A plain `HTML*Element` children. `value`/`defaultValue`
(dirty-value split through the host, option value = attribute
or collapsed text, select value selects/deselects),
`checked` (stage B) + `defaultChecked`, `selectedIndex`/
`selected`/`options` (live collection)/`selectedOptions`
(snapshot Array), `form` owner (incl. `form=` attribute),
`elements` live collection, `action` resolved getter,
`name`/`type`/`disabled` reflection (button type defaults
submit, select always `select-one`), `placeholder`/
`maxLength` getters, `selectionStart`/`End`/
`setSelectionRange`/`select`, constraint validation
(`validity` plain object, `validationMessage`, `willValidate`,
`setCustomValidity`, `checkValidity` fires nothing,
`reportValidity` fires cancelable non-bubbling `invalid`),
`submit` (no event, no validation, straight to
`request_form_submit`), `reset` (cancelable bubbling `reset`
event gates the host reset), `requestSubmit` (validation
first, cancelable bubbling `submit`, submitter owner check),
`document.forms` snapshot, `FormData` (`__entries` shape,
from-form successful-controls entry list, append/set/get/
getAll/has/delete/entries/keys/values + iterator),
`URLSearchParams` (string/array/record/copy init, raw-text
preservation until mutation, `set` removes-then-appends at
the end), and the api178.js `HTMLInputElement` extras that
actually install: `valueAsNumber`/`valueAsDate`/`stepUp`/
`stepDown` (fires input+change)/`files`, and reflection for
accept/alt/autocomplete/capture/dirname/form*/height/list/
max/min/minLength/multiple/pattern/readOnly/required/size/
src/step/width. The api178 `defGet` guard (`!(name in obj)`)
means its `type`/`maxLength`/`placeholder` reflection and the
form `action` setter never install over the inherited
Element accessors — `input.type` reads `"text"`,
`input.maxLength` 524288 when absent, `input.placeholder`
and `form.action` assignments are no-ops; mirrored and
differential-pinned, as is the api178 boolean-reflection bug
(`input.readOnly = false` writes `readonly="false"` and
reads back true).

Bodies: XHR `send(FormData/URLSearchParams)` URL-encodes the
`__entries` pairs with
`application/x-www-form-urlencoded;charset=UTF-8`, identical
to QuickJS `xhr.rs` (differential, incl. raw-text
URLSearchParams sent verbatim and the bad-body TypeError).
`fetch`/`Request` with those bodies now encode the same way
in tok-js — QuickJS fetch still stringifies the object
(`"[object Object]"`), a recorded divergence pinned tok-only;
multipart encoding is modelled on neither engine.

Tok-only spec surface QuickJS lacks (pinned in
`dom_stage_gh_tok_only`, not differential): `labels` (array
snapshot, host tree walk), label `htmlFor`/`control`, form
`length`/`method`/`enctype`/`noValidate`/`target`, select
`length`/`multiple`/`required`/`add`/`remove`/`item`/
`namedItem`, option `text`/`label`/`index`/`defaultSelected`,
textarea `readOnly`/`required`/`rows`/`cols`/`minLength`/
`textLength`, button `formAction`/`formEnctype`/`formMethod`/
`formTarget`/`formNoValidate`, `setRangeText`,
`FormData.forEach`, `URLSearchParams` `size`/`sort`.

Gaps / divergences (honest list):

- No `formdata` event (QuickJS has none either), no
  submit/reset button click activation (QuickJS pre-click
  activation is checkbox/radio only, stage B), no label
  click forwarding, no `selectionDirection`.
- Value setters fire no `input`/`change` (QuickJS parity);
  there is no user-edit simulation API in the QuickJS test
  host — host-fired input/change rides stage B's
  `dispatch_host_event_at`, and `insert_form_text` stays
  host-side. `stepUp`/`stepDown` are the JS path that fires
  input+change, as in api178.
- `checked`/boolean setters use JS truthiness where
  QuickJS `bool::from_js` may differ for exotic values
  (stage B note, unchanged).
- Production wiring owed: install the tab `DomHost` and
  drain `take_pending_form_submits` into navigation; proven
  against `TestHost` only, default engine does not flip.

### Stage H — DONE 2026-12-16 (local, unpushed)

Canvas 2d, differential-proven: **16/16 scripts**
(`dom_stage_h_differential`, `DOM_STAGE_H_SCRIPTS`) on top
of A–G; counts above. `TestHost` carries the real
pluto-paint `Canvas2d` for both engines, so pixels read
back through `getImageData`/`toDataURL` are the deterministic
observable (no recorded-op list needed). One generic op:
`1072 canvas_op(a, b=JSON {call,n,s,flag,src,w,h,dataB64})
S JSON {kind,value}` — one `DomHost::canvas_call` per op,
pixels base64, paint colour text formatted host-side (the
QuickJS getter formats alpha as f32; JS f64 cannot reproduce
it digit for digit and tok-js has no `Math.fround`).
js.tok untouched.

Surface mirrors the QuickJS canvas binding
(`bindings/dom.rs` + `DomHost::canvas_call`):
`HTMLCanvasElement` `width`/`height` (attribute reflection,
300×150 default, set resizes + resets state through the
host), `getContext('2d')` identity-cached per canvas (other
kinds null), `toDataURL` (tainted → `SecurityError`), and
`CanvasRenderingContext2D`: fillRect/clearRect/strokeRect,
beginPath/moveTo/lineTo/closePath/rect/arc/quadraticCurveTo/
bezierCurveTo/fill (evenodd)/stroke/clip, save/restore,
translate/scale/rotate/setTransform/resetTransform/
getTransform (plain `{a..f}`), fillStyle/strokeStyle (colour
string or gradient, unparseable leaves paint unchanged),
lineWidth/lineCap/lineJoin/font/textAlign/textBaseline,
createLinearGradient/createRadialGradient + `addColorStop`
(invalid colour `SyntaxError`), fillText/strokeText/
measureText (`{width}` only), drawImage (canvas source all
three arities, returns a bool — QuickJS departure;
img source only when the host has decoded pixels),
getImageData/putImageData (dirty rect ignored).

Tok-only spec surface QuickJS lacks (pinned tok-only):
`createImageData`, `ImageData` constructor (api178 shape),
`CanvasRenderingContext2D`/`CanvasGradient` illegal
constructors with real prototype chains, `ctx.canvas`, and
`globalAlpha` — stored and range-checked but **not applied**
host-side, because no `CanvasCall` carries it; painting
ignores it until the host enum grows a variant.

Gaps / divergences (honest list):

- tok-js has no TypedArrays yet: `ImageData.data` is a
  plain Array of clamped byte values (QuickJS: real
  `Uint8ClampedArray`). Index/length/iteration work;
  `instanceof Uint8ClampedArray`, `.buffer`, and
  write-clamping do not. `putImageData` clamps on the way
  in, so round-trips agree.
- No `globalCompositeOperation`/shadows/`setLineDash`/
  `arcTo`/`ellipse`/`isPointInPath` (QuickJS exposes none;
  differential-pinned absent), no `toBlob` (needs Blob,
  stage L; QuickJS has it via api178), `getContext('webgl')`
  returns null here (stage M; QuickJS creates a context).
- drawImage from `<img>` has no load-state in tok-js yet:
  size comes from width/height attributes and the host
  draws only with decoded pixels (QuickJS reads its image
  state); canvas-to-canvas is fully differential.
- Production wiring owed: install the tab `DomHost` (its
  canvas bitmaps feed the display list); proven against
  `TestHost` only, default engine does not flip.

### Stage I — DONE 2026-12-16 (local, unpushed)

Observers, differential-proven: **18/18 scripts**
(`dom_stage_i_differential`: 9 sync + 4 async + 5 host-step)
on top of A–H. Prelude part 4 (I/J), split the same way.
I/J/K tests live in `tests/dom_stage_ijk.rs`, their own
test process: tok-js pools are bump-allocated with no GC
(`CAP_FN` 4096 compiled functions and friends), one realm
per process, and the A–H suite already brings the shared
unit-test realm close to a pool cap — I/J/K in that process
traps the engine (`index out of bounds`) in a later test.
That cap is a real programme blocker for a long-lived
production realm too (prelude + many page scripts), owed
upstream in tok-js (GC or pool growth); not worked around
in js.tok here. Counts: feature-on **458/0/2** (454 unit +
4 integration), feature-off **418/0/2**.
New ops: `1073 observer_op(a, b=kind, c=JSON) S JSON` —
kinds `mutationObserve` / `mutationDisconnect` /
`mutationTake` / `mutationTakePending` / `slotchanges` /
`sizes` (geometry + content size + depth for resize/
intersection gathering). Mutation records come from the
same host queue QuickJS drains (`DomHost` mutation queue);
delivery is scheduled as a microtask on mutation
(`mutationMaybe` hooks at the part-1/3 mutation sites) and
also runs in the realm microtask checkpoint, slotchange
first, compound per observer, `this === window`, throwing
callbacks recorded and delivery continues — the QuickJS
checkpoint shape. `TokJsRealm::run_resize_observers()`
returns the same `ResizeStepOutcome` as `TabJs`;
`run_intersection_observers()` gathers from host geometry +
viewport metrics and queues the delivery task the next
`run_turn` runs (`deliver_pending_intersection_entries()`
runs it directly), mirroring the QuickJS gather/deliver
split. Op `1078` marks stage I/J active on first
observer/CE/shadow use so the checkpoint skips its
delivery eval (each host eval bump-allocates pool space)
on pages that never touch them; the CE sweep rides task
eval sources and the checkpoint entry, not separate evals. The host-step differential drives both engines'
steps twice (initial entry, then quiet) with TestHost
geometry fed to QuickJS as `ComputedIntersection`s.

Surface mirrors `bindings/observers.rs` +
`src/observers.rs`: MutationObserver (observe options
childList/subtree/attributes/attributeFilter/
attributeOldValue/characterData/characterDataOldValue,
disconnect, takeRecords; plain record objects with
type/target/addedNodes/removedNodes/previousSibling/
nextSibling/attributeName/attributeNamespace/oldValue),
ResizeObserver (box kinds, re-observe resets, initial +
change-only entries, shallowest-first batches, 5-round
loop error), IntersectionObserver (root/rootMargin
px/%/shorthand parsing + errors, threshold number/array
validation with real `RangeError`, sorted/deduped,
initial + threshold-crossing entries, takeRecords drops
pending on unobserve/disconnect). No
`MutationRecord`/`ResizeObserverEntry`/
`IntersectionObserverEntry` constructors (QuickJS has
none; entries are plain objects).

Gaps / divergences (honest list):

- Mutation delivery ordering inside promise jobs: QuickJS
  interleaves slotchange/mutation/one-job; tok-js drains
  jobs wholesale, so a mutation made inside a promise job
  delivers after already-queued jobs. Mutations made in
  script/timer/rAF tasks order identically (differential-
  proven). Closing this needs a one-job drain in js.tok.
- Intersection geometry is computed in the prelude from
  host geometry + viewport (QuickJS: layout worker
  `ComputedIntersection`); edge-touching and zero-area
  targets report ratio 0 / not intersecting on both.
  Production wiring owed: shell calls the resize/
  intersection steps from its rendering step.
- QuickJS `IntersectionObserver` plain call (no `new`)
  constructs (its sloppy global `this` passes the shim's
  instanceof check; spec: TypeError) — mirrored observably.
  Mutation/Resize plain calls throw on both.

### Stage J — DONE 2026-12-16 (local, unpushed)

Custom elements + shadow DOM, differential-proven:
**18/18 scripts** (`dom_stage_j_differential`: 16 sync +
2 async). New ops: `1074 shadow_host(a) -> handle`,
`1075 assigned_slot(a) -> handle`, `1076 is_shadow_root(a)
0/1`, `1077 shadow_op(a, b=kind, c=arg) S JSON` — kinds
`attach` / `shadowRoot` / `shadowMode` / `templateContent`
/ `assignedNodes`. The registry shim is adapted from
`bindings/custom_elements.rs`: define/get/getName/
whenDefined/upgrade, name validation (reserved names,
PCEN regex), duplicate name/ctor and `extends` errors,
`observedAttributes` read once at define, upgrade of
existing + shadow-tree elements, queued reactions flushed
at the end of the initiating operation, throwing
constructor/callback reported via `console.error` and the
operation continues, failed upgrade not retried, move
within the document fires disconnected then connected,
sweep (`__plutoCeSweep`, run by the realm around tasks)
reconciles host-side edits. Lifecycle hooks sit at the
part-1 mutation sites (append/insert/remove/replace/clone/
textContent/innerHTML/append/prepend/before/after/
replaceWith/set/remove/toggleAttribute/classList/dataset/
id/className/lang/hreflang/title reflection; part-3 form
reflection setters too) — the same sites QuickJS hooks.
Shadow: `attachShadow` open/closed + error shapes,
`shadowRoot`, `ShadowRoot` host/mode/innerHTML/
querySelector/getElementById, `template.content`, slot
`name`/`assignedNodes`/`assignedElements` (flatten only
boolean true), `assignedSlot`, `getRootNode({composed})`,
composed `isConnected`, slotchange at the microtask
checkpoint before mutation records, and the stage-B gap
closed: flattened-tree propagation (assigned node → slot →
shadow ancestors → host), non-composed truncation at the
shadow root, target retargeting per listener tree, full
`composedPath()`. `:host`/slotted styling has no
observable JS API in QuickJS; none invented.

Construction adaptation (the one real divergence): tok-js
has no `new.target` (SyntaxError, probed) and class
`super()` ignores the base constructor's return value
(probed), so the QuickJS pending-construction hand-back
cannot work. Instead the constructor's fresh `this`
becomes the wrapper (transplant: same handle, identity
cache repointed, listener/handler stores, classList/
dataset caches and expandos carried over). Observable
consequences: a reference taken **before** upgrade keeps
working as a node wrapper but is no longer `===` the
upgraded element (QuickJS keeps identity);
`createElement`/`cloneNode` return the post-upgrade
wrapper, and later queries return it too, so the stale
reference only exists where page code held one across
`define()`/`upgrade()`. Direct construction
(`new MyEl()`) finds the definition by prototype chain;
`new HTMLElement()` and undefined subclasses throw
`TypeError: Illegal constructor`, as QuickJS.

Gaps: `ShadowRoot.elementFromPoint` / `activeElement`
absent (QuickJS has both; host ABI has no hit-test/focus
retargeting op yet — `DomHost` has the methods, one more
`shadow_op` kind each when wanted). No
`insertAdjacentHTML`/`createElementNS` (pre-existing,
both stages). `document.doctype` and `Element.title`
reflection were missing entirely (expando/undefined);
added here, incidental to J/K scripts needing them.
Realm reset for tests/navigation:
`reset_observers_custom_elements_selection()`.

### Stage K — DONE 2026-12-16 (local, unpushed)

Range/selection, differential-proven: **16/16 scripts**
(`dom_stage_k_differential`) + tok-only pins
(`dom_stage_ijk_tok_only`). Prelude part 5; **no new op**
— boundaries are (handle, UTF-16 offset) pairs in JS over
the stage-A tree ops, mirroring `bindings/range.rs`
algorithms (compare/common-ancestor/clone/delete walks,
text split, partially-selected check). Surface mirrors
QuickJS: `document.createRange()`, illegal `Range`/
`Selection` constructors, constants on the constructor
only, setStart/setEnd crossing normalisation,
setStartBefore/After/setEndBefore/After, selectNode/
selectNodeContents, collapse (only boolean true = to
start), cloneRange, cloneContents/extractContents/
deleteContents (returns null, QuickJS departure mirrored),
insertNode (fragment children in order, text split),
surroundContents (`BadBoundaryPointsError`),
compareBoundaryPoints, commonAncestorContainer,
toString (document-walk text; a detached range reads
empty, QuickJS departure mirrored), getClientRects/
getBoundingClientRect (union of border boxes, geometry
op), boundary validation error shapes (stale/type/size,
offset coercion: only numbers, NaN→0, negatives wrap
mod 2³²). Selection singleton (`window.getSelection()` ===
`document.getSelection()`), anchor/focus (null node **and**
null offset when empty, QuickJS departure mirrored),
rangeCount/type/direction, addRange/removeRange (primary
promotion)/removeAllRanges, collapse/extend (empty extend
is a silent no-op)/selectAllChildren/setBaseAndExtent/
collapseToStart/End/deleteFromDocument/toString/
containsNode. Ranges are not live; stale boundaries throw
on touch, both engines. Host drag selection:
`TokJsRealm::set_selection_from_boundaries` /
`clear_selection`. Range surgery uses raw host ops (no
custom-element reactions, as QuickJS; mutation records
still queue and deliver).

Tok-only spec surface QuickJS lacks (pinned tok-only):
`Range.intersectsNode`/`comparePoint`/`isPointInRange`/
`createContextualFragment`, `selectionchange` (async,
coalesced, on document), `Selection.empty`/`setPosition`/
`modify` (character/word/line/document granularity over
text nodes; line = text-node boundary, no layout line
boxes at this layer), and TreeWalker/NodeIterator/
NodeFilter (`createTreeWalker`/`createNodeIterator`,
whatToShow bitmask, function or `acceptNode` filter with
accept/reject/skip). QuickJS has none of these (its
range.rs header comment notwithstanding).

Gaps: no `getComposedRanges` (shadow selection), range
rects are border-box unions not line boxes (same as
QuickJS), production wiring owed (tab host install,
drag-selection boundaries from the shell).


### Stage L — DONE 2026-12-16 (local, unpushed)

Blob/text-encoding/streams/websocket/eventsource +
URL/misc globals, differential-proven: **42/42 scripts**
(23 sync + 19 async, `tests/dom_stage_l.rs`, own process
for the pool caps) + tok-only pins
(`dom_stage_l_tok_only`). Feature-on **461/0/2**
(lib 454 + ijk 4 + stage L 3), feature-off **418/0/2**
(unchanged). Part 6 initially pushed the lib test
process over the cumulative tok-js pools (trap/hang in
later lib tests); constant getters are table-driven and
the nine typed-array kinds share one prototype to fit. One deterministic mock
`FetchBackend` (text + SSE routes) and one deterministic
mock `WebSocketBackend` serve both engines. Prelude part
6; new ops:

| Op | Shape | Purpose |
|---|---|---|
| 1079 | `url_op(b=kind, c=JSON) S JSON` | `parse`/`set` over the Rust `url` crate (the `bindings/dom.rs` URL algorithms) |
| 1080 | `text_decode_op(b=kind, c=JSON) S JSON` | encoding_rs decoders by id (labels, fatal, ignoreBOM, streaming state) |
| 1081 | `random_op(b=byteCount) S base64` | `/dev/urandom`, the `install_crypto` entropy source |
| 1082 | `ws_op(b=kind, c=JSON) S JSON` | `connect`/`send`/`close` over the SAME `WebSocketBackend` trait QuickJS drives; events queue and `TokJsRealm` delivers one per turn |
| 1083 | `misc_op(b=kind) S` | `cores` / `documentUrl` / `effectiveBaseUrl` |

Design: tok-js has no ArrayBuffer/TypedArrays in the
engine, so part 6 supplies the byte containers as prelude
objects over plain byte arrays — ArrayBuffer,
Int8/Uint8/Uint8Clamped/Int16/Uint16/Int32/Uint32/
Float32/Float64 views (Proxy index access, little-endian
decode/encode per access so views alias the buffer; a
64 KiB view must not mint per-index closures against the
pools), DataView. The record rides a hidden brand
property: tok-js Map/WeakMap lookups through a Proxy can
false-hit an earlier key (found via structuredClone of a
view; views are checked before the seen-Map there, and
`bufferBytesOf` is instanceof-guarded). Blob bytes live
in a WeakMap (the QuickJS registry-id shape); streams
are the api178 queue/pull shape with real backpressure
bookkeeping where the shim ignores strategy. WebSocket
rides the stage-E-style backend seam
(`TokJsRealm::set_websocket_backend` /
`clear_websocket_backend`; production pluto-net/broker
pump wiring owed, as fetch). EventSource rides the
stage-E fetch backend with the SSE parser in JS (the
`eventsource.rs` shape: retry/Last-Event-ID reconnect,
bad status/content-type error, named events).

Surface mirrors QuickJS: Blob ctor parts
(strings/Blob/ArrayBuffer/views; `endings:"native"` LF→
CRLF; MIME normalisation), size/type, slice,
text()/arrayBuffer()/bytes()/stream(); File
name/lastModified/webkitRelativePath; FileReader
readAsText/DataURL/ArrayBuffer/BinaryString with
loadstart/load/loadend/abort/busy shapes and constants;
URL.createObjectURL/revokeObjectURL (`blob:<origin>/<n>`);
TextEncoder encode/encodeInto (lone surrogates → U+FFFD),
TextDecoder all WHATWG labels via encoding_rs with
stream/fatal/ignoreBOM and the exact error shapes;
ReadableStream underlying source start/pull/cancel,
getReader read/releaseLock/cancel/closed, locked, tee,
pipeThrough, from/values/async iterator, BYOB rejection;
WritableStream sink write/close/abort, writer
ready/desiredSize/closed; TransformStream
transform/flush/terminate; Count/ByteLength queuing
strategies; TextEncoderStream/TextDecoderStream; illegal
controller constructors; fetch `Response.body` is now a
real ReadableStream of Uint8Array chunks (stage E gap
closed; `arrayBuffer()` returns a real ArrayBuffer,
`blob()` stays the plain `{size,type}` both engines
return); WebSocket ctor validation (scheme, duplicate
protocols), readyState, send string/ArrayBuffer/views,
close code/reason validation, onopen/onmessage/onerror/
onclose + addEventListener, binaryType, bufferedAmount,
protocol/extensions, plain-Event event shapes (binary +
blob binaryType yields plain `{size,type:""}`), error
then close 1006; EventSource ctor validation,
readyState, onopen/onmessage/onerror, named events,
origin/lastEventId, withCredentials, close, reconnect;
URL full parse fields, component setters, username/
password, searchParams stable identity + live sync both
ways, canParse/parse; atob/btoa forgiving-base64 shapes;
structuredClone (primitives, Date, RegExp, Array, Map,
Set, ArrayBuffer, views, Error, cycles; function/symbol,
transfer, DOM-node and Blob/URL DataCloneError shapes —
the probe claim it was absent in QuickJS was wrong);
crypto.getRandomValues (integer views, TypeMismatch/
QuotaExceeded shapes) + randomUUID (subtle is stage M);
navigator hardwareConcurrency/maxTouchPoints/cookieEnabled/
identity getters/vibrate/canShare/share/scheduling,
permissions.query + storage persist/persisted/estimate
(in-realm MemoryPermissionsBackend shape),
clipboard/mediaDevices/geolocation deferred stubs with
the exact messages, userActivation; document
hidden/visibilityState/fullscreenElement/fullscreenEnabled/
pictureInPicture*/hasFocus/characterSet/compatMode/
domain/designMode/scrollingElement/referrer,
exitFullscreen/exitPictureInPicture; window closed/
opener/frames/length/parent/top self-reference,
postMessage to self (targetOrigin gate, structuredClone
payload), print beforeprint/afterprint, status/
defaultStatus, outer/screen/scroll/bars,
isSecureContext/crossOriginIsolated/origin; canvas
toBlob over toDataURL.

Tok-only spec surface QuickJS lacks (pinned tok-only):
alert/confirm/prompt stubs (absent in QuickJS entirely),
WebSocket send(Blob), fetch/Request/Response Blob and
view bodies (QuickJS stringifies), URL.toJSON,
Blob parts stringifying non-buffer values (QuickJS
throws an rquickjs conversion TypeError), File
instanceof File (false in QuickJS), pipeTo from
`ReadableStream.from` (never settles in QuickJS api178),
queuing-strategy desiredSize/ready backpressure while a
write is pending (api178: desiredSize 1, ready always
resolved; the idle default agrees and is differential).

Gaps/divergences: no crypto.subtle / WebGL (stage M);
navigator sendBeacon/userAgentData/locks omitted (stage
M); typed arrays are prelude objects, not engine
intrinsics — no BigInt arrays, no detached-buffer
model, `Object.prototype.toString` beyond
Symbol.toStringTag does not see them; EventSource
decodes per chunk, so a multi-byte UTF-8 sequence split
across chunk boundaries mangles (QuickJS parses bytes);
postMessage delivers on a 0 ms timer, not a Networking
task (ordering vs fetch/WS events can differ);
document hidden/visibilityState are constants, not wired
to realm visibility; window closed/opener are defaults,
not live host reads; permissions origin reads the
document URL where QuickJS reads the fetch backend's
tracked origin, storage estimate is fixed `{0,0}`,
userActivation is static false/false; fetch of a
`blob:` URL does not read the object-URL mapping on
either engine. Production wiring owed: tab host install
(earlier stages) plus the WebSocket backend from
pluto-browser/broker, visibility/opener/closed/
permissions-origin wiring. The test262-style subset now
passes typed-array + structuredClone (43/48 tok,
46/48 QuickJS; corrected in the FINAL report below --
the 45/48 first written here was arithmetic drift).

### Stage M — DONE 2026-12-16 (local, unpushed)

Worker/service-worker/indexeddb/subtle/webgl/media/fonts/
permissions/api178 remainder, differential-proven:
**53/53 scripts** (20 sync + 33 async,
`tests/dom_stage_m.rs`, own process) + registered-media
comparison + tok-only pins. Feature-on **465/0/2**
(lib 452 + ijk 4 + stage L 3 + stage M 4 + probe_table 2),
feature-off **418/0/2** (unchanged). One deterministic
mock `FetchBackend` plus fresh `MemoryIdbBackend` /
`SwManager(MemorySwBackend)` per engine run serve both
engines through the same seams QuickJS uses
(`TabJs`/`TokJsRealm` setters). Prelude part 7 (core:
MessageEvent/ErrorEvent, element URL reflection, document
collections) plus lazy parts 8-12 (below); new ops:

| Op | Shape | Purpose |
|---|---|---|
| 1084 | `idb_op(b=kind, c=JSON) S JSON` | origin/load/begin/commit/abort over the SAME `IdbBackend` QuickJS drives (process-global or `set_idb_backend` override); origin is the fetch backend's document origin, opaque-filtered |
| 1085 | `subtle_op(b=reqJSON, c=JSON{dataB64,data2B64}) S JSON` | one request through `bindings::subtle::dispatch` (the identical RustCrypto operations + key store shape QuickJS calls) |
| 1086 | `media_op(a=handle, b=kind, c=JSON) S JSON` | state/setSrc/load/play/pause/seek/volume/muted/bool/preload/canPlayType over the same `MediaState`/`MediaSession` QuickJS drives; every answer carries the snapshot + drained event names |
| 1087 | `webgl_op(a=handle, b=op, c=JSON args) S JSON` | one `DomHost::webgl_call`; args tagged (`$bytes` base64 / `$handle` / numbers), returns tagged |
| 1088 | `sw_op(b=kind, c=JSON) S JSON` | register/update/unregister (helper threads), registration/controller/ready info, worker postMessage, and the full Cache Storage backend surface, over the SAME `SwManager` QuickJS drives; op/client events queue and `TokJsRealm` delivers one per turn |
| 1089 | `image_op(a=handle, b=kind, c=JSON) S JSON` | image state/setSrc (attribute + `request_image` unless lazy + reset, the `set_image_src` shape) |
| 1090 | `fonts_op S JSON` | `DomHost::fonts_state` as the FONTS_SHIM JSON; no host is settled-empty |
| 1091 | `worker_eval_op(b=kind, c=JSON) S JSON` | queue a dedicated-Worker script for realm eval (tok-js has no eval/Function); `TokJsRealm::run_turn` evals it wrapped in its shadowed-globals scope |

Design: the QuickJS `indexed_db.js` and `webgl.js` shims
run in the tok realm over the registry part 7 seeds
(`Symbol.for('pluto.registry')` `idbHost` over op 1084;
`createWebGlContext` dispatch over op 1087), so IDB/WebGL
semantics are the same text, not a reimplementation. Two
build.rs transforms to the IDB shim, both tok-js engine
gaps: `Object.is(` -> `__plutoObjectIs(` (no `Object.is`,
builtins immutable) and `.slice(0, limit)` -> a filter
(`slice(0, Infinity)` is empty in tok-js, breaking
`getAll`). Worker/SW realm execution is the honest deopt:
a tok-js realm cannot host a second realm in-process, so
a dedicated Worker's script runs in this realm wrapped in
shadowed globals (self/postMessage/addEventListener/
importScripts-throws/location/name; no isolation,
terminate stops delivery, bare `onmessage =` captured by
the wrapper) and SW workers run in the `SwManager`'s own
realm thread — the same manager QuickJS page code drives,
so registration/controller/cache behaviour is real, only
the SW script's engine is QuickJS's. Production wiring
owed: a tok worker process/realm for both.

Pool caps forced lazy install: parts 8 (webgl.js shim +
media/image/WebGL getContext, part 12), 9 (indexed_db.js
shim), 10 (api178 remainder) and 11 (subtle/fonts/worker/
MessageChannel/SW+caches/navigator remainder) install on
first keyword use — `TokJsRealm` word-boundary-scans each
script source before eval (`ensure_lazy_parts`) and the
wrapper evals the part once (`tokjs_install_lazy`). The
full stage-M surface installed eagerly overflowed the
process-cumulative bytecode/function pools
(`CAP_CODE`/`CAP_FN`, no GC) in the shared unit-test
realm (stage G died `program too large (bytecode)`, probe
table trapped); the probe/test262 lib tests also moved to
their own process (`tests/probe_table.rs`, the IJK
precedent). Divergence, documented: dynamic-name access
(`globalThis["index"+"edDB"]`, `getContext('webgl')`
without naming a `WebGL*` global, `document.fonts`
without the word fonts) before any naming script sees
the surface absent; the stash hand-off
(`__plutoStageM`, non-enumerable) also stays visible.
Owed upstream in tok-js: pool growth/GC, after which the
lazy split should collapse back to eager install.

Surface mirrors QuickJS, including its departures:
Worker ctor validation (type/name, same-origin, blob/data
URL shapes + exact messages), postMessage queue-before-
ready, terminate, error events (`Error: boom`, filename);
`navigator.serviceWorker` register/getRegistration(s)/
ready/controller/startMessages + plain-object
registration/worker/container shapes (constructor name
`Object`, own add/removeEventListener, illegal globals);
caches open/has/delete/keys/match + Cache
add/addAll/put/match/matchAll/delete/keys with the shim's
error shapes; IndexedDB open/upgrade/versionchange/
deleteDatabase/databases, stores/indexes/cursors/
keyRanges/autoIncrement, get/put/add/delete/clear/count/
getAll/getAllKeys, abort/complete/error; crypto.subtle
digest SHA-1/256/384/512, generate/import/export
AES-GCM/AES-CBC/HMAC/HKDF/PBKDF2 (raw + jwk),
encrypt/decrypt AES-GCM (12-byte iv, aad, tagLength) +
AES-CBC PKCS7, HMAC sign/verify, deriveBits/deriveKey
HKDF/PBKDF2, deterministic vectors differential — and
the same absences (RSA/ECDSA/ECDH/Ed25519/X25519,
wrap/unwrap `NotSupportedError`, AES-CTR/KW, SHA-3);
WebGL getContext('webgl'/'experimental-webgl') subset
the shim exposes (constants, shaders/programs/buffers/
attribs/uniforms, draw, clear, readPixels, getParameter,
extensions) over the TestHost paint backend;
HTMLMediaElement play/pause/load, src/currentSrc,
readyState/networkState/duration/currentTime/paused/
ended/seeking/volume/muted/loop/autoplay/controls/
defaultMuted/preload/error/buffered/textTracks,
canPlayType, videoWidth/Height/poster — unregistered
setters no-op, `playbackRate`/`seekable` absent, and
`play()` throws the same synchronous
`ReferenceError: NotSupportedError is not defined`
QuickJS's `reject_with` produces; Audio ctor;
HTMLImageElement src/loading/currentSrc/complete/
naturalWidth/Height/width/height/decode + reflection;
anchor/area/link/script/iframe/source/embed/track URL
reflection (other IDL props absent, as QuickJS);
document images/links/scripts/embeds/plugins/anchors/
applets/all collections; document.fonts FontFaceSet
(status/ready/check/load/add/delete/clear/has/size/
forEach/iterators, loading events) + FontFace;
permissions.query (unknown name throws synchronously,
status.name undefined — stage L shapes), geolocation/
mediaDevices/clipboard deferred stubs, sendBeacon,
userAgentData, locks (real in-realm), vibrate/share/
canShare, no getBattery/SharedWorker; api178 remainder
audit filled: Intl (en-US DateTime/NumberFormat real,
the rest shape-complete), DOMParser (detached element
tree)/XMLSerializer, DOMRect/Point/Matrix (+ReadOnly),
scheduler/TaskController, CSSStyleSheet +
styleSheets/adoptedStyleSheets/sheet, DataTransfer,
Option, CSSStyleValue, DocumentTimeline/KeyframeEffect,
illegal-ctor feature-detect surface, missing event
ctors, document URL/documentURI/defaultView/doctype/
timeline/getAnimations/importNode/adoptNode/execCommand/
queryCommand*, element reflection remainder
(title/dir/hidden/inert/popover/role/tabIndex/...),
checkVisibility, getClientRects, pointer capture,
requestFullscreen/PointerLock rejections, popover,
attachInternals, dialog/details, screen.orientation,
find/reportError/open/close/name.

Gaps/divergences: lazy-install dynamic-name access
(above); worker closure deopt (no isolation, page globals
visible, importScripts throws, structured-clone cycles
across postMessage are DataCloneError where QuickJS's
clone may differ); SW script engine is QuickJS's realm
thread, not tok; media user-activation is a fresh
inactive cell (autoplay policy shape only — recorded
gesture wiring owed), media/image load completion has no
host notification path yet (decode() stays pending
without a load event, both engines in TestHost); fonts
host state is read through op 1090 but load() fetches
url() sources through page fetch; DOMParser detached
tree is element-shaped, not a real second document;
Intl is en-US only. Production wiring owed: tab host
install (earlier stages) plus a tok worker process/realm,
media registration/delivery + activation cell from the
shell, image load notification, fonts host state.

## Build integration notes

- Prelude split (stage E/F, extended G/H, I/J/K, L, M):
  stages A–D + E/F as one program crossed tok-js's token
  cap (`CAP_TOK` 32768) and died in the lexer.
  `tok/dom_prelude.js` is split by build.rs at the
  `PRELUDE PART N` markers; the wrapper evals each part,
  rewinding the AST pool between them (part 2 = E/F,
  part 3 = G/H, part 4 = I/J, part 5 = K, part 6 = L,
  part 7 = M core). Shared closure helpers cross via a
  `__plutoPrelude` stash part 7 deletes before page
  scripts run. Stage M parts 8-12 (webgl.js shim,
  indexed_db.js shim, api178 remainder, subtle/fonts/
  worker/SW/navigator, media/image/WebGL) install lazily
  on first keyword use (`tokjs_install_lazy` +
  `TokJsRealm::ensure_lazy_parts`) because the
  process-cumulative bytecode/function pools overflowed
  with the full surface eager; see stage M. Later stages
  add further parts the same way rather than raising
  engine caps.
- tok-js quirk (probed stage K): a throw from a call in a
  `return` expression inside `try` is not caught
  (`try { return f(); } catch {}` propagates). Prelude
  `softHandle` assigns first, then returns. js.tok fix
  owed upstream; not worked around anywhere else.

- Pluto must build without Tok when the feature is off (Joel's box,
  CI). Feature on: build.rs needs `tokc` (self-hosted binary or
  tokc.py + python3) and a C compiler for the asm→object step —
  same shape as tok-js's own build.sh.
- One realm per renderer process means no instance struct needed
  in stage 1; if Pluto ever runs two realms in one process, tok-js
  global state becomes a context struct — a tok-js refactor to
  schedule before that day, not after.
- Nothing here is pushed without Erin's word; tok-js repo creation
  is Erin's (the GitHub App cannot create repos).

## FINAL: page proof + flip-readiness report (2026-12-16, local, unpushed)

Programme close-out. Default does NOT flip here; this is the
evidence table and the ranked list of what still stands
between here and a boring flip. js.tok untouched by this
stage (no tok-js differential rerun needed).

### Page proof: 13/13 pages identical

`tests/page_proof.rs` (own process, `tok-js` feature):
the same authored HTML pages run in QuickJS (`TabJs` +
`TestHost`, fresh tab per page) and tok-js (`TokJsRealm` +
identical `TestHost`, sequential in the one process realm
with the stage reset helpers between pages), identical
mock fetch backend (`/api/items` JSON, `/api/text`,
`/api/echo`, 404) and fresh `MemoryStorageBackend` per
run. Observable compared byte for byte after running the
loop to idle: `document.title`, console lines,
script-error count, and serialized DOM
(`document.documentElement.innerHTML`). `PAGE_PROOF_DUMP=1`
prints each observable; they are non-trivial (rendered
lists, ordering logs, pixel readbacks), not empty-agree.

| page | QuickJS | tok-js | identical |
|---|---|---|---|
| static | PASS | PASS | yes |
| dom-mutation | PASS | PASS | yes |
| event-delegation | PASS | PASS | yes |
| form-validation | PASS | PASS | yes |
| fetch-render | PASS | PASS | yes |
| storage | PASS | PASS | yes |
| canvas | PASS | PASS | yes |
| custom-element-shadow | PASS | PASS | yes |
| observers | PASS | PASS | yes |
| spa-router | PASS | PASS | yes |
| async-render | PASS | PASS | yes |
| cssom-timers | PASS | PASS | yes |
| module | PASS | PASS | yes |

Coverage notes: form page exercises `reportValidity`
firing `invalid` (capture listener), typeMismatch /
rangeOverflow, `requestSubmit` + `FormData`; storage page
uses a cookie-jar host wrapper (plain `TestHost` has no
jar, so `document.cookie` would read `""` on both and
prove nothing -- the stage-F `CookieHost` shape); canvas
page reads pixels back (`255,0,0,255,...`) and
`toDataURL` length; observers page is host-stepped
(resize + intersection gather/deliver twice, the stage-I
harness shape) and logs `mut:attributes mut:childList
resize:100x50 io:true:1` in that order on both; SPA page
is host-driven through traversal commit
(`dispatch_popstate`/`dispatch_hashchange`); async page
ordering `start sync-end micro promise raf fast slow
all:slow,fast fetch:...` agrees; module page is a real
`<script type="module">` with a static import, top-level
await, and a dynamic import through `ModuleSources` on
both engines.

Harness limits (honest): no saved page corpus exists in
the tree (only `fixtures/box-shadow-probe.html`), so the
pages are authored, not captured real sites. The document
is fully parsed before scripts run (scripts extracted in
document order and evaluated as tasks); every page puts
scripts at the end of `<body>`, so this matches parse-time
execution for these pages but does not prove
parser-inserted-script timing, `document.write`, or
subresource ordering. The tok-js side reuses one realm
across pages with manual resets and page-unique global
names -- the no-reset constraint below, worked around in
the harness exactly as the differential stages do.

### WPT: not run, and not cheaply runnable against tok-js

Evidence: there is no WPT checkout or subset file in the
tree (`~/workspace/wpt` and `~/workspace/pluto-archives`
absent; `WPT-RUNNER.md` documents cloning them), and the
runner (`crates/pluto-wpt`) drives the production headless
tab (`pluto-engine` `HeadlessTab`), which is QuickJS-only:
there are zero `TokJsRealm` references anywhere outside
`crates/pluto-js`, and `pluto-engine/src/js_host.rs`
constructs `TabJs` unconditionally. A WPT A/B therefore
needs the production wiring below first (engine selection
in the tab worker), then the clone + subset regeneration.
It is queued as flip work item 7, not skipped for
convenience: today it could only re-measure QuickJS.

### Perf: compute wins, startup loses

`tok_bench` rerun (release, best of 5, n=10M, results
verified equal): loop-sum 18.28 ms vs 419.34 (**22.93x**),
fib-iter 226.22 vs 404.17 (**1.79x**), poly 144.05 vs
316.80 (**2.20x**) -- consistent with the 2026-12-15
standings.

Prelude install cost (`examples/tok_install_cost.rs`,
release, fresh process per run, median of 7): tok-js realm
creation (engine init + eager prelude parts 1-7)
**110.6 ms** vs QuickJS `TabJs::new` (full bindings eager)
**29.9 ms**; first eval 0.049 ms vs 0.025 ms; steady
trivial eval 0.0100 ms vs 0.0024 ms. Lazy parts on first
naming script: part 9 (indexedDB) 13.5 ms, part 10
(api178 remainder) 9.5 ms, part 11 (worker/SW/subtle/
fonts/navigator) 13.7 ms, part 12 (webgl/media/image)
16.5 ms -- **53.3 ms** total, page-visible jank on first
use, for an all-in **163.8 ms vs 29.9 ms** if a page
touches everything. Arena estimate: 3.51 MB after eager
parts, 5.16 MB after all lazy parts. Today the 110 ms is
paid once per process because the realm cannot reset;
once reset exists (work item 2) it is per navigation
unless the prelude gets a snapshot/bytecode path, so
startup is a real flip criterion, not a one-off.

### Flip criteria

| criterion | standing | met? |
|---|---|---|
| DOM binding parity | 354 differential scripts A34 B37 C29 D15 E30 F17 G29 H16 I18 J18 K16 L42 M53, identical observables incl. QuickJS departures | **met** |
| Page proof | 13/13 authored pages identical (above) | **met** (authored, not real sites) |
| ES probe | tok 13/16 vs QuickJS 14/16; only `Array.fromAsync` behind, temporal + decorators fail on both | partial |
| Test262-style subset | tok **43/48** vs QuickJS 46/48 (measured this stage; stage-L text corrected). tok failures: logical-assign, class-private, tagged-template, string-normalize, weakref (weakref also fails QuickJS; structuredClone now passes tok via prelude, fails QuickJS) | partial |
| Engine gaps | private fields, logical assignment, tagged templates, labels, `eval`/`Function`, `String.prototype.normalize`, WeakRef, `Array.fromAsync` absent; Temporal + decorators absent on both; TypedArrays/structuredClone are prelude objects, not engine intrinsics. The first four are parse-level: one use kills the whole script | **unmet** |
| Compute perf | 1.79x-22.93x vs QuickJS (above) | **met** |
| Startup / install | 110.6 ms eager + 53.3 ms lazy vs 29.9 ms QuickJS; lazy keyword scan means dynamic-name access (`globalThis["index"+"edDB"]`) sees the surface absent | **unmet** |
| Pool caps | `CAP_FN` 4096 compiled functions, `CAP_CODE` 131072, cumulative bump allocation, no GC for compiled code; prelude + page scripts share the pools for the life of the process. Already forced lazy parts 8-12 and per-stage test processes; a long-lived realm on script-heavy pages traps (`index out of bounds` / `program too large`) instead of collecting | **unmet** |
| Arena caps | ~64 MiB pools (`CAP_OBJ` 32768, `CAP_STR` 65536, `CAP_BYTES` ~12.25 MiB, `CAP_TOK`/`CAP_AST` 32768 per program); 2 MiB string-builder overflow is an engine `die()` + hang, not a JS exception; memory limit is an estimate checked on VM ticks, and arena exhaustion still exits the process | **unmet** |
| Realm reset / multi-realm | one realm per process, enforced; drop/recreate reuses engine state, globals persist, evaluated modules dedup by URL across navigations. Timers/history/storage/CE/observers have manual reset helpers, but there is no navigation reset: a second document inherits the first document's globals and modules | **unmet** |
| Worker / service worker | dedicated Worker runs in-realm with shadowed globals (no isolation, `importScripts` throws); SW registration/cache behaviour is real but the SW script itself runs in the `SwManager`'s QuickJS realm thread | **unmet** (deopt) |
| Production wiring | none: zero `TokJsRealm` references outside `pluto-js`; `TabJs` hardcoded in `pluto-engine`. Owed: engine selection + deopt routing in the tab worker, tab `DomHost` install, fetch/storage/WebSocket/IDB/SW backends, shell event driving (input dispatch, popstate/hashchange/storage, resize/intersection steps, media registration + image-load + fonts state, visibility/viewport/DPR), navigation reset + drains (navigations, form submits, history traversals), module-graph prefetch wiring, bytecode-cache deopt, import-map scopes/prefix mappings | **unmet** |
| WPT / real-site proof | not run (above); no captured-page corpus | **unmet** |
| Gates | feature-off **418/0/2**; feature-on **466/0/2** (lib 452 + ijk 4 + stage L 3 + stage M 4 + probe_table 2 + page_proof 1). One feature-on lib run failed 451/1 on a pre-existing QuickJS-side float-timing flake (`record177_performance_timeline_mark_measure_observer`: duration `4.9999999999999964` vs `5` under parallel load; passes isolated 3/3 and on full rerun) | **met** |

### Ranked remaining work to flip

1. **Production wiring behind a flag** (engine selection
   in `pluto-engine`, tab `DomHost`, backends, shell
   driving, drains). Without it there is literally no
   code path to flip; with it, headless/WPT A/B becomes
   possible and every later item gets real-page evidence.
2. **Realm reset / context struct in tok-js.** Navigation
   semantics are correctness, not polish: globals and
   module dedup leaking across documents breaks the web
   platform model and any multi-document tab.
3. **Pool growth / GC for `CAP_FN`/`CAP_CODE`** (and the
   arena ceilings behind them). Removes the long-lived
   realm trap, lets lazy parts 8-12 collapse back to
   eager install, and with them the dynamic-name
   divergence and 53 ms of first-use jank.
4. **Parse-level engine gaps, or a deopt design that
   covers them**: private fields, logical assignment,
   tagged templates, labels, `eval`/`Function` (then
   normalize/WeakRef/fromAsync). Real sites use the first
   three routinely; today each is a whole-script death
   with no QuickJS fallback routing in production.
5. **Startup cost**: prelude snapshot / bytecode cache /
   faster install, targeting QuickJS's ~30 ms realm
   creation; matters per navigation once item 2 lands.
6. **Real worker/SW realms** (tok worker process/realm),
   replacing the shadowed-globals and QuickJS-thread
   deopts.
7. **WPT subset A/B + real-site smoke** through the
   headless tab on both engines; then the flip decision,
   with QuickJS retained as the deopt path.

### Verdict: not yet

The binding programme did its job: DOM surface parity is
differential-proven across 354 scripts and 13 whole
pages, and compute perf is 1.8x-23x QuickJS. But flipping
the default today is not a switch that exists -- there is
no production code path -- and wiring it naively would
ship three correctness cliffs: no realm reset across
navigations, cumulative pool ceilings that trap
long-lived script-heavy pages, and parse-level engine
gaps (private fields / logical assignment / tagged
templates) that kill whole scripts with no fallback.
Items 1-4 above are the flip; 5-7 make it boring.
QuickJS stays default, tok-js stays behind the
off-by-default `tok-js` feature, nothing pushed without
Erin's word.

## Production wiring (flip blocker 1) — landed locally 2026-12-16, unpushed

Erin approved after the DOM programme push. Local only, no
push, **default does not flip**: QuickJS stays default,
tok-js is explicit opt-in behind the off-by-default
`tok-js` cargo feature (forwarded `pluto-js` →
`pluto-engine` → `pluto-browser`/`pluto-wpt`).

### Selection + deopt

- `EmbedConfig.js_engine` (`pluto_embed::JsEngineKind`,
  default QuickJs) and/or `PLUTO_JS_ENGINE=tok-js`
  (shell → renderer child inherits env; headless/embed
  thread the config; WPT `--engine tok-js` + run_info
  attribution). Explicit config wins, env second, anything
  else QuickJS.
- `TabEngine` enum (`crates/pluto-js/src/tab_engine.rs`)
  over QuickJS `TabJs` and tok `TokTabJs`/`TokJsRealm`;
  the renderer drives the enum exactly as it drove
  `TabJs`. Feature absent or realm already claimed →
  logged QuickJS fallback, never a dead tab, never silent.
  Creation logs engine + time per tab.
- Production backends installed identically on both
  paths in `TabState::tab_js`: shared `BrowserDomHost`
  (tok via the Send host slot; `SharedHost` is tab-thread
  confined, safety argument at the `unsafe impl Send`),
  `PlutoFetchBackend` (CSP/CORS/blocker authoritative in
  pluto-net, no bypass), SW bypass backend + client +
  global `SwManager`/profile backend, global profile IDB,
  `PlutoWebSocketBackend`, profile storage + permissions.
  Known gap: prelude `navigator.permissions.query` is
  still the deterministic stage-M stub; the backend is
  held, query wiring owed.
- Shell driving: input dispatch (queued + sync
  preventDefault via new prelude `__plutoFireEventResult`),
  timers/rAF, navigation lifecycle, popstate/hashchange/
  storage, image/media/track delivery + tick, observer
  steps (tok gathers from DomHost geometry; renderer
  branches), visibility/viewport/DPR, tok
  location/history requests drained into the same staged
  shell handling as QuickJS host requests. Window
  `resize`/`scroll` events were never fired by the
  renderer on either engine — now fired on both
  (queued FIFO on tok to preserve input ordering).
- Navigation reset bounded: timers/observers/CE/
  selection/storage/history/DOM/media-image state reset,
  epoch bumped, page globals deleted against the prelude
  keep-set snapshot. Measured in production proof:
  configurable AND `var` globals both cleared (tok var
  globals are deletable). Still leaking (blocker 2):
  evaluated-module dedup by URL across navigations, any
  non-configurable globals a page defines, one realm per
  process (second tok tab falls back to QuickJS, logged).

### Proof

- `crates/pluto-engine/tests/tok_production.rs` (own
  process, feature on): real headless tab path, local
  server pages, QuickJS vs tok-js observables identical
  (title/log/serialized body): DOM mutation, storage,
  fetch JSON, rAF, timer, console, pointer click,
  resize event+innerWidth, navigation reset + storage
  persistence, module import. 1/1 passed.
- Live smoke (`examples/tok_live_smoke.rs`, separate
  process per engine): example.com and en.wikipedia.org
  Rust article commit with correct titles on BOTH
  engines. Honest gaps: tok `document.body.innerText`
  is undefined (prelude gap); QuickJS body-text eval on
  Wikipedia timed out busy.
- Startup in production path (debug build, tab creation
  log): QuickJS 41.8 ms, tok-js 176.0 ms. Release
  install-cost numbers above still govern the flip
  criterion; production wiring does not change them.
- WPT: `--engine` plumbing landed, but no checkout/subset
  in tree and the driver reuses one tab across files —
  with no tok realm reset a tok WPT run measures a
  leaking realm. Exact blocker documented in
  `RunConfig::js_engine`; no A/B claimed.
- Gates: pluto-js lib feature-off 417/1/2 and
  feature-on 451/1/2, the one failure both times the
  pre-existing `record177` float-timing flake (passes
  isolated; effective 418/0/2 and 452/0/2 as before);
  pluto-embed 14/0; pluto-engine/pluto-wpt/pluto-browser
  check clean feature-off, engine+wpt clean feature-on;
  headless record126 test passes; production proof 1/1.

### Re-ranked remaining work to flip

1. **Realm reset / context struct** (was 2): module
   dedup + multi-tab/multi-realm. Production wiring now
   exposes it directly: second tok tab deopts.
2. **Pool growth / GC** (was 3), unchanged.
3. **Parse-level engine gaps or deopt routing** (was 4),
   unchanged; production fallback today is whole-tab at
   creation, not per-script.
4. **Startup cost** (was 5): 176 ms debug / ~164 ms
   release all-in vs ~30-42 ms QuickJS.
5. **Real worker/SW realms** (was 6), permissions.query
   wiring, `innerText` prelude gap.
6. **WPT A/B + real-site corpus** (was 7): needs
   checkout + realm reset or process-per-file isolation.

Verdict unchanged: not yet. Blocker 1 is done; the flip
now waits on reset, pools, and parse gaps.

## Realm reset (flip blocker 1) — landed locally 2026-12-16, unpushed

Erin approved after production wiring. Local only, no push,
**default does not flip**.

### Design chosen, alternatives rejected with evidence

- **(c) verified first:** production tabs are renderer
  process-per-tab (shell re-executes `--renderer <fd>`), so
  simultaneous tok tabs in production never share a process
  and cannot cross-talk. Multi-realm only matters
  headless/in-process, where the honest bound stays: one
  live tok realm per process, second tab deopts to QuickJS
  logged (never silent). The real leak was navigation
  reset within one process.
- **(a) context-struct refactor rejected:** js.tok has
  1,066 top-level globals (346 alloc pools + 720 scalars)
  in one 27k-line file; threading a context through every
  function is a rewrite of the engine for a case
  process-per-tab already covers.
- **(b) arena snapshot/restore rejected:** scalars are not
  generically addressable from Tok, and pool contents are
  ~tens of MB to copy per navigation.
- **Chosen: reset-by-reinit.** `jsReset()` in js.tok
  rewinds every mutable scalar to its declared initial
  value (672 assignments generated from the declarations
  by `scripts/gen_js_reset.py`, `--check` guards drift;
  preserves host budgets, RNG state, CLI dump flag),
  clears the tables probed by key/pc/fid (intern/shape/
  builtin/Math hash tables, region free-list heads, IC +
  OSR state, JIT fid state, GC marks, AST marks), frees
  JIT native code via new host extern `tok_jit_free_all`
  (registry in Pluto `tok_host.rs` and CLI `jit_shim.c`,
  cap 32768 mappings), then re-runs `jsInit`. Pool
  contents are not scrubbed: counters/free lists/hash
  clearing make stale slots unreachable and every
  allocator constructor initialises reused slots
  (`newVal` bump path fixed to initialise num/obj).
  Task-boundary only: `jsReset` dies if called mid-eval.
  Host must not hold engine ids (object/string/symbol/
  module) across reset — ids rewind deterministically and
  would alias new-realm entities.
- Pluto side: wrapper export `tokjs_reset` (engine reset
  + install/lazy flags cleared + DOM prelude reinstall);
  `TokJsRealm::reset()` clears module-sync/script-error
  state and JS-visible host state
  (`tok_host::reset_realm_host_state`: timers/rAF/idle,
  performance origin, in-flight fetch cancelled at the
  backend with late events filtered by pending membership,
  WS/SW queues, text decoders, media/image, console,
  current script, document-scoped DOM state) while
  preserving backends, storage contents, viewport/DPR,
  window.name, visibility, virtual clock. `TokTabJs::
  navigate` uses real reset (keep-set global deletion
  removed; storage backend no longer replaced on
  navigate). Sequential realm creation in one process
  resets first, so headless tabs never inherit state.

### Proof

- tok-js host ABI test: 101 checks HOST ALL PASS, incl.
  pollute (non-configurable global, Object/Array prototype
  pollution, `Object.freeze(Object)`, Symbol.for, JIT-hot
  fn, module) → reset → fresh globals/prototypes/builtins,
  module re-evaluates, JIT recompiles, memory
  1,412,242 → 48,968 bytes, 100 resets with allocation +
  JIT each, no exhaustion. Differential vs Node 36/36.
- `TokJsRealm` test `reset_gives_fresh_realm_and_long_
  session`: A→reset→B fresh incl. non-configurable/proto,
  storage persists, prelude reinstalled (`__tokHost` not
  page-visible), module re-evaluates, JIT recompiles,
  100 navigations in 11.8 s debug (~118 ms/nav, prelude
  reinstall dominates — startup blocker interaction).
- Production headless proof extended, 1/1: QuickJS vs
  tok observables identical across A (now incl.
  non-configurable + prototype pollution) → B (both
  undefined, storage v1) → module page → module page
  again (side-effect counter runs1 → runs2 both engines:
  no dedup leak).
- Gates: pluto-js lib feature-on 453/0/2; feature-off
  417/1/2 (record177 flake, passes isolated; effective
  418/0/2); pluto-engine/browser/wpt check clean
  feature-on.

### Re-ranked remaining work to flip

1. **Pool growth / GC**: caps still bound one document's
   lifetime (32k live objects, 4096 fns, cumulative code);
   reset removes cross-navigation accumulation.
2. **Parse-level engine gaps or deopt routing**,
   unchanged.
3. **Startup cost**: prelude reinstall now also paid per
   navigation (~118 ms debug measured); snapshot work
   fixes both.
4. **Real worker/SW realms**, permissions.query wiring,
   `innerText` prelude gap.
5. **WPT A/B + real-site corpus**: realm reset unblocks
   one-tab driver reuse; needs checkout/subset.
6. **Simultaneous in-process multi-realm** (headless
   only): bounded deopt documented above; context struct
   only if headless multi-tab tok becomes a requirement.

Verdict unchanged: not yet. Navigation is fresh-realm;
the flip now waits on pools, parse gaps, and startup.

## Stage 2-4: pool caps / GC — landed locally 2026-12-16, unpushed

Default NOT flipped; QuickJS remains default, tok-js stays
feature-gated. Inventory that motivated it: arena 98.1%
committed (pools 62.79/64 MiB, headroom 1.21 MiB); host
callbacks were eval snippets burning +1 fn/+10 code/+38 bp/
+2 consts each (60 fps rAF exhausted CAP_FN 4096 in ~30-43 s;
`compileTopLevel` had no fn/code check at all); source was
copied permanently into the byte pool (prelude 609 KB of
767 KB bp, modules twice); shape exhaustion silently dropped
properties; intern-full could infinite-loop; JIT numeric
recursion segfaulted; GC ran only at cap and REACT/CORO died
without a GC attempt.

### A. Host callback ABI (by handle, no eval snippets)

Engine: `jsHostResolve(name)` captures a prelude entry
function into a GC-rooted, realm-scoped handle table (page
code overwriting the `__pluto*` global cannot hijack
dispatch); `jsHostPrepare/PushCallee/Push{Num,Bool,Null,
Undef,Str,Json}/Invoke/Finish` call it with typed args,
exception barrier, microtask drain, completion capture and
optional JSON-stringify of the completion. JSON args parse
in place over the host slice — payloads never enter the
byte pool. Wrapper: `tokjs_resolve` + staged
`tokjs_call_begin/arg/invoke` (Tok export ABI allows 6
argument registers), optional `__plutoCeSweep` first in the
same task. Pluto: every timer/idle/rAF/fetch/WS/SW/event/
storage/selection/observer/checkpoint/reset site in
`tok_realm.rs` converted; eval remains for scripts/modules/
worker source only. Handle cache clears on realm reset.

Proof (`host_callbacks_burn_no_pools_eager_prelude_and_
deopt`): ~10k interval ticks + ~10k rAF frames (160 s
virtual at 60 fps) after warm-up — fn 2287→2287, code
97213→97213, bp 104336→104336, consts 7525→7525. Zero burn.
Engine host test: 10k callbacks fn/code/consts delta 0, bp
delta 130176 bounded by the task-boundary GC threshold
(was +800000 and unbounded to cap).

### B. Safety fixes

- `compileTopLevel`/`compileFn`/`compileModule` fn+code cap
  checks; consts, tokens, AST, bytecode buffer, jump
  patches, scope/local/declared/free-name tables, closure
  captures (≤256), function nesting (≤255), module
  count/dependency pools: all structured parse errors
  (`SyntaxError: ... (tok-js pool cap)`), realm survives.
  Compiler state resets per compile entry so a discarded
  compile cannot leak into the next program.
- Shape exhaustion: clean `RangeError: too many distinct
  object shapes (tok-js pool cap)`, never silent property
  loss (verified: 16104 shapes then throw, no lost prop,
  realm alive). No dictionary fallback — shapes are the
  only property store; a clean error + deopt is the honest
  bound at CAP_SHAPE 16384.
- Intern table 32768→131072 entries (> CAP_STR 65536, so
  probing always terminates).
- JIT numeric self-recursion: frame-size-derived depth
  counter in the prologue (~3 MiB native-stack budget,
  clamped 1000..60000), bail → catchable
  `RangeError: Maximum call stack size exceeded`; tail
  calls do not increment. `fib(25)` still 75025.
- REACT/CORO: `gc()` before die; reactions are swept
  (mark + free-list rebuild), running reaction and
  suspended coroutines are GC roots.
- String-builder overflow: `RangeError: Invalid string
  length` at runtime, structured pool-cap parse error at
  compile time (4 KiB reserve kept for error construction).
- GC root audit found pre-existing gaps exposed by
  task-boundary GC: generator/async/error-subclass
  prototypes and the completion value were not roots
  (collecting `protoGen` made `__it.next` trap after one
  GC). All intrinsic proto/object globals + completion now
  rooted.

### C. Caps, funded by scratch shrink; eager prelude

Shrinks: bytecode staging buffers `CAP_CODE`→64k entries,
compiler tables 65536→32768, JIT depth/offset tables
`CAP_CODE`→4096 (indexing rebased to the JIT region), OSR
code mirror `CAP_CODE`→512. Raises: CODE 131072→229376,
FN 4096→8192, SHAPE 8192→16384, SYM 16384→32768,
CORO 1024→4096, MOD 256→1024, MODPOOL 2048→8192,
byte pool 12.25→12.5 MiB, intern 32768→131072,
tmpRoots 4096→8192 (bounded die), host roots 4096.
Arena: `arena_mark` 66,414,224, headroom 694,640 B
(≥512 KiB scratch rule kept; was 1.21 MiB before raises).

All DOM prelude parts now install eagerly (order 1-7, 9,
10, 11, 12, 8); the keyword-scan lazy install and its
dynamic-name divergence are gone (`ensure_lazy_parts` is a
no-op, `tokjs_install_lazy` a no-op export). Full prelude:
fn 2287/8192, code 97213/229376, bp 104336 (source no
longer copied — see D), shapes ~3869/16384. Cost: prelude
reinstall per navigation now pays all parts (debug reset
dominates the 100-navigation proof, ~190 ms/nav debug;
release/snapshot work remains the startup blocker).

### D. Source-slice lexing

Lexer reads the host source slice directly (`srcBuf`);
only interned strings/identifiers copy into the byte pool.
Module source interns once at define time and lexes in
place (double copy eliminated; one copy lives until realm
reset). JSON parsing likewise runs over a slice
(`jsonParseSlice` for host payloads). Numeric/BigInt
literals parse via the string builder, no permanent digit
copies. Prelude bp fell 767 KB→104 KB.

### E. GC policy

- Byte pool is now a size-class free-list allocator
  (16 B..16 MiB classes, splitting, `bpLive` accounting;
  `jsMemoryUsed` reports live bytes, not high-water).
  Dead flat strings return their blocks in the sweep.
  Interned strings own their blocks (no sharing with the
  source string — unsafe once blocks recycle).
- Task-boundary collection: bump allocations counted
  (values/objects/strings + bp bytes/16); at true task
  boundaries only (`jsInEval == 0`: eval/host-call/drain
  exit) a counter over 8192 triggers `gc()`. Bounds
  high-water growth between tasks (rAF string returns etc.)
  with the sweep amortised over ~8k allocations. Nested
  drains inside eval/module/classic-await never collect
  (unrooted Tok-local ids).
- Bench vs Node (this box, median wall): gc.js 446 ms vs
  Node 98 ms (4.56x wall; README before 404 ms/4.08x on a
  faster-Node run — no regression beyond box variance),
  arrays.js 323 ms vs 180 ms (1.79x; before 328/1.83x).
  Geomean wall 0.71x. Outputs match Node on all benches.
- Region fragmentation: size-class splitting + free lists
  already bound internal fragmentation to <2x per block;
  no compaction (ids/offsets are stable by design).

### F. Exhaustion behaviour

Compile-time caps (TOK/AST/FN/CODE/MOD/consts/compiler
tables) → structured parse error with the `(tok-js pool
cap)` marker; Pluto maps it to `JsError::Internal`
"… — deopt to QuickJS" so a valid-but-huge program deopts
instead of showing the page a SyntaxError. Realm survives
(proven in host test + realm test). Runtime clean errors:
shape cap and string-length cap → RangeError; JIT
recursion → RangeError.

Remaining runtime dies (documented, process exit):
live-set pool exhaustion after GC — objects 32768, values,
cells, envs, regions, string bytes 12.5 MiB, shapes'
transition table, symbols/coroutines/modules at their
caps; microtask queue overflow; handler-stack (4096) and
tmp-root (8192) overflow bounded dies; arena exhaustion
from scratch allocs beyond the 694 KiB headroom. The
256 MiB memory limit is still effectively unreachable
(pool caps total ~41 MB) — pool caps are the real bound.

### Proof

- tok-js differential vs Node: ALL PASS (36/36).
- tok-js host ABI: 130 checks HOST ALL PASS (callbacks,
  caps, shape/sb/JIT-recursion RangeErrors, bp churn
  20000×4 KiB through 12.5 MiB, promise/coroutine churn,
  arena headroom ≥512 KiB, reset stability).
- Pluto feature-on: pluto-js lib 454/0/2, integration
  14/0 (dom_stage_ijk 4, dom_stage_l 3, dom_stage_m 4,
  page_proof 1, probe_table 2); page proof 1/1;
  production headless proof (`tok_production`) 1/1.
- Pluto feature-off: pluto-js lib 418/0/2.
- 100 navigations with script+timer+rAF each: pools
  bounded vs first document, callbacks fire every nav.
- rAF long session: ~10k frames + ~10k interval ticks,
  zero pool burn (above).

### Re-ranked remaining work to flip

1. **Startup cost**: eager prelude reinstall per navigation
   (~190 ms debug); snapshot work fixes init + navigation.
2. **Parse-level engine gaps or deopt routing**, unchanged
   (pool-cap deopt now routes; syntax gaps still surface).
3. **Live-set caps**: 32k live objects is the next ceiling
   for heavy pages; raising needs arena funding or a
   context-struct refactor.
4. **Real worker/SW realms**, permissions.query,
   `innerText` gap.
5. **WPT A/B + real-site corpus.**
6. **Simultaneous in-process multi-realm** (headless only).

Verdict unchanged: not yet — but pool exhaustion is no
longer a per-callback or per-navigation death; it is a
bounded, documented live-set ceiling with clean errors
and a deopt signal at compile time.

## Startup snapshot (flip blocker 1) — landed locally 2026-12-16, unpushed

Design chosen: **(a) host-owned snapshot blob, generated
pool/scalar table, memcpy restore**. (b) COW arena pages
rejected: no page-protection hook in the Tok arena/host ABI
without runtime changes, and restore would still need
scalar/pointer fixups. (c) bytecode-cache prelude rejected:
still pays prelude execution + registration per realm;
snapshot restores executed state. Snapshot is created at
first install in-process and persisted to a profile file
for cross-process restore; no blob is shipped.

### Engine (tok-js)

- `scripts/gen_js_snapshot.py` classifies every top-level
  pool SLICE (copy `[0:count]`), FULL (sparse hash/free-list
  tables) or SKIP (scratch, GC marks, JIT feedback/native
  pointers, host source pointers); unclassified pools fail
  generation (drift guard, `--check`). Generated tables in
  js.tok: 134 pools, 667 int + 10 float scalars (reset list
  inverted; budgets/RNG/dump flag preserved across restore).
- `jsSnapshotSave/jsSnapshotRestore`: quiescent task
  boundary only (dies inside eval, like `jsReset`).
  Restore frees JIT native code (`tok_jit_free_all`),
  reads scalars then pools, then fixups: `srcBuf/jpBuf`
  re-alloc'd empty, JIT tick/depth reset, OSR/IC-feedback
  and GC marks cleared, `fJit*` zeroed (JIT recompiles
  lazily; IC slices copied are valid — shape ids restore
  verbatim). Short read returns -1; realm undefined,
  caller falls back to full reset.
- Host byte-stream externs `pluto_snap_clear/rewind/
  write/read`; CLI `jit_shim.c` growable buffer, Pluto
  Rust owns validation. Engine-only blob 3,089,930 B;
  with DOM prelude 8,127,830 B.

### Pluto host

- Blob header: magic `TOKJSNAP`, version 1, build hash
  (FNV-1a over js.tok + dom_prelude.js + wrapper template,
  emitted by build.rs as `TOKJS_BUILD_HASH`), payload
  length, word-wise checksum. Validation failures
  (magic/version/hash/length/checksum) log + fall back to
  full install + re-save; never a dead tab. Checksum is
  cached after first validation (in-process blob;
  re-checksumming 8 MB per navigation ate the win in
  debug: 40–110 ms → restore 2–3 ms).
- Reset = snapshot restore (`fresh_engine_realm`);
  host state (backends, storage, viewport, timers, fetch/
  WS/SW queues, media/image) reset separately, never in
  the blob. Host callback handles re-resolve after restore.
- Cross-process: `PLUTO_TOK_SNAPSHOT_FILE` (pluto-engine
  sets it to `<profile>/tok-snapshot.bin` when tok-js is
  selected; renderer children inherit). First realm in a
  process restores the file when it validates, else
  installs + saves (atomic tmp+rename). Per-tab renderer
  processes no longer each pay prelude install.
- Prelude audit: `navigator.userAgentData` was derived
  from the install-time UA — now a getter re-deriving on
  UA change (per-site overrides survive snapshot restore).

### Timing (tok_install_cost, fresh processes, box contended)

Before (eager reinstall): tok tab creation ~176–201 ms
debug / ~176 ms release median; ~190 ms/nav debug reset;
QuickJS tab creation ~33–42 ms debug / ~30 ms release.

After: navigation reset (mean of 20) **2.5–5.9 ms debug,
~4 ms release**; cross-process tab creation from snapshot
file **~57–59 ms debug** (file read + checksum dominate),
**~14.7 ms release** vs QuickJS ~30 ms release median —
beats QuickJS creation in release, the flip target.
First-ever install (no file) still pays ~200 ms debug /
~226 ms release once, then saves.

### Proof

- tok-js differential vs Node: ALL PASS (36/36).
- tok-js host ABI: **137 checks HOST ALL PASS** (snapshot
  save/restore, pollute→restore→fresh, JIT recompile,
  100 restores fresh).
- Pluto feature-on: pluto-js lib **455/0/2**, integration
  **14/0** (incl. page proof 1/1); production headless
  (`tok_production`) **1/1**.
- Pluto feature-off: pluto-js lib **418/0/2**.
- Snapshot corruption fallback test: corrupt blob →
  validation error → full reinstall fallback, fresh realm,
  re-saved blob validates, restore resumes.
- Pollute→reset→fresh (non-configurable globals, proto
  pollution) still holds via reset + snapshot tests.
- 100 navigations (reset + allocating/JIT script each,
  debug): **1.11 s** total, vs 11.8 s at realm-reset stage
  and ~190 ms/nav eager reinstall.
- `cargo check` pluto-engine/browser/wpt feature-on clean.

### Re-ranked remaining work to flip

1. **Parse-level engine gaps or deopt routing** (private
   fields, logical assignment, tagged templates, labels,
   eval; normalize/WeakRef/fromAsync) — syntax gaps still
   surface to the page.
2. **Live-set caps**: 32k live objects ceiling for heavy
   pages; arena funding or context-struct refactor.
3. **Real worker/SW realms**, permissions.query,
   `innerText` gap.
4. **WPT A/B + real-site corpus.**
5. **Simultaneous in-process multi-realm** (headless only).
6. Snapshot file is x86-64-Linux/build-hash pinned by
   design; other targets reinstall (feature already
   x86-64-Linux only).

Verdict unchanged: not yet — startup is no longer the
blocker; parse gaps/deopt routing are next. Default stays
QuickJS; tok-js opt-in only.

## Deopt routing — landed locally 2026-12-16, unpushed

Whole-tab deopt: when a page classic script or entry module
cannot run on tok-js for a parse-level reason, the tab swaps
to QuickJS for the rest of the document and re-runs that
script/module verbatim there. The next navigation (or realm
recreate) retries tok-js. Default stays QuickJS; this only
affects tok-js-selected tabs. (Parse-gap closure itself is
tracked separately; deopt is the safety net under whatever
gaps remain.)

### Classification (`JsError::Deopt`)

tok-js `STATUS_PARSE` is atomic — the script/module graph
did not execute — so a verbatim re-run on QuickJS is safe.
At the eval entry points that own page source (classic
eval, classic-await, module eval/start), `TokJsRealm`
classifies a parse failure:

- **Pool cap** (`(tok-js pool cap)` in the message): deopt
  outright, no oracle — compile-time pool exhaustion is a
  tok-js limit by construction.
- **Other parse failure**: QuickJS compile-oracle. A fresh
  scratch `TabRealm` compile-checks the same source
  (`compile_script` compile-only; `compile_module` declares
  without evaluating/resolving imports, so a missing
  dependency cannot mask an entry gap, and a dependency gap
  still deopts via the entry accepting). QuickJS accepts →
  `Deopt`; QuickJS also rejects → genuine syntax error,
  `Exception`, tab stays on tok-js and the page sees its
  SyntaxError. Syntax QuickJS also lacks (decorators etc.)
  correctly stays a page SyntaxError. Oracle creation
  failure stays on tok-js (no swap on a guess); oracle
  budget/memory failure deopts (let the real QuickJS tab
  try with its own budgets).
- **Never deopt**: host expression reads
  (`eval_value`/`eval_to_string`), host callbacks, drains,
  and module *poll* — a parse failure there (page `eval()`,
  a dynamic `import()` of an unparseable module after the
  entry already ran) cannot re-run verbatim, so it records
  as the page's SyntaxError and the tab stays on tok-js.
  This is a documented bound: dynamic-import parse gaps do
  not deopt. Bytecode compile/eval on tok-js returns
  `Deopt` ("unsupported") at the `JsEngine` trait level; no
  tab path calls it.

### Swap semantics (`TabEngine`)

`TabEngine` is now a struct: live engine + preferred kind +
realm config + install record (backends recorded as cloned
`Arc`s on the setters). On `Deopt` from `eval_script` /
`start_module_async`:

1. Create the QuickJS tab first. If that fails, stay on
   tok-js, record the failure in `script_errors`, do not
   run the script — never a dead tab.
2. Drain queued dispatches into tok (its listeners are
   about to die; module starts do not drain first, so this
   is where a queued `resize`/`load` still lands).
3. Capture and carry over: shared `DomHost` (same document;
   `window.name` written back from tok family-1 state to
   the host), installed fetch/WebSocket/storage/IDB/
   permissions/SW-bypass backends, SW client id (tok client
   unregisters, QuickJS re-registers the same id),
   viewport/DPR/visibility, history length/index/state,
   `document.currentScript`, the **same** `ModuleSources`
   handle (the load task keeps filling the graph the tok
   realm was syncing from), user activation, and buffered
   console lines / script errors / location navigations /
   history traversals (seeded into the QuickJS tab /
   returned by the next `take_tok_*` drain, exactly once).
4. Teardown tok host state (`clear_sw_client` +
   `reset_realm_host_state`), drop the tok tab — dropping
   `TokJsRealm` releases the process realm claim.
5. Re-run the failing script/module verbatim on QuickJS;
   stay QuickJS for the rest of the document
   (`kind()` QuickJS, `preferred_kind()` TokJs,
   `deopt_count()` increments; swap is logged).

Navigation/recreate with tok preferred and QuickJS live
retries tok: fresh tok tab created first, host taken from
the QuickJS tab (`take_dom_host`, `Send` installs only —
production installs via `set_dom_host_send`), installs
re-applied, `window.name` synced host→tok, sticky
activation carried (transient cleared), history mirror
reset (shell restores entry state/length after navigate,
as for QuickJS), fresh module graph (renderer re-grabs
`module_sources()` after navigate, as for QuickJS). Any
failure — realm claimed, non-`Send` host, host still shared
outside the tab — stays on QuickJS with a fresh realm,
logged. A tok-live tab navigates in place as before.

### Heap-loss bound (honest)

The JS heap does not carry: globals (incl. `var`/function
leaks), event listeners, timers/rAF/idle callbacks, pending
modules and fetches (in-flight tok fetches are cancelled at
teardown), the evaluated-module registry (dependencies
re-evaluate on QuickJS), workers, and JS-side caches die
with the tok realm. DOM mutations, storage contents (via
the installed backend — production installs the profile
backend; the engine-local in-memory defaults do not
carry), history, and the carry-over list above survive.
The swap is therefore fully correct when the gap is in the
first/early script — the common case for a parse gap in a
bundle — and lossy-but-alive later: the page keeps its DOM
and storage and the failing script runs, but earlier
scripts' JS state is gone. `window.name` set on tok only
reaches the shell at swap/navigation sync points (the tok
setter writes family-1 state, not the host pending slot).

### Proof

- `crates/pluto-js/tests/tok_deopt.rs` (own process,
  feature-on): tok tab → early script (DOM/storage/
  `window.name`/history/console/buffered navigation) →
  genuine `var x =;` stays tok, recorded → pool-cap
  `eval_value`/`eval_to_string` do not deopt → pool-cap
  script (`"1;".repeat(40_000)` + marker) flips kind to
  QuickJS, marker observable, earlier DOM/storage/session
  intact, earlier global gone, history/name/viewport/DPR
  equal pre-swap, buffered console/errors/navigation
  delivered once → subsequent script runs → navigate →
  tok again → genuine module syntax stays tok → pool-cap
  entry module with a graph dependency swaps, queued
  resize drains into tok first, module evaluates on
  QuickJS against the adopted graph → navigate → tok.
- `tok_production` extended: pool-cap page (early script +
  40k-statement script) observable identical QuickJS vs
  tok-selected, post-deopt navigation clean.
- Gate counts are reported with the stack; feature-off
  behaviour is unchanged (QuickJS only, preference
  remembered but no tok code compiled in).

### Remaining deopt-adjacent gaps

- Dynamic-`import()` parse gaps after the entry ran do not
  deopt (above).
- Classic-await classification uses the classic-script
  oracle, so a hypothetical top-level-await-only grammar
  gap would read as genuine; tok-js implements TLA today.
- Heap loss on late deopt (above); no heap serialization
  is planned — closing parse gaps shrinks the trigger set.
- One tok realm per process still: a second tok-preferring
  tab falls back to QuickJS and retries each navigation.

## Parse gaps — landed locally 2026-12-16, unpushed

Engine-side closure of the parse-level gap list, in
`~/workspace/tok-js/js.tok` (33,173 lines). Default stays
QuickJS; deopt routing above is the safety net under what
remains.

Landed, differential-proven vs Node (`tests/26-parse-gaps.js`,
suite now 37/37 incl. modules; host ABI 137/137):

- **Class private fields/methods/accessors** (`#x`, `#m()`,
  `get/set #x`, static private, `#x in obj`, brand checks),
  plus the public instance/static fields and static blocks
  real pages use alongside them. Private state is a hidden
  WeakMap per declaration; undeclared private names are a
  parse error; foreign/cross-class access is a TypeError.
- **Logical assignment** `&&=`/`||=`/`??=` for ident, member,
  computed and private targets, target evaluated once, RHS
  short-circuited.
- **Tagged templates**: frozen cooked/raw strings arrays
  (content-cached, so a site keeps identity across calls;
  distinct sites with identical content share — documented
  divergence), invalid escapes yield `undefined` cooked with
  raw preserved, `String.raw`, member-tag receiver.
- **Labels** with `break`/`continue label`, nested labels,
  labeled blocks/switch; duplicate/undefined labels and
  `continue` to a non-loop are parse errors.
- **Direct/indirect `eval` + `Function`**: direct eval sees
  caller locals/upvalues/module imports/`this`/`arguments`
  and private names (descriptor at the call site, op 118);
  indirect eval is global-scope; `"use strict"` directives
  honoured in scripts, functions and eval; parse failures
  inside eval are catchable SyntaxErrors, never process
  exits. Bounds: sloppy direct-eval `var`/function
  declarations leak to the global object instead of the
  caller's variable environment; `await`/`yield`/`super`/
  `new.target` in eval are clean SyntaxErrors.
- **`String.prototype.normalize`**: Unicode 17.0.0 tables
  (canonical/compatibility decomposition, combining class,
  composition; Hangul algorithmic). Full code-point sweep
  in all four forms identical to Node 24.
- **WeakRef / FinalizationRegistry**: spec-shaped
  bookkeeping and validation; targets stored strongly (like
  WeakMap entries), so `deref()` never returns `undefined`
  from collection and cleanup callbacks never fire.
- **`Array.fromAsync`**: async-iterator, sync-iterator and
  array-like sources, awaited mapFn, rejection on invalid
  input.
- **TDZ**: `let`/`const`/class bindings throw ReferenceError
  before initialization (load, store, `++`/`--`, `typeof`,
  destructuring defaults, switch/catch/for bindings). The
  message does not name the binding.
- **Parity rows**: Temporal is `undefined` and decorators
  are a clean SyntaxError, matching QuickJS, so Pluto stays
  on tok-js. Sloppy `with` is a clean SyntaxError, so the
  oracle deopts that script to QuickJS.

Standings after this stage: Pluto probe tok-js **14/16** vs
QuickJS 14/16 (only Temporal + decorators fail, both
engines); curated Test262-style subset tok-js **48/48** vs
QuickJS 46/48 (QuickJS fails weakref + structuredClone).
Gates: pluto-js feature-on 455 lib + 15 integration
(4+3+4+1+2+1), 0 failed, 2 ignored; feature-off 418/0/2;
`tok_production` 1/1; `page_proof` 1/1. Arena scratch
headroom after the new pools: 528,384 B (host ABI asserts
>= 512 KiB). Reset/snapshot generators regenerated
(718 reset assignments; snapshot 134 pools, 705 int + 11
float scalars; new parse/normalize pools classified SKIP).

### Re-ranked remaining work to flip

1. **Live-set caps**: 32k live objects ceiling for heavy
   pages; arena funding or context-struct refactor.
2. **Real worker/SW realms**, permissions.query,
   `innerText` gap.
3. **WPT A/B + real-site corpus.**
4. **Simultaneous in-process multi-realm** (headless only).
5. Snapshot file is x86-64-Linux/build-hash pinned by
   design; other targets reinstall (feature already
   x86-64-Linux only).

Verdict unchanged: not yet — parse gaps and deopt routing
are done; live-set caps are next. Default stays QuickJS;
tok-js opt-in only. Push order when Erin says so: tok-js
first, then Pluto (the whole wiring/reset/pools/snapshot/
parse/deopt stack).

## Live-set caps — landed locally 2026-12-16, unpushed

Arena funding via a new Tok compiler flag: `tokc --arena-mib N`
(default 64, both compilers, bootstrap fixpoint preserved;
tok-lang gates run_tests 345/0, selfhost 106/0, differential
281/0). Pluto `build.rs` and tok-js `build.sh` pass
`--arena-mib 256` — the host sets the budget; a default-arena
build traps at global init, honestly. Pools ~247 MiB, arena
scratch headroom ~9 MiB (host ABI asserts >= 8 MiB).

Caps raised: objects 32k -> 262144, values 262k -> 1.31M,
prop/element slots 262k -> 2M each, packed doubles 512k ->
4M, strings 65k -> 262144 (symbol-key base moved to CAP_STR;
intern table 524288 keeps load <= 50%), string bytes
12.5 -> 24 MiB, cells/envs/env-cells x8, shapes 16k -> 65536
(transition hash 131072), symbols 65536, coroutines 16384,
reactions 131072, functions 16384, bytecode 229376 -> 393216,
tokens/AST per program 32k -> 131072, consts 262144.
Region allocators reserve dummy tails (256k entries; bp
4 MiB) and pressure-GC triggers use the usable limit.

Exhaustion is structured everywhere: allocators GC under
pressure, then throw a reserved RangeError
`out of memory (tok-js pool cap)` and return dummy ids /
reserved tail regions — no `die()`/exit on any live-set pool
(objects/values/cells/envs/strings/bytes/props/elements/
doubles/symbols/reactions/coroutines/microtask queue).
Page-caught OOM recovers after freeing; uncaught OOM at a
page entry point deopts the whole tab to QuickJS (same
marker routing as compile-time caps). Allocating inside a
catch block while pools are still full re-throws OOM.
Periodic GC on alloc volume at VM ticks (64k) bounds churn
sweep growth under the bigger pools.

Map/Set lookup is now an open-addressing hash index
(epoch-invalidated, lazily rebuilt per map, compact
invalidates + reinserts; linear fallback only if the table
is completely full): 50k-entry Map set loop 68 s -> ~0.15 s.
Heavy shapes proven identical to Node/QuickJS: 100k objects
with strings, 50k Map + 50k Set, 1M packed doubles, 200k
general elements, 10k-deep linked list
(`tests/27-live-set.js`, Pluto `live_set_heavy_and_oom_deopt`).

Proof: tok-js differential vs Node **38/38**; host ABI
**142 checks HOST ALL PASS** (heavy, catchable OOM, oomFlag,
recovery, arena headroom, snapshot/reset stability);
generators `--check` clean (731 reset assignments, snapshot
134 pools, 718 int + 11 float scalars). Pluto feature-on
pluto-js lib **456/0/2** (one dom_stage_h flake under
parallel load, passes isolated 16/16), integration 15/15
incl. deopt (trigger scaled to 80k statements), production
headless 1/1, page proof 1/1; feature-off lib **418/0/2**.
Bench (box contended, medians): gc wall 671 ms vs Node
107 ms, arrays 353 vs 175 ms, geomean wall 0.76x — no
regression claimed beyond contention; Map/Set is the
structural win.

### Re-ranked remaining work to flip

1. **Real worker/SW realms**, permissions.query,
   `innerText` gap.
2. **WPT A/B + real-site corpus.**
3. **Simultaneous in-process multi-realm** (headless only).
4. Snapshot file is x86-64-Linux/build-hash pinned by
   design; other targets reinstall (feature already
   x86-64-Linux only).
5. Live-set ceiling is now 262k objects / 24 MiB string
   bytes with clean OOM + deopt, not a process exit;
   raising further is an arena-budget call for Erin
   (`--arena-mib` is host-set).

Verdict unchanged: not yet — live-set caps are done;
worker/SW realms are next. Default stays QuickJS; tok-js
opt-in only. Push order when Erin says so: tok-lang
(`--arena-mib`) first, then tok-js, then Pluto.

## Worker + service-worker child-process realms — landed locally 2026-12-16, unpushed

Real dedicated-worker and service-worker realms for tok-js
tabs. tok-js is one realm per process, so each worker is a
child process of the host binary re-executed with
`--tok-worker [fd]`, speaking length-prefixed JSON frames
(u32 LE length, 64 MiB cap) over stdin/stdout (direct
spawn) or a socketpair fd (helper spawn). Default stays
QuickJS; QuickJS worker/SW paths are behaviour-identical
(one deadlock found and fixed in the handle refactor:
respawn under the manager lock must not re-lock it for the
engine — `record166_registration_persists_and_respawns`
pins it).

### Spawn seam + production helper (seccomp)

The production renderer is seccomp-sandboxed
(execve/fork/vfork are KILL_PROCESS), so it cannot spawn
worker children. Spawn therefore sits behind an
installable seam (`tok_worker::WorkerSpawner`):

- **Direct** (default, headless/tests/in-process):
  `PLUTO_TOK_WORKER_EXE` else `current_exe`, `--tok-worker`
  over pipes, terminate = kill + reap.
- **Helper** (production): the shell side
  (`RendererProcess::spawn_with_engine`, tok-js tabs only)
  spawns a per-tab helper — same binary
  `--tok-worker-helper <fd>` over a socketpair — and the
  renderer inherits the other end as
  `--tok-worker-helper-fd <fd>` before the sandbox (a
  socket fd survives the FD-close layer). The renderer
  asks the helper to spawn; the helper creates a
  socketpair, spawns `--tok-worker <fd>`, and passes the
  renderer end back via SCM_RIGHTS. Terminate is a helper
  request (helper kills + reaps); helper EOF kills all
  its workers; `RendererProcess` owns the helper and
  kills it on close/crash/drop. The spawn frame carries
  no exe/path/args — the helper only ever runs its own
  binary (or `PLUTO_TOK_WORKER_EXE`) with `--tok-worker`.
- **Unavailable**: a tok-js renderer with no helper fd
  (helper spawn failed, logged) installs this spawner so
  worker creation falls back instead of dying on execve.

Entry dispatch: `pluto_embed::run_tok_worker_child_if_requested`
(optional `tok-js` feature on pluto-embed forwarding
pluto-js; without the feature the flags still exit 1
rather than launching a GUI), re-exported from
pluto-engine, checked first in the shell's `run()` before
the renderer child. Hosts using the process model must
call it first in `main`, like the renderer dispatch.
`crates/pluto-js/examples/tok_worker_host.rs` is the test
host (`PLUTO_TOK_WORKER_EXE` points at it in tests).

**Security bound (superseded below): worker children
were unsandboxed in this stage.** Sandboxing landed
2026-12-16 (see "Worker-child sandbox hardening" at the
end of this file); the bound recorded here is history.

### Child realm + overlay

Child: fresh `TokJsRealm` (snapshot restore via env as
page realms), proxy `FetchBackend` + `IdbBackend` over
frames (parent executes the real backend: dedicated =
tab fetch backend, SW = bypass backend so SW fetch never
re-enters interception; IDB = global backend), then
`tok/worker_prelude.js` overlay (include_str, evaluated
after realm init): `self = globalThis`, window/document/
Worker/`navigator.serviceWorker` etc deleted, worker
`location`/`navigator` (name, onLine, …),
postMessage/onmessage/addEventListener, `close()`,
`importScripts` (sync RPC fetch + indirect eval,
same-origin, QuickJS error texts), timers/fetch/crypto/
IDB/caches from the DOM prelude. SW overlay adds
registration {scope, update, unregister},
clients {matchAll, get, claim}, skipWaiting,
ExtendableEvent/FetchEvent, install/activate/fetch/
message dispatch + slot poll mirroring `SW_SCOPE_SHIM_JS`
semantics (waitUntil tracked live, respondWith may land
in a microtask, throw-before-respondWith falls through,
rejected respondWith errors, 30 s slot deadlines),
caches via RPC to the parent manager backend at script
origin (op 1088 cache-kind shapes; child op 1095 is the
RPC bridge), client postMessage RPC. Parent RPC runs on
reader/helper threads: fetch stream events, IDB
load/begin/commit/abort, cache kinds, SW
claim/matchAll/clientGet/clientPostMessage/skipWaiting/
regUpdate/regUnregister, importScripts fetch. Origin for
caches/IDB/importScripts is fixed parent-side from the
spawn context, never child-supplied.

### Dedicated workers (page side)

Prelude `Worker` keeps validation/blob/data/same-origin;
op 1094 worker control {spawn, post, terminate} replaces
closure execution. Parent fetches the script through the
tab fetch backend (same-origin; QuickJS error texts),
prefetches module graphs parent-side (shared
`prefetch_module_graph`) and passes sources to the child.
Child events queue parent-side; `run_turn` delivers
`__plutoWorkerEvent` one per turn at Networking priority;
`run_until_idle` counts pending worker work (1.5 s idle
grace for child startup). Messages queue until a handler
exists — including a handler installed later in a timer —
and after a top-level throw queued messages still deliver
to a pre-registered handler (error event first).
Terminate kills the child, so `while (true) {}` is safe.
Error events: top-level, handler, timer, unhandled
rejection. Navigation/reset/drop terminates all
dedicated workers; `live_worker_count` is real.
Transfer `ArrayBuffer` detaches (prelude primitive:
byte array emptied in place, `detached` getter real) for
worker/SW postMessage; structuredClone/window transfer
still throws `Transfer is not supported`, matching
QuickJS. Clone codec tags NaN/Infinity/-Infinity/-0 and
invalid Date (both directions).

Fallbacks, always logged, never a dead page: spawn
failure or a parse gap before execution replays into the
existing closure deopt (queued posts replayed; module
workers run as classic there, so imports fail — child
path is the module path). A child that exits after
partial execution does not re-run in the closure (side
effects would double); it surfaces one error event.

### Service workers

`SwManager::set_worker_engine(Quick|Tok)` (default
Quick); the renderer sets Tok when the tab engine
actually created is tok-js (near `set_backend` in
`tab_js`), tests set it explicitly. `SwWorkerHandle`
backend enum (Quick thread | tok child) sits behind
install/activate/dispatch_fetch/post_message/terminate/
is_alive; manager logic above the handle is unchanged.
Parse failure in the child before execution deopts by
swapping the handle backend to QuickJS in place (logged)
and retrying — including fetch/message dispatched while
the ready verdict is still in flight (queued behind it).
Spawn failure deopts immediately. Crash/EOF/terminate
settles pending install/activate/fetch exactly once,
`is_alive` goes false, and respawn from persisted source
works (`ensure_active_handle`).

### Proof

`crates/pluto-js/tests/tok_worker_sw.rs` (own process,
feature-on, `PLUTO_TOK_WORKER_EXE` = built example):
differential QuickJS vs tok, identical result strings —
dedicated echo/clone/isolation (Map/Set/Date/ArrayBuffer
transfer+detach/view/RegExp/BigInt/NaN/Infinity/-0,
`typeof document/window/Worker` undefined, page global
invisible, name/location/onLine), handler-queue +
top-level-throw delivery + handler error, importScripts
+ fetch in worker, module worker, terminate busy loop;
SW register/install/activate, fetch intercept synthetic
+ cache-first, rejected respondWith, SW fetch bypass,
whoami isolation (`typeof document` undefined),
message/clients.matchAll+get/claim, caches shared
page<->SW, update + skipWaiting, unregister, fallthrough
after unregister. Tok-only: navigation terminates
workers, spawn-failure closure fallback, helper mode
(SCM_RIGHTS spawn + busy terminate), SW parse-gap deopt
to QuickJS (`with` script), terminate-during-pending-
fetch settles exactly once, SW respawn from persisted
source in a fresh manager.

Gates (2026-12-16, sandbox): pluto-js feature-on lib
**456/0/2**, integration **16/16** (4+3+4+1 page_proof
+2+1 deopt+1 worker/SW differential); feature-off lib
**418/0/2**; `tok_production` **1/1**; page_proof and
deopt inside the integration count above. Embed/engine/
browser check feature-off and feature-on; renderer-args
parse test covers the helper fd. The built
`pluto-browser --features tok-js` binary was also smoked
directly: `--tok-worker` frame round-trip (isolation +
echo), `--tok-worker-helper` SCM_RIGHTS spawn + child
round-trip + clean EOF exit, EOF-without-init exits 1
(no GUI).

### Honest bounds

- Worker children unsandboxed — closed by the sandbox
  hardening stage below.
- Production helper wiring is landed in code
  (shell spawn + renderer fd + seam install) and the
  helper protocol is proven headless via the example
  host and the built browser binary; a full
  shell->renderer->helper->worker run (sandboxed
  renderer tab creating a worker) on Joel's box is still
  owed. Do not claim on-box proof.
- Dedicated child has `caches` (prelude surface) where
  QuickJS dedicated workers do not; extra surface, not
  asserted absent. `registration.installing/waiting/
  active` in the SW child are null placeholders;
  `clients.openWindow` rejects NotSupportedError;
  scope constructors are illegal-constructor stubs, not
  the global's prototype chain.
- Relative-URL `Request` reconstruction in the overlay
  fetch wrapper can drop a body; frame cap 64 MiB;
  detached-buffer clone encodes empty instead of
  DataCloneError.
- One realm per process still: simultaneous in-process
  multi-realm is headless-only; each worker pays process
  + realm startup (snapshot restore when configured).

### Re-ranked remaining work to flip

1. **WPT A/B + real-site corpus.**
2. **Worker-child sandboxing** (above) + on-box
   shell/helper proof.
3. **Simultaneous in-process multi-realm** (headless only).
4. Snapshot file is x86-64-Linux/build-hash pinned by
   design; other targets reinstall (feature already
   x86-64-Linux only).
5. Live-set ceiling is 262k objects / 24 MiB string
   bytes with clean OOM + deopt, not a process exit;
   raising further is an arena-budget call for Erin
   (`--arena-mib` is host-set).

Verdict unchanged: not yet — worker/SW realms are done
(permissions.query op 1093 and innerText op 1092 landed
with the live-set stack); WPT is next. Default stays
QuickJS; tok-js opt-in only.

## Real-site corpus (2026-12-16) + WPT status

Corpus tool: `crates/pluto-engine/examples/tok_live_smoke.rs`
now emits one `CORPUS {json}` line per site (commit
url/status, title, DOM nodes, body text length, last
display-list bytes, console lines/errors), one process
per site per engine (a shared crash must not eat the
corpus). Raw lines:
`~/workspace/pluto-archives/wpt/corpus-{quickjs,tok-js}.txt`.
Headless sandbox, debug build, commit + 6 s settle.

| site | QuickJS | tok-js | verdict |
|---|---|---|---|
| example.com | 22 nodes, 911 text, 26826 B | initially 10/156/3766, `insertAdjacentHTML is not a function`; after fix 22/911/26826 | tok-only, **fixed** (op 1096 + prelude, differential 35/35 stage A) |
| Wikipedia Rust | process died | process died | shared: lyon `edge operation before begin()` panic (SVG) aborts; Pluto paint bug, not engine |
| google.com | 371 nodes, 219 text | 370/219 + 1 tok SyntaxError in gstatic og script | near-parity; tok parse gap in one script, page intact |
| facebook.com | 375/550, CSP data: errors | 377/550, same CSP errors | parity |
| cookies.com/password | 278/361, JS errors | 308/499, partly different JS errors (`protect` read-only, invalid number) | tok renders more; error sets differ, classify later |
| atom.com/name/Goodies | Cloudflare "Just a moment...", body read failed | Cloudflare, committed, 16 nodes | shared bot-wall, no verdict |
| dippindots.com | 587/3141 | 587/3141 identical | parity |
| yahoo.com | 2179/10373 | 2179/10367 | parity (was blank on-box 2026-12-15; headless loads both) |
| bing.com | committed, 212/194 | no commit in 45 s, 218/194, readyState loading, CSP strict-dynamic refusals | tok-only slow/commit gap; page DOM present. Was renderer crash on-box |
| right.com | 415/2688, 1 JS error | 415/2688, same error | parity (was blank on-box) |

WPT: sparse checkout obtained at `~/workspace/wpt`
(138 MB, rev 65ff08ea; resources/dom/html/fetch/
workers/service-workers/css/cssom/webstorage/
IndexedDB/common/interfaces). Driver stale comment
fixed: tab reuse is now clean A/B (realm reset/snapshot).
**Execution blocked**: the checkout was flagged by an
execution-risk check; running its test code needs
Erin's explicit go-ahead. No WPT numbers claimed.
Subset plan on approval: ~150 testharness files
(dom/html/fetch/workers/service-workers/cssom/
webstorage/IndexedDB), same subset both engines,
per-test timeout, classify tok-only vs shared.

Gates after insertAdjacentHTML fix: pluto-js
feature-on lib **456/0/2** (record177 flake once,
passes isolated), integration **16/16** (page_proof,
deopt, worker/SW inside), feature-off lib **418/0/2**,
`tok_production` **1/1**.

### Re-ranked remaining work to flip

1. **Worker-child sandboxing** + on-box shell/helper proof.
2. **WPT A/B** — checkout ready, awaiting Erin go-ahead
   to execute; then subset run + tok-only fixes.
3. Bing commit/strict-dynamic gap + Google gstatic
   parse gap (real-site tok-only, from corpus above).
4. Simultaneous in-process multi-realm (headless only).
5. Snapshot x86-64/build-hash pinned by design.
6. Live-set ceiling 262k objects / 24 MiB strings,
   clean OOM + deopt; arena budget is Erin's call.

Verdict unchanged: not yet. Default stays QuickJS;
tok-js opt-in only. Nothing pushed.

## Worker-child sandbox hardening — landed locally 2026-12-16, unpushed

Worker/SW children are now sandboxed at least as tight
as the renderer — tighter where the worker needs less
(no network, fonts, GPU, or profile: fetch/IDB/caches
RPC to the parent, origin fixed parent-side).

Spawn hardening, both paths (direct headless + helper
production): environment scrubbed to a whitelist
(snapshot path, TZ/locale), cwd `/`, `setsid`,
`PR_SET_NO_NEW_PRIVS`, rlimits (AS 4 GiB, CPU 600 s,
NOFILE 256, NPROC lowered toward 1024, FSIZE 64 MiB —
not 0, stderr may be a file and FSIZE 0 SIGXFSZ-kills
on first log; CORE 0; SIGXFSZ ignored) in `pre_exec`;
spawn failure deopts logged. Helper-spawned workers
also carry `PR_SET_PDEATHSIG=SIGKILL` (helper main
thread is the spawner and lives the helper's whole
life). Direct spawns deliberately do not: pdeathsig
fires on spawner-*thread* death and direct spawns come
from transient threads (verified: healthy worker
killed at spawner return); there, parent death closes
the RPC pipes and reader EOF exits the child. The
helper itself is hardened the same way minus
pdeathsig (shell spawner thread transient; renderer
socket EOF is its parent-death signal, and helper EOF
kills its workers). Helper is trusted broker code: no
page JS, spawn frame carries no exe/args, so it keeps
exec/clone; documented bound.

Child self-sandbox, after realm+overlay init (trusted
code; snapshot file already read) and before the
worker script, single-threaded (reader thread spawns
after — `unshare(CLONE_NEWUSER)` is EINVAL
multi-threaded): user namespace, mount/net/ipc/uts
namespaces (empty net ns — renderer still allows
socket/connect, worker does not), fd close (stdio +
both RPC transport fds + anon runtime fds only),
no-new-privs, chroot to empty tmpfs (only
`/etc/localtime` + `/usr/share/zoneinfo` bind-mounted
ro so `Date` stays honest), landlock denying every
fs right except tz reads (carries confinement when
chroot is unavailable), capability drop (bounding +
effective/permitted/inheritable + ambient), rlimits
re-applied, seccomp-bpf errno allow-list with arch
check and TSYNC. Seccomp default is `ERRNO(EPERM)`,
not renderer `KILL_PROCESS`: confinement identical,
libc fallback paths (tzfile stat) fail soft. Denied
by omission: socket/connect/bind/listen/accept,
execve(at), fork/vfork, ptrace, kill/tgkill,
mount/umount/chroot/unshare/setns, bpf, io_uring,
keyctl, process_vm_*, setrlimit/prlimit,
mkdir/rename/unlink/truncate/chmod/chown/link/symlink,
sendmsg/recvmsg (no fd passing). `clone` is
arg-filtered to `CLONE_THREAD`; clone3 unchecked (a
process clone stays in the same chroot/landlock/
seccomp with no exec — documented bound). Read-only
file syscalls stay for the tz binds; path confinement
is chroot+landlock. Rust UnixStream I/O is
recvfrom/sendto — both allowed on the pre-opened RPC
socket (found by strace: helper path died without
them, direct pipes masked it).

Gate, never silent unsandboxed: child probes escapes
(`/etc/passwd` open, socket, execve, fork, ptrace,
process-clone — all must fail) and reports layers +
probes + pdeathsig + NOFILE in a `sandboxReport`
frame before the script. Required: seccomp,
no-new-privs, rlimits, close-fds, chroot-or-landlock,
all probes denied. Failure exits pre-execution with
`sandboxError`; parent deopts logged (dedicated
closure / SW QuickJS thread). Parent re-validates the
report at `ready` and kills + deopts a child that
reports ready without a passing sandbox. No
`--no-sandbox` hatch on this path (renderer escape
hatch does not extend to workers). Crypto RNG moved
from `/dev/urandom` open to `getrandom(2)` in all
three sites (tok host op, QuickJS getRandomValues,
subtle) so sandboxed realms keep crypto.

Proof: `tok_worker_sw` differential **1/1** including
new sandbox phase (importScripts/fetch `file://`
denied parent-side, crypto/JIT live inside, report
required-gate + probes + NOFILE 256; helper phase
asserts pdeathsig=9 + gate). Manual helper smoke:
all 12 layers ok, 6/6 probes denied. Gates:
pluto-js feature-on lib **456/0/2**, integration
**16/16** (page_proof, deopt, worker/SW inside);
feature-off lib **418/0/2** (one 417/1 run, record177
flake class, passes rerun); `tok_production` **1/1**;
engine/browser/embed check feature-on and feature-off.

Honest bounds: on-box shell→renderer→helper→worker
run still owed (sandbox layers on Joel's box unproven;
userns may degrade there — gate then rests on
landlock+seccomp, still confined, reported). Clone3
process-clone bound above. Helper keeps exec (trusted
broker). Snapshot file read happens pre-sandbox in
trusted init; a corrupt snapshot is validated before
restore as before.

### Re-ranked remaining work to flip

1. **WPT A/B** — checkout ready, awaiting Erin
   go-ahead to execute; then subset + tok-only fixes.
2. Bing commit/strict-dynamic gap + Google gstatic
   parse gap (real-site tok-only, from corpus).
3. On-box shell/helper/worker sandbox proof.
4. Simultaneous in-process multi-realm (headless only).
5. Snapshot x86-64/build-hash pinned by design.
6. Live-set ceiling 262k objects / 24 MiB strings,
   clean OOM + deopt; arena budget is Erin's call.

Verdict unchanged: not yet. Default stays QuickJS;
tok-js opt-in only. Nothing pushed.

## Flip: tok-js is the default engine (2026-12-16)

Erin approved push + flip after the blocker programme
(DOM parity, production wiring, realm reset, pools/GC,
startup snapshot, parse gaps + deopt routing, live-set
caps, worker/SW realms + sandbox hardening, real-site
corpus parity). Selection now:

- Default tab engine is tok-js (`EmbedConfig::default`,
  `JsEngineKind::default`, `TabEngineKind::default`,
  renderer/headless/WPT resolution).
- `PLUTO_JS_ENGINE=quickjs` forces QuickJS (escape
  hatch); `=tok-js` forces tok-js; unset = configured
  default (tok-js).
- QuickJS remains the deopt path (parse-gap / OOM /
  spawn-or-sandbox failure swaps the tab, logged) and
  the fallback when the `tok-js` cargo feature is absent
  or the one-per-process realm is claimed.
- `pluto-browser` builds with `tok-js` as a default
  feature; `--no-default-features` builds without the
  Tok toolchain and tabs fall back to QuickJS logged.
  Building tok-js needs the tok-js + tok-lang checkouts
  (`TOK_JS_DIR` / `TOKC` env, sibling defaults).

Still open after the flip: WPT A/B execution (Erin
go-ahead), Bing commit/strict-dynamic + Google gstatic
parse gaps, on-box shell/helper/worker proof, in-process
multi-realm, snapshot x86-64 pinning, live-set ceiling.

## WPT A/B (2026-12-16, Erin approved execution)

Subset: 150 testharness files (dom 30, html 30, fetch 20,
workers 15, service-workers 15, css/cssom 15, webstorage
10, IndexedDB 15; deterministic sample, rev 65ff08ea),
same subset both engines, per-test timeout 15s, collector
output rendering off. Reports/subset in
`~/workspace/pluto-archives/wpt/` (report-ab-*.json).

| dir | tok-js | QuickJS |
|---|---|---|
| IndexedDB | 4/15 OK, 29/78 | 4/15, 29/78 |
| css/cssom | 14/15, 21/74 | 14/15, 21/74 |
| dom | 21/30, 45/314 | 22/30, 45/316 |
| fetch | 8/20, 3/142 | 8/20, 3/142 |
| html | 19/30, 17/134 | 18/30, 17/133 |
| service-workers | 10/15, 2/21 | 10/15, 2/21 |
| webstorage | 0/10, 0/9 | 0/10, 0/9 |
| workers | 8/15, 14/23 | 8/15, 14/23 |
| total | 84 OK/8 ERROR/57 TIMEOUT/1 CRASH, 131/795 pass | 84/9/57/0, 131/796 |

148/150 files identical; 131 subtests pass on both, 0
tok-only, 0 QuickJS-only passes. 65 files not OK on both
(shared Pluto gaps: https/multi-origin, headers, missing
APIs). Differing: scrollend smooth-scroll CRASH on tok
(tmp-root overflow, subtests FAIL on QuickJS) and
scroll-to-fragid ERROR on QuickJS / OK on tok.

Bugs found+fixed by the run (local, unpushed):
- tok-js `for (p in obj)` existing-target parse gap ate
  `in` as binary operator — testharness.js deopted every
  WPT document to QuickJS (147 deopts). Fixed in js.tok
  (probe+rewind), differential test 28 added.
- `document.createElementNS` missing in tok prelude
  (op 1097 added, QuickJS-mirrored).
- Window load listeners cleared by lazy host-generation
  refresh after snapshot restore (cacheGeneration from
  another process): host syncs generation after reset /
  host install (`__plutoRefreshGeneration`); finish_page
  drives the loop after dispatching load.
- pluto-wpt built without tok-js by default and
  `--engine quickjs` spawned default (tok) tab: both
  fixed; A/B engine attribution now real (verified in
  logs, 0 deopts in final tok run).

Known remaining tok bug: testharness show_results
template rendering tmp-root overflows (collector disables
output, as testharnessreport does); scrollend crash same
overflow family. Gates after fixes: pluto-js feature-on
456/0/2, feature-off 418/0/2, tok_production 1/1,
tok-js differential ALL PASS (40 PASS lines).
