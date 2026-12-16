# Embedding tok-js in Pluto (2026-12-15)

tok-js is a JavaScript engine + baseline JIT written in Tok
(`~/workspace/tok-js/js.tok`, ~6,500 lines). Pluto's JS today is
QuickJS-NG via rquickjs: a good interpreter, no JIT. The plan is
tok-js behind Pluto's existing `JsEngine` trait, in stages, with
QuickJS as the default until each stage proves parity. This file is
the contract both sides build against.

## What exists today

- tok-js: lexer/Pratt parser, bytecode VM, hidden classes + inline
  caches, rope strings, mark-sweep GC, closures, classes, JSON,
  differential tests vs Node (4/4), baseline x86-64 JIT for hot
  numeric functions (sum50M 7.6 s → 0.37 s, fib28 0.39 s → 0.015 s).
  Embed seam in Tok: `jsInit()` once, `jsEval(src) -> bool` per
  script, globals persist across evals.
- Pluto: `JsEngine` trait (`src/engine.rs`) with no QuickJS types in
  the public API; `TabRealm` is the QuickJS implementation; the
  event loop (`TabJs`) is host-owned; one renderer process per tab,
  which fits tok-js's global-state/single-realm shape.
- Pluto host trampoline: `src/tok_host.rs` provides
  `tok_jit_alloc` / `tok_jit_seal` / `tok_jit_call_d` as Rust
  `#[no_mangle]` symbols, W^X (RW alloc, seal to RX), tested.

## The ABI tok-js must export (Tok side)

Tok gained `export fn` + `--lib` on 2026-12-15 (both compilers,
fixpoint intact), so the static-lib path exists. Stage 1 wraps
js.tok from the Pluto side (`tok/tokjs.tok.in`, js.tok unmodified)
and exports `tokjs_init` / `tokjs_eval` / `tokjs_eval_expr` /
`tokjs_last_tag|num|obj|str|error`. The fuller ABI below remains
the stage-2+ target:

```c
// lifecycle: one realm per renderer process
long tokjs_init(void);                    // 0 ok; idempotent
void tokjs_shutdown(void);

// evaluation: source is UTF-8 bytes, not NUL-terminated
// returns 0 ok, 1 JS exception, 2 parse error, 3 interrupted
long tokjs_eval(const char *src, long len, const char *filename, long filename_len);

// completion value / exception of the last eval, as a value triple
// tag: 0 undef 1 null 2 bool 3 num 4 str 5 obj 6 arr 7 fn (tok-js tags)
void tokjs_last_value(long *tag, double *num, long *obj);
long tokjs_last_error(char *buf, long cap);  // bytes written, message + line

// budgets: Pluto's realm contract (see RealmConfig)
void tokjs_set_memory_limit(long bytes);     // arena cap; 0 = default
void tokjs_set_deadline_ms(long ms);         // interrupt check in VM + JIT back-edges

// host functions: Tok declares these extern, Rust implements them.
// First slice: console. DOM comes later, one binding family at a time.
extern void pluto_console(long level, const char *msg, long len);
```

Value crossing: tag/num/obj triples (tok-js's representation; Tok
has no bit ops, so no NaN-boxing). Strings cross as (ptr,len) into
a caller buffer or via a copy-out call — never as a pointer into
tok-js's arena that Pluto holds across a GC.

JIT: tok-js emits machine code into `tok_jit_alloc` memory, calls
`tok_jit_seal` before first execution (W^X; the C shim's RWX is
CLI-only), and calls through `tok_jit_call_d`. JIT code must charge
the deadline on back-edges so `tokjs_set_deadline_ms` can interrupt
native code, not just the interpreter — Pluto's script budget
(`DEFAULT_SCRIPT_BUDGET`, 5 s) is a hard contract.

## JsEngine mapping (Pluto side)

| JsEngine method | tok-js | notes |
|---|---|---|
| `eval(Classic)` | `tokjs_eval` | completion value via `tokjs_last_value` |
| `eval(ClassicAwait)` | — | no async/await in tok-js yet: deopt to QuickJS |
| `eval_module` | — | no modules yet: deopt to QuickJS |
| `compile_*` / `eval_*_bytecode` | — | no bytecode serialisation: cache source hash, re-eval |
| `drain_jobs` | 0 | no promise job queue until async lands |
| `memory_usage_bytes` | arena high-water | needs a `tokjs_memory_used()` export |

Deopt rule, same as every tier decision in Pluto: anything tok-js
cannot run yet runs in QuickJS. Page semantics never change because
of the engine swap; a script tok-js rejects is a QuickJS script.

## Known tok-js gaps vs QuickJS (honest list)

No modules, async/await, generators, Proxy, Symbol, BigInt, regex
literals, getters/setters, private fields, explicit `super()`.
Strings are UTF-8 byte strings, not UTF-16 code units. Interpreter
is 6–11× behind V8 on object/array work (JIT'd numeric code is in
Node's league). Each gap is either a tok-js stage or a permanent
QuickJS deopt — decided per gap, with the probe
(`src/probe.rs`, currently 14/16 against QuickJS) as the gate:
tok-js must pass the same probe before it can be the default.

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
   Stage-1 gaps, precisely:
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
2. **Host ABI.** Console, timers (event loop already host-owned),
   then DOM binding families one at a time against `pluto_host_*`
   externs. The 17 rquickjs-coupled binding files are the work;
   each family lands with its existing tests running on both
   engines.
3. **JIT hardening.** W^X seal wired in tok-js, deadline checks on
   JIT back-edges, shape-guarded loads / OSR / Math intrinsics /
   regalloc (tok-js JIT stage 2, building in the tok-js chat).
4. **Default flip.** Only when the probe passes and the binding
   tests are green on tok-js. QuickJS stays as the deopt path
   until then, and probably after.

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
