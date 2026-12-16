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
meanwhile; bytecode stays deopt; import-map scopes/prefix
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

## Build integration notes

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
