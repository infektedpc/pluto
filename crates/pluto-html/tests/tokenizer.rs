//! html5lib-tests tokenizer corpus, run through `pluto-html`'s
//! `Tokenizer` directly.
//!
//! Corpus: `crates/pluto-html/tests-data-tokenizer/*.test` — 13 files,
//! 6,824 tests, fetched 2026-12-04 from the archived
//! `html5lib/html5lib-tests` repo (`tokenizer/*.test`, JSON format)
//! via the sandbox egress proxy. Same vendoring story as the
//! tree-construction `.dat` files in `tests-data/`.
//!
//! Format per test: `description`, `input`, `output` (token list),
//! optional `initialStates` (run once per state), `lastStartTag`,
//! `doubleEscaped` (input needs one more JSON unescape), `errors`
//! (expected parse errors, `{code, line, col}`).
//!
//! Comparison normalises two things:
//! * adjacent `Character` tokens are merged on both sides (the
//!   corpus merges runs; Pluto may split a run at a `<` that turns
//!   out to be literal text);
//! * a `ProcessingInstruction` expectation is satisfied by Pluto's
//!   bogus-comment token `<?target data?>` — the spec tokenises
//!   `<?…>` as a bogus comment; the corpus's PI token is html5lib's
//!   own type, and the tree layer already converts it at
//!   serialisation (processing-instructions.dat 124/124).
//!
//! Parse-error *counts* are reported separately (Pluto's error
//! strings are human-readable, not spec codes) and do not fail a
//! test on their own.
//!
//! Known misses (3, all stale-corpus, not Pluto bugs):
//! * `xmlViolation` "Non-XML character": the corpus replaces the
//!   noncharacter U+FFFF with U+FFFD, but the current spec emits it
//!   as-is in data state (and `entities.rs` documents noncharacters
//!   as returned as-is; the tree corpus agrees).
//! * `xmlViolation` "Non-XML space": the corpus turns U+000C into a
//!   space; the current spec passes form feed through data state
//!   unchanged.
//! * `xmlViolation` "Double hyphen in comment": the corpus splits
//!   `--` into `- -` inside a comment; the current spec (and the
//!   WPT tree corpus `comments01.dat`, which passes) keeps `--`.
//!
//! Run with `cargo test -p pluto-html --test tokenizer -- --nocapture`
//! to see the per-file table.

use pluto_html::tokenizer::{ContentModel, TagToken, Token, Tokenizer};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// One corpus test case.
struct TokTest {
    description: String,
    input: String,
    output: Vec<Value>,
    initial_states: Vec<String>,
    last_start_tag: Option<String>,
    errors: usize,
}

/// Second-round unescape of `\uHHHH` sequences (the README's
/// `doubleEscaped` rule, applied to every test: the generated
/// `test3.test` matrix writes its `\uXXXX` escapes doubled in the
/// file but carries no flag — the `errors` field proves the decoded
/// reading, e.g. `unexpected-null-character` for `<\u0000`).
/// Only `\uHHHH` sequences are decoded (surrogate pairs combined,
/// lone surrogates become U+FFFD); every other backslash sequence
/// is left untouched.
fn unescape_u_sequences(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\\' && i + 1 < chars.len() && chars[i + 1] == 'u' {
            let hex: String = chars[i + 2..].iter().take(4).collect();
            if hex.len() == 4 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
                let cp = u32::from_str_radix(&hex, 16).unwrap_or(0xFFFD);
                i += 6;
                // Combine a surrogate pair.
                if (0xD800..0xDC00).contains(&cp)
                    && i + 1 < chars.len()
                    && chars[i] == '\\'
                    && chars[i + 1] == 'u'
                {
                    let hex2: String = chars[i + 2..].iter().take(4).collect();
                    if hex2.len() == 4 && hex2.chars().all(|c| c.is_ascii_hexdigit()) {
                        let cp2 = u32::from_str_radix(&hex2, 16).unwrap_or(0xFFFD);
                        if (0xDC00..0xE000).contains(&cp2) {
                            let combined =
                                0x10000 + ((cp - 0xD800) << 10) + (cp2 - 0xDC00);
                            if let Some(c) = char::from_u32(combined) {
                                out.push(c);
                                i += 6;
                                continue;
                            }
                        }
                    }
                }
                match char::from_u32(cp) {
                    Some(c) => out.push(c),
                    None => out.push('\u{FFFD}'),
                }
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Recursively double-unescape every string in a JSON value.
fn unescape_value(v: &Value) -> Value {
    match v {
        Value::String(s) => Value::String(unescape_u_sequences(s)),
        Value::Array(a) => Value::Array(a.iter().map(unescape_value).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, v)| (unescape_u_sequences(k), unescape_value(v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn load_tests(path: &Path) -> Vec<TokTest> {
    let raw = std::fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let text = String::from_utf8_lossy(&raw);
    let doc: Value = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("parse {}: {e}", path.display()));
    let list: &Vec<Value> = if let Some(t) = doc.get("tests").and_then(|v| v.as_array()) {
        t
    } else {
        // xmlViolation.test uses a differently-named top-level key.
        doc.as_object()
            .and_then(|o| o.values().find_map(|v| v.as_array()))
            .unwrap_or_else(|| panic!("no test list in {}", path.display()))
    };
    let mut out = Vec::new();
    for t in list {
        let Some(obj) = t.as_object() else { continue };
        let mut input = obj
            .get("input")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        // Second-round `\uHHHH` unescape (see `unescape_u_sequences`).
        // The README ties this to `doubleEscaped`, but the generated
        // matrix files carry their escapes doubled without the flag,
        // so it is applied unconditionally.
        input = unescape_u_sequences(&input);
        out.push(TokTest {
            description: obj
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            input,
            output: obj
                .get("output")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().map(unescape_value).collect())
                .unwrap_or_default(),
            initial_states: obj
                .get("initialStates")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
            last_start_tag: obj
                .get("lastStartTag")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            errors: obj
                .get("errors")
                .and_then(|v| v.as_array())
                .map(|a| a.len())
                .unwrap_or(0),
        });
    }
    out
}

/// Convert one Pluto token to the corpus JSON shape. Adjacent
/// Character tokens are merged by the caller.
fn token_to_value(tok: &Token) -> Value {
    match tok {
        Token::Doctype {
            name,
            public_id,
            system_id,
            force_quirks,
        } => Value::Array(vec![
            Value::String("DOCTYPE".to_string()),
            name.clone().map(Value::String).unwrap_or(Value::Null),
            public_id.clone().map(Value::String).unwrap_or(Value::Null),
            system_id.clone().map(Value::String).unwrap_or(Value::Null),
            Value::Bool(!force_quirks),
        ]),
        Token::StartTag(tag) => {
            let mut attrs = BTreeMap::new();
            for (k, v) in &tag.attrs {
                // First occurrence wins (spec); duplicates collapse.
                attrs.entry(k.clone()).or_insert_with(|| v.clone());
            }
            let mut arr = vec![
                Value::String("StartTag".to_string()),
                Value::String(tag.name.clone()),
                Value::Object(attrs.into_iter().map(|(k, v)| (k, Value::String(v))).collect()),
            ];
            if tag.self_closing {
                arr.push(Value::Bool(true));
            }
            Value::Array(arr)
        }
        Token::EndTag(tag) => Value::Array(vec![
            Value::String("EndTag".to_string()),
            Value::String(tag.name.clone()),
        ]),
        Token::Comment(data) => Value::Array(vec![
            Value::String("Comment".to_string()),
            Value::String(data.clone()),
        ]),
        Token::Character(text) => Value::Array(vec![
            Value::String("Character".to_string()),
            Value::String(text.clone()),
        ]),
        Token::Eof => Value::String("<EOF>".to_string()),
    }
}

/// Merge adjacent Character tokens (both sides use the merged form).
fn merge_characters(tokens: Vec<Value>) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for tok in tokens {
        let is_char = tok
            .as_array()
            .and_then(|a| a.first())
            .and_then(|v| v.as_str())
            == Some("Character");
        if is_char && let Some(last) = out.last_mut() {
            let last_is_char = last
                .as_array()
                .and_then(|a| a.first())
                .and_then(|v| v.as_str())
                == Some("Character");
            if last_is_char {
                let text = tok.as_array().unwrap()[1].as_str().unwrap().to_string();
                let last_arr = last.as_array_mut().unwrap();
                let prev = last_arr[1].as_str().unwrap().to_string();
                last_arr[1] = Value::String(format!("{prev}{text}"));
                continue;
            }
        }
        out.push(tok);
    }
    out
}

/// A bogus comment `<?target data?>` satisfies a ProcessingInstruction
/// expectation (see the module docs). Returns true when the got token
/// matches the expected PI token under that mapping.
fn comment_matches_pi(got: &Value, expected: &Value) -> bool {
    let Some(got_arr) = got.as_array() else { return false };
    if got_arr.first().and_then(|v| v.as_str()) != Some("Comment") {
        return false;
    }
    let Some(exp_arr) = expected.as_array() else { return false };
    if exp_arr.first().and_then(|v| v.as_str()) != Some("ProcessingInstruction") {
        return false;
    }
    let Some(data) = got_arr.get(1).and_then(|v| v.as_str()) else { return false };
    let Some(inner) = data.strip_prefix('?') else { return false };
    let core = inner.strip_suffix('?').unwrap_or(inner);
    let (target, rest) = match core.find(|c: char| c.is_whitespace() || c == '?') {
        Some(i) => (&core[..i], core[i..].trim_start()),
        None => (core, ""),
    };
    let valid_target = !target.is_empty()
        && !target.to_ascii_lowercase().starts_with("xml")
        && target
            .chars()
            .next()
            .map(|c| c.is_ascii_alphabetic() || c == '_')
            .unwrap_or(false)
        && target
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
    if !valid_target {
        return false;
    }
    let exp_target = exp_arr.get(1).and_then(|v| v.as_str()).unwrap_or("");
    let exp_data = exp_arr.get(2).and_then(|v| v.as_str()).unwrap_or("");
    target == exp_target && rest == exp_data
}

fn tokens_match(got: &[Value], expected: &[Value]) -> bool {
    if got.len() != expected.len() {
        return false;
    }
    got.iter()
        .zip(expected.iter())
        .all(|(g, e)| g == e || comment_matches_pi(g, e))
}

fn run_one(test: &TokTest, state: Option<&str>) -> (Vec<Value>, usize) {
    let mut tz = Tokenizer::new();
    let tag = test.last_start_tag.as_deref();
    match state {
        None | Some("Data state") => {}
        Some("PLAINTEXT state") => {
            tz.set_initial_state(Some(ContentModel::PlainText), tag, false);
        }
        Some("RCDATA state") => {
            tz.set_initial_state(Some(ContentModel::Rcdata), tag, false);
        }
        Some("RAWTEXT state") => {
            tz.set_initial_state(Some(ContentModel::RawText), tag, false);
        }
        Some("Script data state") => {
            tz.set_initial_state(Some(ContentModel::ScriptData), tag, false);
        }
        Some("CDATA section state") => {
            tz.set_initial_state(None, None, true);
        }
        Some(other) => panic!("unknown initial state {other:?}"),
    }
    tz.feed_str(&test.input);
    tz.set_eof();
    let mut tokens = Vec::new();
    loop {
        match tz.next_token() {
            Some(Token::Eof) | None => break,
            Some(tok) => tokens.push(token_to_value(&tok)),
        }
    }
    (merge_characters(tokens), tz.parse_errors)
}

#[derive(Default)]
struct FileResult {
    file: String,
    passed: usize,
    failed: usize,
    /// (description, expected excerpt, got excerpt)
    failures: Vec<(String, Vec<Value>, Vec<Value>)>,
    error_count_mismatch: usize,
}

fn run_file(path: &Path) -> FileResult {
    let tests = load_tests(path);
    let mut result = FileResult {
        file: path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default(),
        ..Default::default()
    };
    for test in &tests {
        let states: Vec<Option<&str>> = if test.initial_states.is_empty() {
            vec![None]
        } else {
            test.initial_states.iter().map(|s| Some(s.as_str())).collect()
        };
        let mut ok = true;
        let mut bad: Option<(Vec<Value>, Vec<Value>)> = None;
        for state in states {
            let (got, got_errors) = run_one(test, state);
            if got_errors != test.errors {
                result.error_count_mismatch += 1;
                if std::env::var("PLUTO_TOKENIZER_DUMP_ERRORS").is_ok() {
                    println!(
                        "  ERR-COUNT {} {:?} expected {} got {}",
                        result.file, test.description, test.errors, got_errors
                    );
                }
            }
            let expected = merge_characters(test.output.clone());
            if !tokens_match(&got, &expected) {
                ok = false;
                bad = Some((expected, got));
                break;
            }
        }
        if ok {
            result.passed += 1;
        } else {
            result.failed += 1;
            let (exp, got) = bad.unwrap();
            result.failures.push((test.description.clone(), exp, got));
        }
    }
    result
}

#[test]
fn html5lib_tokenizer_corpus() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests-data-tokenizer");
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("read_dir {}: {e}", dir.display()))
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().map(|e| e == "test").unwrap_or(false))
        .collect();
    files.sort();
    let (mut passed, mut failed, mut err_mismatch) = (0usize, 0usize, 0usize);
    for path in &files {
        let r = run_file(path);
        passed += r.passed;
        failed += r.failed;
        err_mismatch += r.error_count_mismatch;
        println!(
            "{:28} pass {:4}  fail {:4}  err-count-mismatch {:4}",
            r.file, r.passed, r.failed, r.error_count_mismatch
        );
        let dump_all = std::env::var("PLUTO_TOKENIZER_DUMP_ALL").is_ok();
        for (desc, exp, got) in r.failures.iter().take(if dump_all { usize::MAX } else { 3 }) {
            println!("  FAIL {desc}");
            println!("    expected: {exp:?}");
            println!("    got:      {got:?}");
        }
    }
    let total = passed + failed;
    println!("TOTAL: {passed}/{total} passed ({:.1}%)", 100.0 * passed as f64 / total as f64);
    println!("error-count mismatches (informational): {err_mismatch}");
    assert!(total > 1000, "expected a four-figure corpus, got {total} tests");
    // Threshold set from the measured run; see the module docs for
    // the mismatch classes behind the failures.
    assert!(
        passed * 100 >= total * 90,
        "pass rate {passed}/{total} below 90% threshold"
    );
}

/// Record 100: targeted regression tests for the tokenizer fixes
/// the corpus harness drove (the harness asserts a 90% pass rate,
/// so a small regression would not fail the gate — these pin the
/// exact tokens). Each case below was a corpus failure at the
/// 6594/6824 baseline and passes at 6821/6824.
fn tokenize_all(input: &str) -> Vec<Token> {
    let mut tz = Tokenizer::new();
    tz.feed_str(input);
    tz.set_eof();
    let mut tokens = Vec::new();
    while let Some(tok) = tz.next_token() {
        if matches!(tok, Token::Eof) {
            break;
        }
        tokens.push(tok);
    }
    tokens
}

#[test]
fn record100_doctype_missing_ids_are_none_not_empty() {
    // `<!DOCTYPE html>` has no ids at all — they stay `None`,
    // never `Some("")` (the tree builder treats `Some("")` as a
    // present-but-empty id, which changes quirks decisions).
    assert_eq!(
        tokenize_all("<!DOCTYPE html>"),
        vec![Token::Doctype {
            name: Some("html".to_string()),
            public_id: None,
            system_id: None,
            force_quirks: false,
        }]
    );
}

#[test]
fn record100_junk_after_system_id_is_bogus_not_quirks() {
    // Junk after a quoted system id switches to the bogus-doctype
    // state (ignored) and EOF there does NOT force quirks —
    // while a bare unterminated quoted system id at EOF does.
    assert_eq!(
        tokenize_all("<!DOCTYPE a SYSTEM''!"),
        vec![Token::Doctype {
            name: Some("a".to_string()),
            public_id: None,
            system_id: Some(String::new()),
            force_quirks: false,
        }]
    );
    assert_eq!(
        tokenize_all("<!DOCTYPE a SYSTEM''"),
        vec![Token::Doctype {
            name: Some("a".to_string()),
            public_id: None,
            system_id: Some(String::new()),
            force_quirks: true,
        }]
    );
}

#[test]
fn record100_nul_becomes_replacement_character() {
    // NUL is a parse error replaced by U+FFFD in a doctype name,
    // a quoted doctype id, and an attribute name alike.
    assert_eq!(
        tokenize_all("<!DOCTYPE \u{0}>"),
        vec![Token::Doctype {
            name: Some("\u{FFFD}".to_string()),
            public_id: None,
            system_id: None,
            force_quirks: false,
        }]
    );
    assert_eq!(
        tokenize_all("<!DOCTYPE a PUBLIC \"\u{0}\">"),
        vec![Token::Doctype {
            name: Some("a".to_string()),
            public_id: Some("\u{FFFD}".to_string()),
            system_id: None,
            force_quirks: false,
        }]
    );
    assert_eq!(
        tokenize_all("<a \u{0}b=\"x\">"),
        vec![Token::StartTag(TagToken {
            name: "a".to_string(),
            attrs: vec![("\u{FFFD}b".to_string(), "x".to_string())],
            self_closing: false,
        })]
    );
}

#[test]
fn record100_comment_end_bang_at_eof_is_consumed() {
    // `<!----!` at EOF: the trailing `--!` is the comment's end
    // marker and is consumed — it must not leak out as text.
    assert_eq!(tokenize_all("<!----!"), vec![Token::Comment(String::new())]);
}
