# Reader Focus (bundled)

First-party Pluto extension: a distraction-free reading view of the active tab. It uses the `archive` interface capture (live post-JS DOM) and extracts headings/paragraphs in the guest — no page injection, no network.

- Guest source: `crates/pluto-ext-reader-focus/`
- Rebuild + re-sign: `scripts/build-reader-focus-ext.sh`
- `manifest.toml` is signed with the demo/first-party key
  (see `crates/pluto-ext/tests/fixtures/reader-focus/KEY.md`);
  the host verifies the signature at load.
- `extension.wasm.b64` is the component, base64-encoded
  (the snapshot push route is text-only). Decode it to
  `extension.wasm` beside the manifest to load the directory
  as-is, or embed the bytes and decode at startup.
- Not yet wired into the shell toolbar: loading it there is
  a shell change (same shape as the UA Switcher wiring),
  scoped separately.
