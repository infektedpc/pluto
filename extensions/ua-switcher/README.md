# User Agent Switcher (bundled)

First-party Pluto extension: the User-Agent switcher popup
(Preferences…, Override for Domain, Enable Random Mode,
Default / Desktop / Mobile profile radios). It is a signed
Wasm component speaking the `identity` interface in
`crates/pluto-ext/wit/browser.wit`; the host owns the profile
catalog and the wire User-Agent.

- Guest source: `crates/pluto-ext-ua-switcher/`
- Rebuild + re-sign: `scripts/build-ua-switcher-ext.sh`
- `manifest.toml` is signed with the demo/first-party key
  (see `crates/pluto-ext/tests/fixtures/ua-switcher/KEY.md`);
  the host verifies the signature at load.
- `extension.wasm.b64` is the component, base64-encoded
  (the snapshot push route is text-only). Decode it to
  `extension.wasm` beside the manifest to load the directory
  as-is, or embed the bytes and decode at startup.
