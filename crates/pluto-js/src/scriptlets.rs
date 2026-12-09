//! Built-in scriptlet library (Pluto M10 Rec 10, blocker
//! Round 3).
//!
//! A scriptlet is browser-trusted code running with page
//! privileges (the research report's trust boundary): the
//! blocker parses `##+js(name, args…)` rules from the filter
//! lists, the tab thread injects the matching library entry at
//! document start, before any page script runs. The library is
//! a CLOSED set — a list naming a scriptlet Pluto does not ship
//! resolves to `None` and is never executed, so a hostile or
//! mistyped list cannot inject arbitrary code: the only code
//! that ever runs is the templates below, with the list's
//! arguments embedded as JSON string literals (never
//! interpolated raw).
//!
//! The four entries cover the scriptlets EasyList actually
//! ships most: property traps (`abort-on-property-read` /
//! `abort-on-property-write`), constant injection
//! (`set-constant`), and attribute stripping (`remove-attr`).
//! Everything else a list may name (`abort-current-inline-
//! script`, `json-prune`, `prevent-addEventListener`, …) is
//! out of scope for this slice — the renderer logs the skip
//! and the page loads unmodified.

/// Render `value` as a JSON string literal (a valid JS string
/// literal): quotes, backslashes, and control characters are
/// escaped, so a list argument can never break out of the
/// string it is embedded in.
fn js_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Walk a dotted property chain (`a.b.c`) from `window`,
/// creating plain objects for missing intermediates, and
/// return the owner object and the final property name as JS
/// expressions. Shared by the property-trap scriptlets.
fn chain_walk(prop_json: &str) -> String {
    format!(
        "var __chain={prop}.split(\".\");var __owner=window;\
         for(var __i=0;__i<__chain.length-1;__i++){{\
         if(__owner[__chain[__i]]==null){{__owner[__chain[__i]]={{}};}}\
         __owner=__owner[__chain[__i]];}}\
         var __prop=__chain[__chain.length-1];",
        prop = prop_json
    )
}

/// Parse a `set-constant` value argument into a JS expression:
/// booleans, null, undefined, numbers, `[]` / `{}`, quoted
/// strings, and `''` (empty string). Anything else is treated
/// as a plain string — the list author wrote text, not code.
fn constant_expr(arg: &str) -> String {
    let arg = arg.trim();
    match arg {
        "true" | "false" | "null" | "undefined" | "[]" | "{}" => arg.to_string(),
        "''" | "\"\"" => "\"\"".to_string(),
        _ => {
            if arg.len() >= 2
                && ((arg.starts_with('\'') && arg.ends_with('\''))
                    || (arg.starts_with('"') && arg.ends_with('"')))
            {
                return js_string(&arg[1..arg.len() - 1]);
            }
            if arg.parse::<f64>().is_ok() {
                return arg.to_string();
            }
            js_string(arg)
        }
    }
}

/// The JS source for the named scriptlet with these arguments,
/// or `None` when the library does not ship that name. Every
/// template is a self-contained IIFE that swallows its own
/// errors: a scriptlet that cannot install (a frozen property,
/// a missing API) must not break the page it was meant to
/// clean.
pub fn scriptlet_source(name: &str, args: &[String]) -> Option<String> {
    match name {
        "abort-on-property-read" | "abortOnPropertyRead" => {
            let prop = args.first()?;
            let prop_json = js_string(prop);
            Some(format!(
                "(function(){{try{{{walk}Object.defineProperty(__owner,__prop,\
                 {{get:function(){{throw new ReferenceError(\"pluto scriptlet \
                 abort-on-property-read: \"+{prop});}},configurable:true}});}}catch(e){{}}}})();",
                walk = chain_walk(&prop_json),
                prop = prop_json,
            ))
        }
        "abort-on-property-write" | "abortOnPropertyWrite" => {
            let prop = args.first()?;
            let prop_json = js_string(prop);
            Some(format!(
                "(function(){{try{{{walk}Object.defineProperty(__owner,__prop,\
                 {{set:function(){{throw new ReferenceError(\"pluto scriptlet \
                 abort-on-property-write: \"+{prop});}},configurable:true}});}}catch(e){{}}}})();",
                walk = chain_walk(&prop_json),
                prop = prop_json,
            ))
        }
        "set-constant" | "setConstant" => {
            let prop = args.first()?;
            let value = args.get(1).map(|a| constant_expr(a)).unwrap_or_else(|| "undefined".to_string());
            let prop_json = js_string(prop);
            Some(format!(
                "(function(){{try{{{walk}Object.defineProperty(__owner,__prop,\
                 {{get:function(){{return {value};}},set:function(){{}},configurable:true}});}}catch(e){{}}}})();",
                walk = chain_walk(&prop_json),
                value = value,
            ))
        }
        "remove-attr" | "removeAttr" => {
            let selector = args.first()?;
            let attr = args.get(1)?;
            let sel_json = js_string(selector);
            let attr_json = js_string(attr);
            Some(format!(
                "(function(){{var __sel={sel};var __attr={attr};\
                 function __strip(__root){{try{{__root.querySelectorAll(__sel).forEach(\
                 function(__el){{__el.removeAttribute(__attr);}});}}catch(e){{}}}};\
                 __strip(document);\
                 try{{new MutationObserver(function(__records){{\
                 for(var __i=0;__i<__records.length;__i++){{var __added=__records[__i].addedNodes;\
                 for(var __j=0;__j<__added.length;__j++){{var __n=__added[__j];\
                 if(__n.nodeType!==1){{continue;}}\
                 try{{if(__n.matches(__sel)){{__n.removeAttribute(__attr);}}}}catch(e){{}}\
                 __strip(__n);}}}}}}).observe(document,{{childList:true,subtree:true}});}}catch(e){{}}}})();",
                sel = sel_json,
                attr = attr_json,
            ))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_string_escapes_quotes_and_backslashes() {
        assert_eq!(js_string("a\"b\\c"), "\"a\\\"b\\\\c\"");
        assert_eq!(js_string("a\nb"), "\"a\\nb\"");
        assert_eq!(js_string("plain"), "\"plain\"");
    }

    #[test]
    fn constant_expr_parses_literals() {
        assert_eq!(constant_expr("true"), "true");
        assert_eq!(constant_expr("false"), "false");
        assert_eq!(constant_expr("null"), "null");
        assert_eq!(constant_expr("undefined"), "undefined");
        assert_eq!(constant_expr("42"), "42");
        assert_eq!(constant_expr("3.5"), "3.5");
        assert_eq!(constant_expr("[]"), "[]");
        assert_eq!(constant_expr("{}"), "{}");
        assert_eq!(constant_expr("''"), "\"\"");
        assert_eq!(constant_expr("'hello'"), "\"hello\"");
        assert_eq!(constant_expr("\"hello\""), "\"hello\"");
        assert_eq!(constant_expr("some text"), "\"some text\"");
    }

    #[test]
    fn abort_on_property_read_embeds_the_chain() {
        let src = scriptlet_source("abort-on-property-read", &["ads.tracker".to_string()]).unwrap();
        assert!(src.contains("\"ads.tracker\""));
        assert!(src.contains("Object.defineProperty"));
        assert!(src.contains("get:function"));
        // No raw interpolation of the argument outside a string.
        assert!(!src.contains("ads.tracker.split") || src.contains("\"ads.tracker\".split"));
    }

    #[test]
    fn abort_on_property_write_uses_a_setter() {
        let src =
            scriptlet_source("abort-on-property-write", &["evil".to_string()]).unwrap();
        assert!(src.contains("set:function"));
        assert!(src.contains("\"evil\""));
    }

    #[test]
    fn set_constant_uses_a_getter_returning_the_value() {
        let src = scriptlet_source(
            "set-constant",
            &["adblock".to_string(), "false".to_string()],
        )
        .unwrap();
        assert!(src.contains("return false;"));
        // Missing value defaults to undefined.
        let src = scriptlet_source("set-constant", &["adblock".to_string()]).unwrap();
        assert!(src.contains("return undefined;"));
    }

    #[test]
    fn remove_attr_strips_and_observes() {
        let src = scriptlet_source(
            "remove-attr",
            &[".ad[data-track]".to_string(), "data-track".to_string()],
        )
        .unwrap();
        assert!(src.contains("removeAttribute"));
        assert!(src.contains("MutationObserver"));
        assert!(src.contains("\".ad[data-track]\""));
    }

    #[test]
    fn unknown_scriptlet_names_resolve_to_nothing() {
        assert!(scriptlet_source("abort-current-inline-script", &["a".to_string()]).is_none());
        assert!(scriptlet_source("json-prune", &["a".to_string()]).is_none());
        assert!(scriptlet_source("no-such-scriptlet", &[]).is_none());
    }

    #[test]
    fn missing_arguments_resolve_to_nothing() {
        assert!(scriptlet_source("abort-on-property-read", &[]).is_none());
        assert!(scriptlet_source("remove-attr", &[".ad".to_string()]).is_none());
    }

    #[test]
    fn camelcase_aliases_work() {
        assert!(scriptlet_source("abortOnPropertyRead", &["x".to_string()]).is_some());
        assert!(scriptlet_source("setConstant", &["x".to_string(), "1".to_string()]).is_some());
        assert!(scriptlet_source("removeAttr", &[".a".to_string(), "b".to_string()]).is_some());
    }

    #[test]
    fn a_quote_in_an_argument_cannot_break_out() {
        let src = scriptlet_source(
            "abort-on-property-read",
            &["x\"); evil();//".to_string()],
        )
        .unwrap();
        // The argument appears only inside an escaped JSON string.
        assert!(src.contains("x\\\"); evil();//"));
        // The raw, unescaped argument never appears: the quote
        // is escaped, so it cannot terminate the string.
        assert!(!src.contains("x\"); evil"));
    }

    /// The generated sources actually run in a realm:
    /// `set-constant` makes the property read the value (and a
    /// write is swallowed by the no-op setter), and
    /// `abort-on-property-read` makes the read throw a
    /// ReferenceError. String tests alone would never catch a
    /// syntax error in a template — this is the check that does.
    /// (`remove-attr` is not executed here: it needs a document
    /// and a MutationObserver, which the bare test realm does
    /// not have; its behaviour is an on-box check.)
    #[test]
    fn generated_scriptlets_execute_in_a_realm() {
        use crate::engine::JsValue;
        use crate::realm::RealmConfig;
        use crate::tab::TabJs;
        let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
        let src = scriptlet_source(
            "set-constant",
            &["adblock".to_string(), "false".to_string()],
        )
        .unwrap();
        tab.eval_script(&src, "pluto-scriptlet:set-constant")
            .unwrap();
        assert_eq!(tab.eval_value("adblock").unwrap(), JsValue::Bool(false));
        tab.eval_script("adblock = true;", "test.js").unwrap();
        assert_eq!(tab.eval_value("adblock").unwrap(), JsValue::Bool(false));

        let src = scriptlet_source(
            "abort-on-property-read",
            &["ads.tracker".to_string()],
        )
        .unwrap();
        tab.eval_script(&src, "pluto-scriptlet:abort-on-property-read")
            .unwrap();
        assert_eq!(
            tab.eval_value("try { ads.tracker; 'no-throw'; } catch (e) { e.name; }")
                .unwrap(),
            JsValue::String("ReferenceError".to_string())
        );
    }
}
