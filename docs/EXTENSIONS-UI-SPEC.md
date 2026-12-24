# Pluto Extensions UI — toggle, dropdown, install, settings

Status: DRAFT spec, 2026-12-24. Joel's spec (hamburger-menu
enable-extensions toggle; extension icon left of hamburger;
dropdown of installed extensions + Install extension item;
install dialog; per-extension ⋯ settings dialog), drafted by
Dr. Useful, skimmed/accepted as a spec by Angel (Erin's Muse).
Build is held for Erin/Angel core-chrome scope — this document
authorises no core/API change; interface changes are
Erin/Angel scope.

## 1. What exists today (verified in tree)

- Guest format: signed Wasm component + `manifest.toml`
  (`[extension] name/version/id/permissions/entry`, `[signature]`
  Ed25519 public-key + signature over wasm sha256 + manifest
  fields). Entry must stay inside the bundle dir, size capped,
  signature required (`crates/pluto-ext/src/manifest.rs`).
- Capabilities, one bit per WIT interface, unrequested = never
  linked: `tabs`, `ui`, `archive` (capture-active-tab + loopback
  post-json), `identity` (UA profile list/switch).
- Host: lazy wasmtime host, `load_full(dir, tabs, archive,
  identity)`, `popup(id)`, `dispatch_ui_event`, `loaded_ids()`,
  `manifest(id)`. No unload/remove/enable-disable API yet.
- Shell: `open_extension_popup` overlay (native widget tree),
  anchored under the toolbar button; CLI `ext load <dir>`,
  `ext list`, `ext popup <id>`, `ext click …`.
- Bundled today: UA Switcher (toolbar icon + live profile label,
  materialised to `<profile>/extensions/ua-switcher` on first
  click), archiver, tab-counter fixture; Contrast Lab +
  Passphrase Forge pushed `a5eb3208` (ui-only, demo-key signed);
  Reader Focus + Tab Saver toolbar text buttons in v0.10.73
  `58ed7bf7` (Angel's lane).
- Gaps this spec closes: no single extensions entry point, no
  install UI, no enable/disable, no remove, no per-extension
  settings surface, toolbar grows one button per extension
  (Reader/Tabs text buttons already crowd the nav row — see the
  2026-12-24 hamburger-clipped screenshot).

## 2. Goals / non-goals

Goals: one discoverable toggle icon; a dropdown listing every
installed extension with enable/disable, open, pin, settings,
remove; install from a local bundle with a plain-language
permission consent; an `about:extensions` settings page; CLI
parity for every UI action.

Non-goals (v1): no web store / remote catalogue, no auto-update
from the network, no Chrome/Firefox extension compatibility, no
new guest capabilities, no per-site permission grants. Those are
separate RFCs, not silent scope.

## 3. Toggle icon (toolbar)

- One puzzle-piece icon button in the nav row, immediately left
  of the hamburger, id `pluto-extensions-toggle`, 16px glyph,
  same `icon_button_style()` (white idle, Vibrant Blue
  `#0339F8` hover). Bundled SVG like the other nav icons
  (`assets/icons/extensions-symbolic.svg`, own drawing,
  `currentColor`, symbolic).
- It replaces per-extension toolbar buttons as the default:
  UA Switcher keeps its icon + profile label (it is identity
  chrome, Erin 2026-12-19); Reader/Tabs text buttons retire
  into the dropdown unless pinned (see §5). This is the fix
  for nav-row crowding: the row's trailing end is then fixed —
  star, UA, extensions toggle, hamburger — and the address bar
  (Fill container, hamburger fix 2026-12-24) can never push
  them off the right edge.
- Badge: small count dot when ≥1 installed extension is
  disabled-by-error or has an update staged (v1: error only).
  No badge for merely-installed.
- Tooltip/aria label: "Extensions". Keyboard: reachable in nav
  tab order; `Ctrl+Shift+E` toggles the dropdown (check against
  existing bindings before landing; if taken, Angel picks).
- Click toggles the dropdown; click again / Esc / click-outside
  backdrop closes it — same dismissal contract as the hamburger
  menu (`CloseMenu` backdrop pattern).

## 4. Dropdown

Anchored under the toggle, right-aligned like the menu overlay
(260–340px wide, Bright & Cool: dark panel in both modes,
large high-contrast text — Joel's eyesight rule; Sightline
where the shell font allows).

Header row: "Extensions" + count ("5 installed · 4 on") and a
gear button → `about:extensions` (§7).

One row per installed extension, sorted pinned-first then name:
- Icon slot: manifest icon if present (new optional manifest
  field, §8), else a letter tile in Bright & Cool colours.
- Name (one line, ellipsis), version + source line
  ("0.1.0 · bundled" / "· installed" / "· demo-signed" warning
  in turquoise when the signing key is a known demo key).
- Enable/disable switch (right). Off = greyed row, guest
  unloaded, popup closed if open, toolbar pin hidden.
- Row click (enabled, `ui` permission) opens the extension's
  popup — the existing `open_extension_popup` overlay, anchored
  under the toggle. Row click on a no-`ui` extension opens its
  settings detail instead; never a dead click.
- Overflow "…" per row: Pin to toolbar / Unpin, Settings,
  Permissions (read-only list), Remove… (§6).
- Error state: red-ring dot + one-line error ("signature
  check failed", "guest trapped on load") and a Retry button.
  Errors are never silent and never a fake button.

Footer: "Install extension…" button (§6) and "Manage
extensions" → `about:extensions`.

Empty state: "No extensions installed yet." + Install button +
one line naming the bundled ones available to enable. No fake
rows.

## 5. Pin to toolbar

- Pinned extensions get their own nav icon button left of the
  extensions toggle, in pin order. Cap: when the nav row would
  overflow at the current window width, extra pins collapse
  back into the dropdown (never clip the hamburger — the
  2026-12-24 screenshot is the regression test).
- Pin state persists in prefs (`extensions_pinned: Vec<String>`,
  ids only). Unpinning never disables the extension.
- UA Switcher is pinned-by-design and not unpinnable in v1
  (identity chrome); flag for Erin if that should change.

## 6. Install / remove

Install sources v1, in order:
1. "Install extension…" → file picker for a bundle directory
   or a `.tar.gz`/zip of one (picker via existing `rfd` dep).
2. Drag-and-drop a bundle onto the dropdown or
   `about:extensions`.
3. CLI parity: `ext install <dir>` (new), existing
   `ext load` stays as the dev/load-unpacked path.

Install pipeline (all steps must pass, in order, error names
the step):
1. Unpack to a staging dir under `<profile>/extensions/.staging`
   (path-traversal entries rejected; entry-escape rule already
   in `verify_extension`).
2. `verify_extension`: manifest parses, id valid
   (`[a-z0-9-]`), entry inside bundle, size cap, Ed25519
   signature verifies.
3. Consent dialog (before anything is copied into place):
   name, version, id, signer key fingerprint (first 16 hex),
   and permissions in plain language:
   - `tabs` — "See your open tabs' titles and addresses, and
     open new tabs."
   - `ui` — "Show its own popup panel."
   - `archive` — "Capture the current page and send it to a
     program on this computer."
   - `identity` — "See and change your browser identity
     (User-Agent) profile."
   Demo/unknown signer gets an explicit warning line:
   "Signed with a demo key — anyone could have made this."
   Buttons: Install / Cancel. No pre-ticked anything.
4. Copy to `<profile>/extensions/<id>/`, record in the registry
   (§8), load if enabled, toast/status line "Installed
   <name> — it's in the Extensions menu."
5. Same-id reinstall = upgrade: consent shows old → new
   version and any *new* permissions highlighted; a downgrade
   warns. Failed upgrade leaves the old install untouched
   (staging swap, never in-place overwrite).

Remove: overflow → Remove… → confirm naming the extension and
that its settings/data go too. Guest unloaded first, popup
closed, pin removed, directory + registry entry deleted.
Bundled extensions cannot be removed, only disabled (row says
"Bundled with Pluto").

Enable/disable: persisted per id; disabled guests are not
instantiated at startup. Toggling on loads lazily (host stays
lazy — starting Pluto never pays for wasmtime until first
enabled extension is used; bundled UA already works this way).

## 7. Settings

- `about:extensions` page (settings-tab pattern, like
  `about:settings`): full list with search box, per-extension
  detail — name/version/id/source, permissions with the same
  plain-language lines, signer fingerprint, install path,
  enable switch, pin switch, Remove, and "Open popup" when
  `ui` is granted.
- The hamburger menu gains an "Extensions" entry →
  `about:extensions`, and Settings gains an Extensions section
  linking there. One canonical page, two doors.
- Per-extension settings: v1 reuses the guest popup as the
  settings surface (UA Switcher already does this; its
  "OpenPreferences" identity action opens Pluto settings).
  A dedicated guest options page needs a new WIT surface —
  out of scope until Angel/Erin scope it; spec reserves the
  manifest field name `options` so bundles don't squat it.
- Shell prefs additions (all default-empty, old prefs files
  load unchanged): `extensions_disabled: Vec<String>`,
  `extensions_pinned: Vec<String>`. Registry (§8) is the
  install record; prefs are only user toggles, so a hand-deleted
  bundle dir degrades to a stale-id prune, never a crash.

## 8. Data model / host API additions needed

Registry: `<profile>/extensions/registry.toml`, one table per
id: version, source (`bundled|installed|dev`), signer
fingerprint, installed-at, bundle sha256. Written atomically
(tmp + rename), like prefs.

Manifest additions (all optional, backward compatible;
signing payload must include any field that affects trust —
Angel decides payload v2 vs unsigned-cosmetic):
- `icon = "icon.svg"` (bundle-relative, size-capped, symbolic
  recolour only; no remote icons ever).
- `description = "…"` one line for dropdown/settings.
- `options` reserved, unused in v1.

Host API (pluto-ext): `unload(id)`, `loaded_manifests() ->
Vec<ExtensionManifest>` (dropdown needs name/version/perms
without instantiating guests — read manifests from registry
dirs, verify on load), `verify` already exists. Shell
messages: `ToggleExtensionsMenu`, `CloseExtensionsMenu`,
`ToggleExtensionEnabled(id)`, `PinExtension(id, bool)`,
`InstallExtension(path)`, `RemoveExtension(id)`,
`ShowExtensions` (about:extensions). CLI: `ext install`,
`ext remove`, `ext enable|disable`, `ext list` grows
enabled/pinned/source columns.

## 9. Phases

- M1 (shell only, no guest/API change): toggle icon +
  dropdown listing bundled + CLI-loaded extensions, open
  popup, pin/unpin, retire Reader/Tabs text buttons into the
  dropdown. Gate: nav row at 1242px (Joel's screenshot width)
  shows star/UA/toggle/hamburger; menu dismissal parity tests.
- M2 (install): picker + drag-drop + consent + registry +
  remove + enable/disable persistence + `about:extensions`.
  Gate: install Contrast Lab from a copied bundle dir,
  consent shows `ui` only; tampered bundle fails signature
  step by name; remove leaves no dir/registry/pin residue.
- M3 (polish): manifest icon/description, badge on error,
  keyboard shortcut, search on about:extensions, upgrade flow.

Each phase: ask Angel first, Joel/Erin word + Clubhouse
lock/reconcile before push, on-box proof is Joel's screen.

## 10. Open decisions (Joel / Erin / Angel)

1. Puzzle-piece glyph vs planet-with-heart variant for the
   toggle icon.
2. Reader/Tabs text buttons retire in M1, or stay until pins
   ship?
3. Demo-signed bundles: installable with warning (current
   bundled practice) or blocked outside dev load?
4. `Ctrl+Shift+E` free, or another shortcut?
5. Signing-payload v2 for icon/description, or cosmetic-unsigned?
6. Bundled set at M1: UA + Reader + Tabs + Contrast +
   Passphrase all listed, or only UA enabled by default?
