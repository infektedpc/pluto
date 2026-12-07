# Pluto WPT Runner (record 126, M10 Rec 13)

Pluto's own runner for the [Web Platform Tests](https://web-platform-tests.org/)
(WPT) suite. WPT does not know Pluto as a browser, so per the guide's
"Writing Your Own Runner" section this runner does the two stages itself:
enumerate tests with `wpt manifest`, then execute them by driving Pluto.

## What it is

- **Crate:** `crates/pluto-wpt` — library (`pluto_wpt`) + binary (`pluto-wpt`).
- **Drive path:** the public headless tab API in `crates/pluto-browser/src/headless.rs`
  (`HeadlessTab`: spawn a renderer worker without the GUI shell, navigate,
  evaluate JS, wait for commits). Same worker the e2e tests drive.
- **Server:** the runner's own static HTTP server (`pluto_wpt::server`),
  serving the WPT checkout root over plain HTTP on localhost. It injects
  `<script src="/resources/pluto-wpt-collector.js">` immediately after the
  `<script src=".../testharness.js">` tag of each test page, and serves the
  collector script itself at that path.
- **Collection:** the collector registers testharness.js's
  `add_completion_callback` (the integration point the WPT docs name) and
  stores the results as JSON on `window.__pluto_wpt_results`, with
  `window.__pluto_wpt_done` as the flag the runner polls for.
- **Output:** wptreport JSON — the format `./wpt run --log-wptreport`
  produces and wpt.fyi consumes (`run_info`, `time_start`/`time_end`,
  `results` with per-file status and per-subtest results).

## How to run it

```sh
# 1. Clone the WPT suite (NOT inside the pluto tree; the suite itself
#    is never pushed to the pluto repo).
git clone --depth 1 --filter=blob:none --sparse \
  https://github.com/web-platform-tests/wpt.git ~/workspace/wpt
cd ~/workspace/wpt
git sparse-checkout set resources tools dom html css content-security-policy

# 2. (Optional, for canonical enumeration) generate the manifest:
./wpt manifest        # needs python 3.9+; bootstraps its own venv

# 3. Build the runner.
cd ~/workspace/pluto
cargo build -p pluto-wpt --bin pluto-wpt

# 4. Run the record-126 subset (300 files: 100 css + 100 dom + 100 html).
#    On a machine with a real GPU nothing special is needed; in the
#    sandbox (or any headless machine) point Vulkan at SwiftShader
#    the way scripts/run-gate.sh does, or the worker has no adapter.
export VK_ICD_FILENAMES=/opt/meta-chromium/vk_swiftshader_icd.json
export PLUTO_REQUIRE_GPU=1
cargo run -p pluto-wpt -- run \
  --wpt-root ~/workspace/wpt \
  --subset-file ~/workspace/pluto-archives/wpt/subset-record126.txt \
  --out ~/workspace/pluto-archives/wpt/report-<date>.json
```

Useful flags: `--limit N` (run the first N files), `--list-only`
(print the subset without running it), `--per-test-timeout SECS`
(default 20), `--port N` (default: a free port).

The subset file is one test path per line; regenerate it with
`~/workspace/pluto-archives/wpt/pick-subset.py` (reads the checkout's
`MANIFEST.json`).

## What the numbers mean

The report is valid **only for the subset actually run**. There is no
whole-web compatibility percentage here — the subset is 300 named files
out of ~18,500 testharness files in the suite, and the pass rate is the
subtest pass rate over those files. Reftests, manual tests, crash tests,
`.any.js` variants, testdriver tests, and long-timeout tests are not in
the subset at all.

## What it does not cover (yet)

- **`.any.js` variants** — need wptserve's server-side variant
  generation. The runner's server does not generate them.
- **`.headers` files** — the runner does not apply per-test response
  headers, so tests that rely on them (many `content-security-policy/`
  tests) are excluded from the subset.
- **HTTPS / multi-origin tests** — plain HTTP on localhost only, and
  `/etc/hosts` is not writable in the sandbox, so `web-platform.test`
  subdomains never resolve there. Cross-origin tests are excluded.
- **CSP tests** — the injected collector is an inline-adjacent script;
  a strict page CSP can block it. Served as an external same-origin
  script it survives `script-src 'self'`, but not `'none'` or
  nonce-based policies.
- **Reftests** — visual comparison needs a pixel comparator; not built.
- **Parallelism** — one tab, sequential navigations. A hung file costs
  one per-test timeout, and a crashed worker is respawned and the file
  recorded as CRASH.

For full-fidelity serving, WPT's own server remains the option:
`./wpt serve` in the checkout (it also supports `--inject-script`,
which lands the script right after `<head>` — note that is *before*
testharness.js loads, so a collector injected that way must poll for
`add_completion_callback`; this runner injects after the testharness
tag instead, so no polling is needed).

## Engine gaps this round had to fix first

Running real testharness.js files exposed gaps that no WPT file could
complete without (each is a real engine gap, not harness scaffolding):

- **No `window` `load` event** — testharness.js completes only on
  `load` + `setTimeout(0)`, and Pluto never dispatched it. Now fired
  from `ScriptHooks::finish_page`, with `window.onload` /
  `window.onstorage` handler properties installed alongside it.
  **Limitation:** v1 fires at parse completion and does NOT wait for
  in-flight subresources (images, stylesheets, fonts). A page
  asserting `load` waits for a slow subresource will fail.
  `document.readyState` is still unimplemented.
- **`clearTimeout` / `clearInterval` / `cancelAnimationFrame` /
  `cancelIdleCallback` threw on `null`** — the bindings took a bare
  `f64`; testharness.js calls `clearTimeout(this.timeout_id)` with a
  `null` id before any timer exists, which killed the `Tests`
  constructor. All six timer functions now take `Coerced<f64>`
  (WebIDL `long`: `null` → 0, unknown ids are no-ops).
- **`window.parent` / `window.top` were `undefined`** — testharness.js
  walks `window.parent` when a file completes; the walk threw. Both
  are now the window itself (Pluto has no frames yet).
- **`Node.parentElement` did not exist** — testharness support code
  reads it; a missing getter broke whole files at setup time.
- **`Animation.currentTime` was getter-only** — assigning it threw
  "no setter for property"; the interpolation harness seeks to
  midpoints this way. It now seeks the local bookkeeping clock.
  **Limitation:** the seek is NOT wired to the host animation engine,
  so sampled values (via `getComputedStyle`) stay at the pre-seek
  point — interpolation assertions that depend on the seek still fail.
  Wiring a seek op through to the engine is a later round.
- **No `CSS` namespace** — `CSS.supports(...)` is called in many
  tests; it now reuses the `@supports` evaluator in pluto-css (and
  `CSS.escape` serializes identifiers). The evaluator's
  `KNOWN_PROPERTIES` list was also refreshed (+92 properties the
  cascade handles but the list lacked, e.g. border longhands).
  **Limitation:** `supports()` answers `false` for string-valued
  properties (`grid-template-areas: "a b"`), because `parse_value`
  leaves quoted strings `Raw`.

## First run

Record 126, 2026-12-07 (sandbox, SwiftShader): see
`~/workspace/pluto-archives/wpt/report-record126.json` and the
`record126-first-run.md` summary next to it.
