# Vendored React fixtures (RT6, 2026-12-18)

Production CommonJS builds copied verbatim (licence headers
intact, MIT `LICENSE` alongside) from the on-disk
`node_modules` of `~/workspace/ts-spaces/on-box-proofs-tracker`
— no CDN fetch, no bundler:

- `react.production.js` — react 19.2.5
- `react-dom.production.js` — react-dom 19.2.5 (base)
- `react-dom-client.production.js` — react-dom 19.2.5
  (`react-dom/client`: `createRoot`/`hydrateRoot`)
- `scheduler.production.js` — scheduler 0.27.0

React is MIT-licensed (Meta Platforms, Inc. and affiliates);
see `LICENSE`. This is a compatibility test fixture
(`tests/react_proof.rs` loads it through a tiny CommonJS
shim in both the tok-js and QuickJS realms), not shipped
inside Pluto. The tok-js CLI differential vendors the same
builds plus `react-dom/server` (node) under
`tests/runtime/react_fixtures/` in the tok-js tree.
