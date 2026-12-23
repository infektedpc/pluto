//! ES module loader (Stage 12 Rec 1).
//!
//! The rquickjs loader API is **synchronous**: `Loader::load` runs
//! inside `Module::evaluate`, during linking — it cannot fetch over
//! the network. So the loader never fetches. The browser's load task
//! pre-fetches the whole import graph **before** the module executes
//! (see `fetch_script` in `pluto-browser::page`, which scans each
//! fetched module with [`scan_module_imports`] and fetches the
//! imports through the normal loader, with the Stage 9 gates —
//! there is no second fetch path), and the sources land in the
//! shared [`ModuleSources`] map. The realm's loader serves from
//! that map and returns a loading error on a cache miss, so a
//! module whose import was never fetched rejects cleanly instead
//! of hanging or poisoning the realm.
//!
//! Resolution is URL-based plus the document import map
//! (record 174): relative (`./`, `../`) and absolute (`/`,
//! `https://…`) specifiers resolve against the importing
//! module's URL, and bare specifiers (`react`) resolve
//! through `<script type="importmap">` when the document
//! provides one — github.com's React modules were the
//! evidence. A bare specifier no map covers rejects with a
//! message saying so. `data:` specifiers resolve to
//! themselves and decode inline (Reddit's shreddit shell
//! ships its bootstrap as `data:text/javascript,…` module
//! scripts; rejecting them left the page blank and, under
//! tok-js, the renderer died on the unresolved graph).
//!
//! Dynamic `import()` goes through the same loader, so a
//! string-literal dynamic import that the pre-fetch scan saw works;
//! a runtime-computed specifier was never pre-fetched, so the
//! loader misses and the dynamic `import()` promise rejects with
//! the loading error. That is the documented M4 limit, not a bug.
//!
//! No bytecode cache lives in the loader, deliberately: QuickJS
//! dedups loaded modules by resolved name per runtime (verified
//! by `probe_engine_dedups_loaded_modules_by_name` — a second
//! entry importing the same URL does not re-run the module body
//! and never calls the loader again), so an import is compiled at
//! most once per realm and a loader-side cache could never get a
//! second hit. The entry-module cache (`TabJs::bytecode`) stays —
//! it serves repeated *explicit* loads of the same entry, which
//! the engine does not dedup for the host.
//!
//! Classic scripts never go through this loader or the bytecode
//! cache: the cache API is module-shaped, and compiling a classic
//! script as a module would change its semantics.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use rquickjs::{
    Ctx, Error, Module,
    loader::{ImportAttributes, Loader, Resolver},
};

/// Pre-fetched module sources, keyed by absolute URL (no fragment).
/// Shared between the browser's load task (writer) and the realm's
/// loader (reader). One instance per navigation: `TabJs::navigate`
/// replaces it, so a dying load task's late inserts land in the old
/// map, never in the new document's.
///
/// Record 174: also carries the document's import map, shared
/// the same way — the load task writes it when it sees
/// `<script type="importmap">`, the realm resolver and the
/// graph pre-fetch read it, so bare specifiers (`react` on
/// github.com) resolve identically in both places.
#[derive(Debug, Clone, Default)]
pub struct ModuleSources {
    inner: Arc<Mutex<HashMap<String, String>>>,
    import_map: Arc<Mutex<Option<ImportMap>>>,
    /// Bumped on every insert / import-map change, so a realm
    /// that syncs sources into its engine (tok-js: define/alias
    /// host calls) can skip re-syncing an unchanged graph.
    generation: Arc<AtomicU64>,
}

impl ModuleSources {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, url: &str, source: String) {
        self.inner.lock().unwrap().insert(url.to_string(), source);
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    /// Monotonic change counter (see the field docs).
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Every pre-fetched `(url, source)` pair, for a realm that
    /// hands the whole graph to its engine up front (tok-js's
    /// `jsModuleDefine`) instead of serving loader callbacks.
    pub fn snapshot(&self) -> Vec<(String, String)> {
        self.inner
            .lock()
            .unwrap()
            .iter()
            .map(|(url, source)| (url.clone(), source.clone()))
            .collect()
    }

    /// Top-level import-map entries as `(specifier, resolved
    /// address)` pairs (empty without a map). Scoped entries are
    /// not included: an engine alias table is unscoped, so the
    /// tok-js realm honours top-level exact mappings only and
    /// scoped/prefix mappings stay a QuickJS-deopt gap.
    pub fn import_map_entries(&self) -> Vec<(String, String)> {
        self.import_map
            .lock()
            .unwrap()
            .as_ref()
            .map(|map| map.imports.clone())
            .unwrap_or_default()
    }

    pub fn get(&self, url: &str) -> Option<String> {
        self.inner.lock().unwrap().get(url).cloned()
    }

    pub fn contains(&self, url: &str) -> bool {
        self.inner.lock().unwrap().contains_key(url)
    }

    pub fn len(&self) -> usize {
        self.inner.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Install (or merge into) the document import map.
    /// Multiple `<script type="importmap">` elements merge,
    /// later entries winning per key, as browsers do.
    pub fn add_import_map(&self, map: ImportMap) {
        let mut slot = self.import_map.lock().unwrap();
        match slot.as_mut() {
            Some(existing) => existing.merge(map),
            None => *slot = Some(map),
        }
        drop(slot);
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    pub fn has_import_map(&self) -> bool {
        self.import_map.lock().unwrap().is_some()
    }

    /// Resolve a specifier the way this document does: import
    /// map first (bare and URL-like specifiers alike), then
    /// plain URL resolution. The pre-fetch and the realm
    /// resolver both call this, so they cannot disagree.
    pub fn resolve_specifier(&self, base: &str, spec: &str) -> Result<String, String> {
        if let Some(map) = self.import_map.lock().unwrap().as_ref()
            && let Some(resolved) = map.resolve(spec.trim(), base)
        {
            return Ok(resolved);
        }
        resolve_module_specifier(base, spec)
    }
}

/// A parsed import map (record 174): `imports` plus `scopes`,
/// addresses already resolved absolute against the document
/// base URL. Entries are kept longest-key-first so prefix
/// matching is a linear scan in spec order.
#[derive(Debug, Clone, Default)]
pub struct ImportMap {
    imports: Vec<(String, String)>,
    scopes: Vec<(String, Vec<(String, String)>)>,
}

impl ImportMap {
    /// Parse import-map JSON against the document base URL.
    /// Invalid entries (non-string address, unresolvable
    /// address, trailing-slash key with non-slash address)
    /// are skipped, not fatal — one bad entry must not kill
    /// the whole map. A wholly invalid document is an error.
    pub fn parse(json: &str, base_url: &str) -> Result<Self, String> {
        let value: serde_json::Value =
            serde_json::from_str(json).map_err(|e| format!("import map JSON: {e}"))?;
        let object = value
            .as_object()
            .ok_or_else(|| "import map is not a JSON object".to_string())?;
        let mut map = ImportMap::default();
        if let Some(imports) = object.get("imports") {
            map.imports = parse_specifier_map(imports, base_url);
        }
        if let Some(scopes) = object.get("scopes").and_then(|s| s.as_object()) {
            for (scope, entries) in scopes {
                let Some(scope_url) = resolve_address(base_url, scope) else {
                    continue;
                };
                map.scopes
                    .push((scope_url, parse_specifier_map(entries, base_url)));
            }
            map.scopes
                .sort_by_key(|(scope, _)| std::cmp::Reverse(scope.len()));
        }
        Ok(map)
    }

    fn merge(&mut self, other: ImportMap) {
        for (key, address) in other.imports {
            self.imports.retain(|(k, _)| k != &key);
            self.imports.push((key, address));
        }
        self.imports
            .sort_by_key(|(key, _)| std::cmp::Reverse(key.len()));
        for (scope, entries) in other.scopes {
            match self.scopes.iter_mut().find(|(s, _)| s == &scope) {
                Some((_, existing)) => {
                    for (key, address) in entries {
                        existing.retain(|(k, _)| k != &key);
                        existing.push((key, address));
                    }
                    existing.sort_by_key(|(key, _)| std::cmp::Reverse(key.len()));
                }
                None => self.scopes.push((scope, entries)),
            }
        }
        self.scopes
            .sort_by_key(|(scope, _)| std::cmp::Reverse(scope.len()));
    }

    /// Resolve `spec` imported from `referrer`, or `None` when
    /// the map does not cover it. Scopes whose URL prefixes
    /// the referrer win over top-level imports, longest scope
    /// first. URL-like specifiers are normalized against the
    /// referrer before matching, per spec.
    pub fn resolve(&self, spec: &str, referrer: &str) -> Option<String> {
        let normalized = if is_bare_specifier(spec) {
            spec.to_string()
        } else {
            resolve_module_specifier(referrer, spec).ok()?
        };
        for (scope, entries) in &self.scopes {
            if referrer.starts_with(scope.as_str())
                && let Some(resolved) = match_entries(entries, &normalized)
            {
                return Some(resolved);
            }
        }
        match_entries(&self.imports, &normalized)
    }
}

fn match_entries(entries: &[(String, String)], spec: &str) -> Option<String> {
    for (key, address) in entries {
        if key == spec {
            return Some(address.clone());
        }
        if key.ends_with('/')
            && let Some(rest) = spec.strip_prefix(key.as_str())
        {
            return Some(format!("{address}{rest}"));
        }
    }
    None
}

fn resolve_address(base_url: &str, address: &str) -> Option<String> {
    let base = url::Url::parse(base_url).ok()?;
    let mut joined = base.join(address).ok()?;
    joined.set_fragment(None);
    Some(joined.to_string())
}

fn parse_specifier_map(value: &serde_json::Value, base_url: &str) -> Vec<(String, String)> {
    let Some(object) = value.as_object() else {
        return Vec::new();
    };
    let mut entries: Vec<(String, String)> = Vec::new();
    for (key, address) in object {
        let Some(address) = address.as_str() else {
            continue;
        };
        // A trailing-slash key is a prefix mapping; its
        // address must also end in `/` or the mapping is
        // invalid and skipped (spec).
        if key.ends_with('/') && !address.ends_with('/') {
            continue;
        }
        let Some(resolved) = resolve_address(base_url, address) else {
            continue;
        };
        // URL-like keys normalize against the base too.
        let key = if is_bare_specifier(key) {
            key.clone()
        } else {
            resolve_address(base_url, key).unwrap_or_else(|| key.clone())
        };
        entries.push((key, resolved));
    }
    entries.sort_by_key(|(key, _)| std::cmp::Reverse(key.len()));
    entries
}

/// True when `spec` is a bare specifier: no scheme, not relative
/// (`./`, `../`), not root-absolute (`/`), not scheme-relative
/// (`//`). Bare specifiers resolve only through an import map,
/// which M4 does not have.
pub fn is_bare_specifier(spec: &str) -> bool {
    let spec = spec.trim();
    if spec.is_empty() {
        return true;
    }
    if spec.starts_with("./") || spec.starts_with("../") || spec.starts_with('/') {
        return false;
    }
    if spec.contains("://") || spec.starts_with("//") {
        return false;
    }
    // A scheme (`https:foo`, `blob:…`) without `//` is absolute.
    if let Some(colon) = spec.find(':') {
        let scheme = &spec[..colon];
        if !scheme.is_empty()
            && scheme
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.')
        {
            return false;
        }
    }
    true
}

/// Resolve one import specifier against the importing module's URL
/// (the same resolution the pre-fetch and the loader's resolver
/// both use, so they can never disagree). Returns the absolute URL
/// with the fragment stripped (two spellings that differ only by
/// fragment are the same module).
pub fn resolve_module_specifier(base: &str, spec: &str) -> Result<String, String> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Err("empty module specifier".to_string());
    }
    if is_bare_specifier(spec) {
        return Err(format!(
            "bare module specifier '{spec}' is not in the document import map"
        ));
    }
    if spec.starts_with("data:") {
        // A data: module carries its source in the specifier;
        // it is its own resolved name (identity = exact URL,
        // as browsers dedup data: modules by URL). Decoding
        // happens in the loader / graph walk, never network.
        return Ok(spec.to_string());
    }
    if let Ok(base_url) = url::Url::parse(base) {
        return base_url
            .join(spec)
            .map(|mut u| {
                u.set_fragment(None);
                u.to_string()
            })
            .map_err(|e| {
                format!("cannot resolve module specifier '{spec}' against '{base}': {e}")
            });
    }
    // Unparseable base (e.g. `about:blank`): the same naive join
    // the preload scanner uses, then strip the fragment.
    let mut joined = pluto_html::resolve_url(base, spec);
    if let Some(i) = joined.find('#') {
        joined.truncate(i);
    }
    Ok(joined)
}

/// Decode a `data:` module specifier to its source text.
/// Percent-encoded and `;base64` forms; `None` when the
/// specifier is not a well-formed data: URL. Shared by the
/// loader (cache-miss decode) and the graph pre-fetch
/// (inline insert, no network).
pub fn decode_data_module(spec: &str) -> Option<String> {
    let rest = spec.trim().strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    let bytes = if meta
        .split(';')
        .any(|p| p.eq_ignore_ascii_case("base64"))
    {
        let mut out = Vec::new();
        let mut acc: u32 = 0;
        let mut nbits = 0;
        for c in data.chars() {
            let v = match c {
                'A'..='Z' => c as u32 - 'A' as u32,
                'a'..='z' => c as u32 - 'a' as u32 + 26,
                '0'..='9' => c as u32 - '0' as u32 + 52,
                '+' => 62,
                '/' => 63,
                '=' => break,
                c if c.is_whitespace() => continue,
                _ => return None,
            };
            acc = (acc << 6) | v;
            nbits += 6;
            if nbits >= 8 {
                nbits -= 8;
                out.push((acc >> nbits) as u8);
            }
        }
        out
    } else {
        let bytes = data.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' && i + 2 < bytes.len() {
                if let Ok(v) =
                    u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?, 16)
                {
                    out.push(v);
                    i += 3;
                    continue;
                }
            }
            out.push(bytes[i]);
            i += 1;
        }
        out
    };
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Scan JS source for module specifiers, in order, deduped:
/// static `import … from '…'`, side-effect `import '…'`,
/// `export … from '…'`, and string-literal dynamic `import('…')`.
/// A comment / string / template-literal aware walk — an `import`
/// inside a string, a comment, or a template literal (outside
/// `${…}`) is not a specifier. A dynamic `import()` with a
/// non-literal argument is ignored (it cannot be pre-fetched).
/// Bare specifiers are returned as written; the caller decides
/// what to do with them (the pre-fetch skips them, the resolver
/// rejects them).
pub fn scan_module_imports(source: &str) -> Vec<String> {
    let bytes = source.as_bytes();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0usize;

    // Frames: code (with its own brace depth, so a `}` at depth 0
    // closes the enclosing template interpolation) and template
    // bodies (only backtick / `${` / escapes are significant).
    enum Frame {
        Code { brace_depth: usize },
        Template,
    }
    let mut frames: Vec<Frame> = vec![Frame::Code { brace_depth: 0 }];

    // Read one string literal starting at `i` (quote already
    // checked); returns its contents and the index just past the
    // closing quote. `None` when unterminated. Slices the original
    // source, so non-ASCII stays intact.
    fn scan_string(source: &str, mut i: usize, quote: u8) -> Option<(String, usize)> {
        let bytes = source.as_bytes();
        let start = i + 1;
        i += 1; // opening quote
        while i < bytes.len() {
            match bytes[i] {
                b'\\' => i += 2, // escaped char never closes the string
                b if b == quote => return Some((source[start..i].to_string(), i + 1)),
                _ => i += 1,
            }
        }
        None
    }

    // At `i`, read an identifier; returns (ident, next_i).
    fn read_ident(bytes: &[u8], mut i: usize) -> (String, usize) {
        let mut s = String::new();
        while i < bytes.len() {
            let b = bytes[i];
            if b.is_ascii_alphanumeric() || b == b'_' || b == b'$' {
                s.push(b as char);
                i += 1;
            } else {
                break;
            }
        }
        (s, i)
    }

    // Skip whitespace and comments from `i`; returns the next
    // significant index.
    fn skip_ws_comments(bytes: &[u8], mut i: usize) -> usize {
        loop {
            while i < bytes.len() && (bytes[i] as char).is_whitespace() {
                i += 1;
            }
            if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
            } else {
                break;
            }
        }
        i
    }

    // After `import` / `export`, scan forward for `from 'spec'`
    // (or a bare string literal right after `import`); returns the
    // specifier when found. `import.meta` and `export default …`
    // yield nothing.
    fn scan_from_spec(source: &str, mut i: usize, after_import: bool) -> Option<(String, usize)> {
        let bytes = source.as_bytes();
        i = skip_ws_comments(bytes, i);
        if after_import && i < bytes.len() && (bytes[i] == b'\'' || bytes[i] == b'"') {
            // Side-effect import: `import 'spec'`.
            return scan_string(source, i, bytes[i]);
        }
        loop {
            i = skip_ws_comments(bytes, i);
            if i >= bytes.len() || bytes[i] == b';' {
                return None;
            }
            if bytes[i] == b'\'' || bytes[i] == b'"' {
                return None;
            }
            if bytes[i] == b'{' {
                // Binding list: skip to the matching `}`.
                let mut depth = 0usize;
                while i < bytes.len() {
                    match bytes[i] {
                        b'{' => depth += 1,
                        b'}' => {
                            depth -= 1;
                            if depth == 0 {
                                i += 1;
                                break;
                            }
                        }
                        b'\'' | b'"' => {
                            let q = bytes[i];
                            match scan_string(source, i, q) {
                                Some((_, next)) => i = next,
                                None => return None,
                            }
                            continue;
                        }
                        _ => {}
                    }
                    i += 1;
                }
                continue;
            }
            let (ident, next) = read_ident(bytes, i);
            if ident == "from" {
                let j = skip_ws_comments(bytes, next);
                if j < bytes.len() && (bytes[j] == b'\'' || bytes[j] == b'"') {
                    return scan_string(source, j, bytes[j]);
                }
                return None;
            }
            if ident.is_empty() {
                i += 1;
            } else {
                i = next;
            }
        }
    }

    while i < bytes.len() {
        if let Some(Frame::Template) = frames.last() {
            match bytes[i] {
                b'\\' => i += 2,
                b'`' => {
                    frames.pop();
                    i += 1;
                }
                b'$' if i + 1 < bytes.len() && bytes[i + 1] == b'{' => {
                    frames.push(Frame::Code { brace_depth: 0 });
                    i += 2;
                }
                _ => i += 1,
            }
            continue;
        }
        // Top frame is Code.
        let b = bytes[i];
        match b {
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
            }
            b'\'' | b'"' => match scan_string(source, i, b) {
                Some((_, next)) => i = next,
                None => break,
            },
            b'`' => {
                frames.push(Frame::Template);
                i += 1;
            }
            b'{' => {
                if let Some(Frame::Code { brace_depth }) = frames.last_mut() {
                    *brace_depth += 1;
                }
                i += 1;
            }
            b'}' => {
                let mut close_interpolation = false;
                if let Some(Frame::Code { brace_depth }) = frames.last_mut() {
                    if *brace_depth > 0 {
                        *brace_depth -= 1;
                    } else {
                        close_interpolation = true;
                    }
                }
                if close_interpolation && frames.len() > 1 {
                    // Closes the `${…}` of the template below. A
                    // stray `}` at the top level (invalid code) is
                    // ignored — the scanner never panics on it.
                    frames.pop();
                }
                i += 1;
            }
            _ if b.is_ascii_alphabetic() || b == b'_' || b == b'$' => {
                let (ident, next) = read_ident(bytes, i);
                if ident == "import" || ident == "export" {
                    let is_import = ident == "import";
                    let mut j = skip_ws_comments(bytes, next);
                    if is_import && j < bytes.len() && bytes[j] == b'(' {
                        // Dynamic import(): only a string literal
                        // can be pre-fetched.
                        j = skip_ws_comments(bytes, j + 1);
                        if j < bytes.len()
                            && (bytes[j] == b'\'' || bytes[j] == b'"')
                            && let Some((spec, after)) = scan_string(source, j, bytes[j])
                        {
                            push_spec(&mut out, spec);
                            i = after;
                            continue;
                        }
                        i = next;
                        continue;
                    }
                    if let Some((spec, after)) = scan_from_spec(source, next, is_import) {
                        push_spec(&mut out, spec);
                        i = after;
                        continue;
                    }
                    i = next;
                } else {
                    i = next;
                }
            }
            _ => i += 1,
        }
    }
    out
}

fn push_spec(out: &mut Vec<String>, spec: String) {
    if !spec.trim().is_empty() && !out.contains(&spec) {
        out.push(spec);
    }
}

/// The module resolver (record 174: import-map aware — it
/// holds the same [`ModuleSources`] the loader serves from,
/// so a bare specifier the document's import map covers
/// resolves to the mapped URL; uncovered bare specifiers
/// still reject with the reason).
pub struct PlutoResolver {
    sources: ModuleSources,
}

impl PlutoResolver {
    pub fn new(sources: ModuleSources) -> Self {
        Self { sources }
    }
}

impl Resolver for PlutoResolver {
    fn resolve<'js>(
        &mut self,
        _ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<String> {
        self.sources
            .resolve_specifier(base, name)
            .map_err(|msg| Error::new_resolving_message(base, name, msg))
    }
}

/// The module loader: serves pre-fetched sources from
/// [`ModuleSources`], compiling from source with
/// `Module::declare`. A miss is a loading error — the importing
/// module rejects, the realm lives. No bytecode cache (see the
/// module docs: the engine dedups loaded modules per runtime, so
/// a loader-side cache could never hit twice).
pub struct PlutoLoader {
    sources: ModuleSources,
}

impl PlutoLoader {
    pub fn new(sources: ModuleSources) -> Self {
        Self { sources }
    }
}

impl Loader for PlutoLoader {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<Module<'js, rquickjs::module::Declared>> {
        if let Some(attrs) = &attributes
            && let Ok(Some(t)) = attrs.get_type()
            && t != "javascript"
        {
            return Err(Error::new_loading_message(
                name,
                format!(
                    "import attribute type '{t}' is not supported in M4 (only JavaScript modules)"
                ),
            ));
        }
        // data: modules decode inline on a store miss — the
        // source is in the name, so a runtime-computed
        // import('data:…') works without pre-fetch too.
        let Some(source) = self
            .sources
            .get(name)
            .or_else(|| decode_data_module(name))
        else {
            return Err(Error::new_loading_message(
                name,
                "module was not pre-fetched (its import was never seen by the loader, or its fetch failed)",
            ));
        };
        crate::realm::declare_module_with_meta(ctx.clone(), name, source.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_static_imports() {
        let src = r#"
            import def from './def.mjs';
            import { a, b as c } from "../lib/util.js";
            import * as ns from '/abs.mjs';
            import './side.mjs';
            export { x } from './x.mjs';
            export * from "https://example.com/y.mjs";
        "#;
        assert_eq!(
            scan_module_imports(src),
            vec![
                "./def.mjs",
                "../lib/util.js",
                "/abs.mjs",
                "./side.mjs",
                "./x.mjs",
                "https://example.com/y.mjs",
            ]
        );
    }

    #[test]
    fn scan_ignores_imports_in_strings_and_comments() {
        let src = r#"
            // import './not-real.mjs';
            /* import { q } from './also-not.mjs'; */
            const s = "import './string.mjs'";
            const t = 'export { z } from "./string2.mjs"';
            const u = `import './template.mjs'`;
            import './real.mjs';
        "#;
        assert_eq!(scan_module_imports(src), vec!["./real.mjs"]);
    }

    #[test]
    fn scan_dynamic_import_literal_only() {
        let src = r#"
            const a = await import('./chunk.mjs');
            const name = './computed.mjs';
            const b = await import(name);
            const c = await import(`./tpl-${name}.mjs`);
        "#;
        assert_eq!(scan_module_imports(src), vec!["./chunk.mjs"]);
    }

    #[test]
    fn scan_template_interpolation_import_is_found() {
        // An import inside `${…}` is live code, not template text.
        let src = "const s = `prefix ${import('./live.mjs')} suffix`;";
        assert_eq!(scan_module_imports(src), vec!["./live.mjs"]);
    }

    #[test]
    fn scan_dedups_and_keeps_order() {
        let src = "import './a.mjs'; import './b.mjs'; import './a.mjs';";
        assert_eq!(scan_module_imports(src), vec!["./a.mjs", "./b.mjs"]);
    }

    #[test]
    fn resolve_relative_and_absolute() {
        assert_eq!(
            resolve_module_specifier("https://example.com/app/main.mjs", "./util.mjs"),
            Ok("https://example.com/app/util.mjs".to_string())
        );
        assert_eq!(
            resolve_module_specifier("https://example.com/app/main.mjs", "../shared.mjs"),
            Ok("https://example.com/shared.mjs".to_string())
        );
        assert_eq!(
            resolve_module_specifier("https://example.com/app/main.mjs", "/root.mjs"),
            Ok("https://example.com/root.mjs".to_string())
        );
        assert_eq!(
            resolve_module_specifier(
                "https://example.com/app/main.mjs",
                "https://cdn.example.com/lib.mjs"
            ),
            Ok("https://cdn.example.com/lib.mjs".to_string())
        );
        assert_eq!(
            resolve_module_specifier("https://example.com/app/main.mjs", "./frag.mjs#section"),
            Ok("https://example.com/app/frag.mjs".to_string())
        );
    }

    #[test]
    fn resolve_rejects_bare_and_data() {
        assert!(
            resolve_module_specifier("https://example.com/main.mjs", "lodash")
                .unwrap_err()
                .contains("import map")
        );
        // data: modules resolve to themselves and decode
        // inline (Reddit shreddit bootstrap shape).
        assert_eq!(
            resolve_module_specifier(
                "https://example.com/main.mjs",
                "data:text/javascript,export default 1"
            ),
            Ok("data:text/javascript,export default 1".to_string())
        );
        assert_eq!(
            decode_data_module("data:text/javascript,export%20default%201").as_deref(),
            Some("export default 1")
        );
        assert_eq!(
            decode_data_module("data:text/javascript;base64,ZXhwb3J0IGRlZmF1bHQgMQ==")
                .as_deref(),
            Some("export default 1")
        );
        assert_eq!(decode_data_module("https://example.com/x.mjs"), None);
        assert!(is_bare_specifier("react"));
        assert!(is_bare_specifier("@scope/pkg"));
        assert!(!is_bare_specifier("./rel.mjs"));
        assert!(!is_bare_specifier("https://example.com/a.mjs"));
    }

    /// Record 174: import maps — bare specifiers, prefix
    /// mappings, scopes, relative addresses, invalid entries
    /// skipped, and the realm resolver honouring the map
    /// (github.com's `react` shape).
    #[test]
    fn record174_import_map_resolves_bare_and_scoped() {
        let map = ImportMap::parse(
            r#"{
              "imports": {
                "react": "https://cdn.example.com/react.js",
                "react-dom/": "https://cdn.example.com/react-dom/",
                "local": "./vendor/local.js",
                "bad/": "https://cdn.example.com/no-slash",
                "num": 42
              },
              "scopes": {
                "https://example.com/app/": {
                  "react": "https://cdn.example.com/react-app.js"
                }
              }
            }"#,
            "https://example.com/index.html",
        )
        .unwrap();
        assert_eq!(
            map.resolve("react", "https://example.com/main.mjs")
                .as_deref(),
            Some("https://cdn.example.com/react.js")
        );
        assert_eq!(
            map.resolve("react", "https://example.com/app/main.mjs")
                .as_deref(),
            Some("https://cdn.example.com/react-app.js"),
            "scope wins over top-level"
        );
        assert_eq!(
            map.resolve("react-dom/client", "https://example.com/main.mjs")
                .as_deref(),
            Some("https://cdn.example.com/react-dom/client"),
            "trailing-slash prefix mapping"
        );
        assert_eq!(
            map.resolve("local", "https://example.com/main.mjs")
                .as_deref(),
            Some("https://example.com/vendor/local.js"),
            "relative address resolves against document base"
        );
        assert_eq!(map.resolve("bad/x", "https://example.com/main.mjs"), None);
        assert_eq!(map.resolve("num", "https://example.com/main.mjs"), None);
        assert_eq!(
            map.resolve("unmapped", "https://example.com/main.mjs"),
            None
        );
        assert!(ImportMap::parse("not json", "https://example.com/").is_err());
    }

    #[test]
    fn record174_realm_resolver_honours_import_map() {
        use crate::engine::{EvalKind, JsEngine, JsValue};
        use crate::realm::{RealmConfig, TabRealm};
        let mut realm = TabRealm::new(&RealmConfig::default()).unwrap();
        let sources = ModuleSources::new();
        sources.add_import_map(
            ImportMap::parse(
                r#"{"imports":{"react":"https://cdn.example.com/react.js"}}"#,
                "https://example.com/",
            )
            .unwrap(),
        );
        sources.insert(
            "https://cdn.example.com/react.js",
            "export const version = '19';".to_string(),
        );
        realm.install_module_loader(sources).unwrap();
        realm
            .eval(
                EvalKind::Module,
                "import { version } from 'react'; globalThis.__v = version;",
                "https://example.com/main.mjs",
            )
            .unwrap();
        assert_eq!(
            realm
                .eval(EvalKind::Classic, "globalThis.__v", "read.js")
                .unwrap(),
            JsValue::String("19".to_string())
        );
    }

    /// QuickJS dedups loaded modules by resolved name per runtime:
    /// a second, differently-named entry importing the same URL
    /// does NOT re-run the module body and never calls the loader
    /// again. This is why the loader has no bytecode cache — an
    /// import is compiled at most once per realm, so a loader-side
    /// cache could never get a second hit.
    #[test]
    fn engine_dedups_loaded_modules_by_name() {
        use crate::engine::{EvalKind, JsEngine, JsValue};
        use crate::realm::{RealmConfig, TabRealm};
        let mut realm = TabRealm::new(&RealmConfig::default()).unwrap();
        let sources = ModuleSources::new();
        sources.insert(
            "https://example.com/util.mjs",
            "globalThis.__util_runs = (globalThis.__util_runs || 0) + 1; export const x = 3;"
                .to_string(),
        );
        realm.install_module_loader(sources).unwrap();
        realm
            .eval(
                EvalKind::Module,
                "import { x } from './util.mjs'; globalThis.__v = x;",
                "https://example.com/main1.mjs",
            )
            .unwrap();
        assert_eq!(
            realm
                .eval(EvalKind::Classic, "globalThis.__util_runs", "read.js")
                .unwrap(),
            JsValue::Number(1.0)
        );
        realm
            .eval(
                EvalKind::Module,
                "import { x } from './util.mjs'; globalThis.__w = x;",
                "https://example.com/main2.mjs",
            )
            .unwrap();
        assert_eq!(
            realm
                .eval(EvalKind::Classic, "globalThis.__util_runs", "read.js")
                .unwrap(),
            JsValue::Number(1.0),
            "import body must run exactly once per realm"
        );
    }
}
