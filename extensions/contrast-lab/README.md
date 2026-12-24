# Contrast Lab (bundled)

First-party Pluto extension: a WCAG 2.x contrast checker in
the popup. Six RGB sliders (foreground + background), a swap
button, and Bright & Cool palette preset pairs. It shows both
hex colours, the contrast ratio, AA/AAA verdicts for normal
and large text, and both relative luminances.

Least privilege by design: manifest permission is `ui` only.
The guest calls no host interface except popup rendering — no
tabs, no archive, no identity.

- Guest source: `crates/pluto-ext-contrast-lab/`
  (pure math + unit tests in `src/contrast.rs`)
- Rebuild + re-sign: `scripts/build-contrast-lab-ext.sh`
- `manifest.toml` is signed with the demo/first-party key
  (see `KEY.md`); the host verifies the signature at load.
- `extension.wasm.b64` is the component, base64-encoded
  (the snapshot push route is text-only). Decode it to
  `extension.wasm` beside the manifest to load the directory
  as-is, or embed the bytes and decode at startup.

## Limit: no colour swatches

The popup cannot show the actual colours. The host widget set
(column/row/text/button/slider/toggle) has no colour or
swatch widget, so colours are shown as hex text only — preset
buttons carry both hexes in their labels for the same reason.
