# Tab Saver (bundled)

First-party Pluto extension: save the current open tabs as a session and reopen them later via `tabs.create`. Sessions live in guest memory while Pluto runs — the extension API has no storage interface yet, so they do not survive a browser restart.

- Guest source: `crates/pluto-ext-tab-saver/`
- Rebuild + re-sign: `scripts/build-tab-saver-ext.sh`
- `manifest.toml` is signed with the demo/first-party key
  (see `crates/pluto-ext/tests/fixtures/tab-saver/KEY.md`);
  the host verifies the signature at load.
- `extension.wasm.b64` is the component, base64-encoded
  (the snapshot push route is text-only). Decode it to
  `extension.wasm` beside the manifest to load the directory
  as-is, or embed the bytes and decode at startup.
- Not yet wired into the shell toolbar: loading it there is
  a shell change (same shape as the UA Switcher wiring),
  scoped separately.
