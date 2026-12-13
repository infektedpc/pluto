//! Live-DOM serialisation (Record 172, M10 Rec 12).
//!
//! `serialize_document` walks the live [`Dom`] — the post-JS
//! tree, not the fetched bytes — and emits HTML. This is the
//! capture path for the archiver extension: what the user sees
//! after scripts ran, serialised the way `innerHTML` would
//! serialise it (WHATWG §13.3 fragment serialisation rules:
//! void elements get no end tag, raw-text elements emit their
//! text verbatim, text/attribute escaping, `&nbsp;` for
//! U+00A0 in text).
//!
//! What it does NOT capture, stated plainly: shadow-root
//! contents (detached fragments, like `outerHTML` in a real
//! browser), `<template>` contents beyond the element itself,
//! canvas bitmaps, iframe documents, form-control live values
//! that were never written back to attributes, and computed
//! styles. The snapshot is the light DOM as markup.

use crate::{Dom, NodeId, NodeKind};

fn escape_text(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            _ => out.push(c),
        }
    }
}

fn escape_attr(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
}

fn is_void(tag: &str) -> bool {
    matches!(
        tag,
        "area" | "base" | "br" | "col" | "embed" | "hr" | "img" | "input" | "link" | "meta"
            | "source" | "track" | "wbr"
    )
}

/// Raw-text elements per WHATWG HTML §13.3: content serialises
/// verbatim, never escaped. Mirrors the JS hosts' `is_raw_text`
/// — the serialisers must stay in sync.
fn is_raw_text(tag: &str) -> bool {
    matches!(
        tag,
        "script" | "style" | "xmp" | "iframe" | "noembed" | "noframes" | "noscript"
            | "plaintext"
    )
}

enum Work<'a> {
    Node(NodeId),
    Close(&'a str),
}

/// Serialise the whole live document (doctype included) to an
/// HTML string. Iterative — a pathologically deep page cannot
/// overflow the stack.
pub fn serialize_document(dom: &Dom) -> String {
    let mut out = String::new();
    let Some(root) = dom.root() else {
        return out;
    };
    let mut stack: Vec<Work<'_>> = vec![Work::Node(root)];
    while let Some(work) = stack.pop() {
        match work {
            Work::Close(tag) => {
                out.push_str("</");
                out.push_str(tag);
                out.push('>');
            }
            Work::Node(id) => {
                let Some(node) = dom.get(id) else { continue };
                match &node.kind {
                    NodeKind::Text(data) => {
                        let raw_parent = node
                            .parent
                            .and_then(|p| dom.tag(p))
                            .is_some_and(is_raw_text);
                        if raw_parent {
                            out.push_str(data);
                        } else {
                            escape_text(data, &mut out);
                        }
                    }
                    NodeKind::Comment(data) => {
                        out.push_str("<!--");
                        out.push_str(data);
                        out.push_str("-->");
                    }
                    NodeKind::Element { tag } => {
                        out.push('<');
                        out.push_str(tag);
                        for (name, value) in &node.attrs {
                            out.push(' ');
                            out.push_str(name);
                            out.push_str("=\"");
                            escape_attr(value, &mut out);
                            out.push('"');
                        }
                        out.push('>');
                        if !is_void(tag) {
                            stack.push(Work::Close(tag));
                            for &child in dom.children(id).iter().rev() {
                                stack.push(Work::Node(child));
                            }
                        }
                    }
                    NodeKind::Document | NodeKind::DocumentFragment => {
                        for &child in dom.children(id).iter().rev() {
                            stack.push(Work::Node(child));
                        }
                    }
                    NodeKind::Doctype {
                        name,
                        public_id,
                        system_id,
                    } => {
                        out.push_str("<!DOCTYPE ");
                        out.push_str(name);
                        if !public_id.is_empty() {
                            out.push_str(" PUBLIC \"");
                            out.push_str(public_id);
                            out.push('"');
                        }
                        if !system_id.is_empty() {
                            if public_id.is_empty() {
                                out.push_str(" SYSTEM \"");
                            } else {
                                out.push_str(" \"");
                            }
                            out.push_str(system_id);
                            out.push('"');
                        }
                        out.push('>');
                    }
                    NodeKind::ProcessingInstruction { target, data } => {
                        out.push_str("<?");
                        out.push_str(target);
                        out.push(' ');
                        out.push_str(data);
                        out.push_str("?>");
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse;

    #[test]
    fn serializes_live_mutations_not_source() {
        let mut dom = parse(
            "<!DOCTYPE html><html><head><title>T</title></head>\
             <body><p id=\"a\">before</p><script>if (a<b) {}</script>\
             <img src=\"x.png\"></body></html>",
        );
        // Mutate like a script would: text + attribute.
        let p = dom
            .all_node_ids()
            .into_iter()
            .find(|&id| dom.tag(id) == Some("p"))
            .expect("p exists");
        let text = dom.children(p)[0];
        dom.set_text(text, "after & <done>");
        dom.set_attribute(p, "data-state", "mutated");
        let html = serialize_document(&dom);
        assert!(html.starts_with("<!DOCTYPE html>"), "{html}");
        assert!(html.contains("after &amp; &lt;done&gt;"), "{html}");
        assert!(html.contains("data-state=\"mutated\""), "{html}");
        assert!(!html.contains("before"), "{html}");
        // Raw text verbatim, void element has no end tag.
        assert!(html.contains("<script>if (a<b) {}</script>"), "{html}");
        assert!(html.contains("<img src=\"x.png\">"), "{html}");
        assert!(!html.contains("</img>"), "{html}");
    }
}
