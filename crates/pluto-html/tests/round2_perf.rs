//! Round 2 (record 87) measurements + streaming differential repros.
//!
//! * `parse_reports_timing` — parse time for a fixed ~2k-element
//!   document, median of 5 runs, printed (no time assertion: the
//!   number is a measurement, not a contract).
//! * `chunked_parse_matches_oneshot` — the streaming differential:
//!   feeding the same bytes in 1-, 7-, 64- and 1024-byte chunks must
//!   build exactly the tree a one-shot parse builds. A mismatch is
//!   a real streaming/tokenizer split bug.
//! * `split_*_across_chunks` — the sharp edges of chunked input:
//!   a multi-byte UTF-8 character split across feeds, a BOM split
//!   across feeds, and markup split mid-tag / mid-attribute /
//!   mid-comment.

use pluto_html::streaming::Parser;
use pluto_html::{Dom, NodeId, NodeKind, parse};

/// A fixed realistic document: 2000 items, ids on every 10th,
/// classes throughout, a table, and a deep-nested tail. Deterministic
/// — the same bytes every run, so before/after numbers compare.
fn big_doc() -> String {
    let mut s = String::with_capacity(220_000);
    s.push_str("<!DOCTYPE html><html><head><title>bench</title>");
    s.push_str("<link rel=stylesheet href=\"a.css\">");
    s.push_str("<script src=\"s.js\"></script></head><body>");
    s.push_str("<header id=\"top\" class=\"masthead\"><nav class=\"nav\">");
    for i in 0..50 {
        s.push_str(&format!("<a class=\"nav-link\" href=\"/p{i}\">link {i}</a>"));
    }
    s.push_str("</nav></header><main id=\"main\">");
    for i in 0..2000 {
        if i % 10 == 0 {
            s.push_str(&format!(
                "<section id=\"sec-{i}\" class=\"card featured\"><h2>Section {i}</h2><p class=\"body\">Text {i} with <b>bold</b> and <a href=\"/x{i}\">a link</a>.</p></section>"
            ));
        } else {
            s.push_str(&format!(
                "<div class=\"item\" data-n=\"{i}\"><span class=\"label\">Item {i}</span></div>"
            ));
        }
    }
    s.push_str("</main><table id=\"grid\"><tbody>");
    for r in 0..50 {
        s.push_str("<tr>");
        for c in 0..5 {
            s.push_str(&format!("<td class=\"cell\">r{r}c{c}</td>"));
        }
        s.push_str("</tr>");
    }
    s.push_str("</tbody></table><div id=\"deep\">");
    for _ in 0..40 {
        s.push_str("<div class=\"nest\">");
    }
    s.push_str("deep text");
    for _ in 0..40 {
        s.push_str("</div>");
    }
    s.push_str("</div></body></html>");
    s
}

/// Count every node in the tree (elements + text + the rest).
fn count_nodes(dom: &Dom, id: NodeId) -> usize {
    let mut n = 1;
    for &child in dom.children(id) {
        n += count_nodes(dom, child);
    }
    n
}

/// Serialise a tree into a canonical string (tag / id / class /
/// text), for differential comparison. Attribute order is the
/// parse order, which is deterministic for one input.
fn serialise(dom: &Dom, id: NodeId, out: &mut String) {
    let Some(node) = dom.get(id) else { return };
    match &node.kind {
        NodeKind::Document | NodeKind::DocumentFragment => {
            for &child in dom.children(id) {
                serialise(dom, child, out);
            }
        }
        NodeKind::Element { tag } => {
            out.push('<');
            out.push_str(tag);
            if let Some(v) = dom.attr(id, "id") {
                out.push_str(" #");
                out.push_str(v);
            }
            if let Some(v) = dom.attr(id, "class") {
                out.push_str(" .");
                out.push_str(v);
            }
            out.push('>');
            for &child in dom.children(id) {
                serialise(dom, child, out);
            }
            out.push_str("</");
            out.push_str(tag);
            out.push('>');
        }
        NodeKind::Text(data) => {
            out.push('"');
            out.push_str(data);
            out.push('"');
        }
        NodeKind::Comment(data) => {
            out.push_str("<!--");
            out.push_str(data);
            out.push_str("-->");
        }
        NodeKind::Doctype { name, .. } => {
            out.push_str("<!DOCTYPE ");
            out.push_str(name);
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

fn tree_string(dom: &Dom) -> String {
    let mut out = String::new();
    if let Some(root) = dom.root() {
        serialise(dom, root, &mut out);
    }
    out
}

fn parse_streaming_chunked(html: &str, chunk: usize) -> Dom {
    let mut parser = Parser::new();
    for piece in html.as_bytes().chunks(chunk) {
        parser.feed(piece);
    }
    parser.finish().output.dom
}

#[test]
fn parse_reports_timing() {
    let html = big_doc();
    let mut times_ms = Vec::new();
    let mut nodes = 0;
    for _ in 0..5 {
        let start = std::time::Instant::now();
        let dom = parse(&html);
        times_ms.push(start.elapsed().as_secs_f64() * 1000.0);
        nodes = count_nodes(&dom, dom.root().unwrap());
    }
    times_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    eprintln!(
        "[pluto round2 parse-bench] doc={} bytes nodes={} runs: {:.2}ms / {:.2}ms / {:.2}ms / {:.2}ms / {:.2}ms (median {:.2}ms)",
        html.len(),
        nodes,
        times_ms[0],
        times_ms[1],
        times_ms[2],
        times_ms[3],
        times_ms[4],
        times_ms[2]
    );
    // Honesty check: the parse must actually build the document.
    assert!(nodes > 6000, "expected a large tree, got {nodes} nodes");
}

#[test]
fn chunked_parse_matches_oneshot() {
    let html = big_doc();
    let expected = tree_string(&parse(&html));
    for chunk in [1usize, 7, 64, 1024] {
        let got = tree_string(&parse_streaming_chunked(&html, chunk));
        assert_eq!(got, expected, "chunk size {chunk} built a different tree");
    }
}

#[test]
fn split_utf8_across_chunks() {
    // U+00E9 (2 bytes), U+20AC (3 bytes), U+1F600 (4 bytes), each
    // split mid-sequence across feeds.
    let html = "<p>caf\u{e9} \u{20ac} \u{1f600} end</p>";
    let bytes = html.as_bytes();
    let mut parser = Parser::new();
    // Feed byte-by-byte: every multi-byte char is split.
    for b in bytes {
        parser.feed(std::slice::from_ref(b));
    }
    let dom = parser.finish().output.dom;
    let got = tree_string(&dom);
    assert_eq!(got, tree_string(&parse(html)), "byte-at-a-time parse differs");
    assert!(got.contains("caf\u{e9}"), "split 2-byte char corrupted: {got}");
    assert!(got.contains("\u{20ac}"), "split 3-byte char corrupted");
    assert!(got.contains("\u{1f600}"), "split 4-byte char corrupted");
    assert!(!got.contains('\u{FFFD}'), "split char became U+FFFD: {got}");
}

#[test]
fn split_bom_across_chunks() {
    // EF BB BF split 1+2 across two feeds; exactly one BOM is
    // stripped and the text survives.
    let mut parser = Parser::new();
    parser.feed(&[0xEF]);
    parser.feed(&[0xBB, 0xBF]);
    parser.feed(b"<p>after bom</p>");
    let dom = parser.finish().output.dom;
    let got = tree_string(&dom);
    assert!(got.contains("after bom"), "BOM-split parse lost text: {got}");
    assert!(!got.contains('\u{FEFF}'), "BOM leaked into the tree: {got}");
}

#[test]
fn split_markup_across_chunks() {
    // Split mid-tag, mid-attribute-value, mid-comment, and
    // mid-entity — the tokenizer must hold the partial token.
    let html = "<div class=\"a b\"><!-- c o m m e n t --><p>fish &amp; chips</p></div>";
    let expected = tree_string(&parse(html));
    // Every 3-byte chunk boundary, plus a 1-byte walk.
    for chunk in [3usize, 1] {
        let got = tree_string(&parse_streaming_chunked(html, chunk));
        assert_eq!(got, expected, "chunk size {chunk} split markup wrongly");
    }
    // One adversarial split: inside the entity and inside the comment.
    let mut parser = Parser::new();
    parser.feed(b"<div class=\"a b\"><!-- c o ");
    parser.feed(b"m m e n t --><p>fish &am");
    parser.feed(b"p; chips</p></div>");
    let got = tree_string(&parser.finish().output.dom);
    assert_eq!(got, expected, "adversarial split built a different tree");
    assert!(got.contains("fish & chips"), "entity split corrupted: {got}");
}

/// Every split-sensitive construct in one document — comments
/// (including abrupt close and bogus comment / PI), named and
/// numeric character references in text, RCDATA and attribute
/// values, a script with comment-like openers and closers and a
/// nested script element, a foreign CDATA section, and a doctype
/// with a public id. Chunked 1/2/3/7/64/1024 bytes at a time,
/// the tree must equal the one-shot parse — a mismatch is a
/// split-token bug.
#[test]
fn nasty_doc_chunked_matches_oneshot() {
    let html = "<!DOCTYPE html PUBLIC \"-//W3C//DTD HTML 4.01//EN\" \"http://example.com/dtd\"><html><head><title>fish &amp; chips &#65;&#x42;</title><style>a > b { color: red; }</style></head><body><!-- plain comment --><!--x--!><!----><?pi target?><div title=\"a &amp; b &#67;\">text &copy; &#x1F600; &amp; tail</div><script>var s = \"<!--\"; var t = \"-->\"; <!-- <script> var u = 1; </script> --> var v = 2;</script><svg><![CDATA[some ] ]> text]]></svg><textarea>area &amp; text</textarea></body></html>";
    let expected = tree_string(&parse(html));
    // Sanity: the one-shot parse itself sees the constructs.
    assert!(expected.contains("fish & chips A"), "one-shot lost entities: {expected}");
    assert!(expected.contains("plain comment"), "one-shot lost comment: {expected}");
    assert!(expected.contains("some ] ]> text"), "one-shot lost CDATA: {expected}");
    for chunk in [1usize, 2, 3, 7, 64, 1024] {
        let got = tree_string(&parse_streaming_chunked(html, chunk));
        assert_eq!(got, expected, "chunk size {chunk} built a different tree");
    }
}

#[test]
fn split_numeric_ref_across_chunks() {
    // `&#` / `&#x` as the last buffered input must wait, not emit
    // a literal `&`.
    for (input, want) in [
        ("<p>&#65;</p>", "A"),
        ("<p>&#x42;</p>", "B"),
        ("<p>&#x1F600;</p>", "\u{1F600}"),
    ] {
        let expected = tree_string(&parse(input));
        assert!(expected.contains(want), "one-shot: {input} -> {expected}");
        for chunk in [1usize, 2, 3] {
            let got = tree_string(&parse_streaming_chunked(input, chunk));
            assert_eq!(got, expected, "{input} chunk {chunk} differs");
        }
    }
    // RCDATA: a `&` ending a chunk inside <title> / <textarea>.
    let html = "<title>tom &amp; jerry</title>";
    let expected = tree_string(&parse(html));
    for chunk in [1usize, 2, 3, 5] {
        let got = tree_string(&parse_streaming_chunked(html, chunk));
        assert_eq!(got, expected, "title chunk {chunk} differs");
    }
}
