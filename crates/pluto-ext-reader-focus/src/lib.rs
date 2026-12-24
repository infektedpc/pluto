//! Reader Focus — first-party Pluto extension.
//!
//! A distraction-free reading view of the active tab, built
//! only on the existing extension API: the host's `archive`
//! interface hands over the live page snapshot (serialised
//! post-JS DOM), this guest extracts the readable text —
//! article/main preferred, scripts/styles/nav/header/footer/
//! forms stripped, headings and paragraphs kept in order —
//! and renders it as a native popup, paged a few paragraphs
//! at a time. No page injection and no network: the API has
//! neither, and Reader Focus does not pretend otherwise.
//!
//! Capture timing: the shell refreshes its stored capture on
//! popup open and after every popup event, so the first
//! capture after load can legitimately answer "no capture
//! yet". That error is shown with a Capture button; pressing
//! it re-asks after the shell has had its refresh turn.

use pluto::browser::archive;
use pluto_ext_sdk::prelude::*;

wit_bindgen::generate!({
    path: "../pluto-ext/wit/browser.wit",
    world: "browser-extension",
});

/// Paragraphs shown per popup page. The popup is a dropdown,
/// not a full reader window; paging keeps it honest-sized.
const PAGE_SIZE: usize = 4;
/// Hard caps so a hostile or pathological page cannot make
/// the guest hold (or render) unbounded text.
const MAX_PARAGRAPHS: usize = 400;
const MAX_PARAGRAPH_CHARS: usize = 4_000;

#[derive(Clone, PartialEq, Eq)]
enum BlockKind {
    Heading,
    Paragraph,
    Quote,
    ListItem,
}

#[derive(Clone)]
struct Block {
    kind: BlockKind,
    text: String,
}

struct ReaderFocus {
    title: String,
    url: String,
    blocks: Vec<Block>,
    page: usize,
    /// Text size 12..=22. The popup's native text size is the
    /// shell's, so size drives the guest-side line wrap:
    /// larger text, fewer characters per line.
    text_size: f32,
    headings_only: bool,
    status: Option<String>,
    error: Option<String>,
}

impl Default for ReaderFocus {
    fn default() -> Self {
        Self {
            title: String::new(),
            url: String::new(),
            blocks: Vec::new(),
            page: 0,
            text_size: 16.0,
            headings_only: false,
            status: None,
            error: None,
        }
    }
}

impl ReaderFocus {
    fn capture(&mut self) {
        match archive::capture_active_tab() {
            Ok(snapshot) => {
                self.title = snapshot.title.clone();
                self.url = snapshot.url.clone();
                self.blocks = extract_blocks(&snapshot.serialized_html);
                self.page = 0;
                self.error = None;
                self.status = Some(if self.blocks.is_empty() {
                    "Captured the page, but found no readable text on it.".to_string()
                } else {
                    format!(
                        "Captured {} readable block(s), {} words, ~{} min read.",
                        self.blocks.len(),
                        self.word_count(),
                        self.reading_minutes()
                    )
                });
            }
            Err(message) => {
                self.status = None;
                self.error = Some(message);
            }
        }
    }

    fn word_count(&self) -> usize {
        self.blocks
            .iter()
            .map(|b| b.text.split_whitespace().count())
            .sum()
    }

    fn reading_minutes(&self) -> usize {
        // ~200 wpm, never zero for a page with words.
        (self.word_count() / 200).max(1)
    }

    fn visible_blocks(&self) -> Vec<&Block> {
        self.blocks
            .iter()
            .filter(|b| !self.headings_only || b.kind == BlockKind::Heading)
            .collect()
    }

    fn page_count(&self) -> usize {
        self.visible_blocks().len().div_ceil(PAGE_SIZE).max(1)
    }

    /// Characters per wrapped line at the current text size.
    fn line_width(&self) -> usize {
        let size = self.text_size.clamp(12.0, 22.0);
        // 12px -> 72 chars, 22px -> 40 chars, linear between.
        (72.0 - (size - 12.0) * 3.2).round() as usize
    }
}

impl Extension for ReaderFocus {
    fn on_load(&mut self) {
        self.capture();
    }

    fn on_ui_event(&mut self, id: &str, _event_type: &str, value: &str) {
        match id {
            "capture" | "refresh" => self.capture(),
            "next" => {
                if self.page + 1 < self.page_count() {
                    self.page += 1;
                }
            }
            "prev" => self.page = self.page.saturating_sub(1),
            "text-size" => {
                if let Ok(size) = value.parse::<f32>() {
                    self.text_size = size.clamp(12.0, 22.0);
                }
            }
            "headings-only" => {
                self.headings_only = match value {
                    "true" => true,
                    "false" => false,
                    _ => !self.headings_only,
                };
                self.page = 0;
            }
            _ => {}
        }
    }

    fn view(&self) -> Widget {
        let mut children = vec![Widget::text("Reader Focus")];
        if !self.title.is_empty() {
            children.push(Widget::text(self.title.clone()));
        }
        if !self.url.is_empty() {
            children.push(Widget::text(self.url.clone()));
        }
        children.push(Widget::row(vec![
            Widget::button("capture", "Capture page"),
            Widget::button("prev", "◀ Prev"),
            Widget::button("next", "Next ▶"),
        ]));
        children.push(Widget::slider(
            "text-size",
            "Text size",
            12.0,
            22.0,
            self.text_size,
        ));
        children.push(Widget::toggle(
            "headings-only",
            "Headings only",
            self.headings_only,
        ));

        if let Some(error) = &self.error {
            children.push(Widget::text(format!("Error: {error}")));
            children.push(Widget::text(
                "If the shell had not captured this tab yet, press Capture page again.",
            ));
        }
        if let Some(status) = &self.status {
            children.push(Widget::text(status.clone()));
        }

        let visible = self.visible_blocks();
        if visible.is_empty() {
            if self.error.is_none() {
                children.push(Widget::text(
                    "No readable text yet — open an article and press Capture page.",
                ));
            }
        } else {
            let pages = self.page_count();
            let page = self.page.min(pages - 1);
            children.push(Widget::text(format!(
                "Page {} of {}",
                page + 1,
                pages
            )));
            let width = self.line_width();
            for block in visible.iter().skip(page * PAGE_SIZE).take(PAGE_SIZE) {
                let prefix = match block.kind {
                    BlockKind::Heading => "▸ ",
                    BlockKind::Quote => "❝ ",
                    BlockKind::ListItem => "• ",
                    BlockKind::Paragraph => "",
                };
                children.push(Widget::text(wrap_text(
                    &format!("{prefix}{}", block.text),
                    width,
                )));
            }
        }

        Widget::column(children)
    }
}

/// Extract readable blocks from serialised HTML. Deliberately
/// a small, predictable extractor, not a readability clone:
/// prefer `<article>`, else `<main>`, else `<body>`; drop
/// script/style/nav/header/footer/aside/form/button/svg/
/// iframe/noscript subtrees; keep h1-h6, p, blockquote and
/// li text in document order; decode entities; collapse
/// whitespace; drop near-empty blocks and exact repeats.
fn extract_blocks(html: &str) -> Vec<Block> {
    let scope = element_scope(html, "article")
        .or_else(|| element_scope(html, "main"))
        .or_else(|| element_scope(html, "body"))
        .unwrap_or(html);
    let cleaned = strip_subtrees(scope);
    let mut blocks: Vec<Block> = Vec::new();
    for (tag, inner) in block_elements(&cleaned) {
        let text = collapse_whitespace(&decode_entities(&strip_tags(inner)));
        if text.chars().count() < 2 {
            continue;
        }
        // Short paragraphs are usually captions/buttons that
        // survived stripping; headings may be short.
        let kind = match tag.as_str() {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => BlockKind::Heading,
            "blockquote" => BlockKind::Quote,
            "li" => BlockKind::ListItem,
            _ => BlockKind::Paragraph,
        };
        if kind == BlockKind::Paragraph && text.chars().count() < 40 {
            continue;
        }
        if blocks.last().is_some_and(|b: &Block| b.text == text) {
            continue;
        }
        blocks.push(Block {
            kind,
            text: text.chars().take(MAX_PARAGRAPH_CHARS).collect(),
        });
        if blocks.len() >= MAX_PARAGRAPHS {
            break;
        }
    }
    blocks
}

/// Inner HTML of the first `<tag>…</tag>`, if present.
/// Tag-name match is case-insensitive and boundary-checked
/// (`<article` does not match `<articles>`).
fn element_scope<'a>(html: &'a str, tag: &str) -> Option<&'a str> {
    let lower = html.to_ascii_lowercase();
    let open = format!("<{tag}");
    let mut from = 0;
    while let Some(rel) = lower[from..].find(&open) {
        let start = from + rel;
        let after = start + open.len();
        match lower.as_bytes().get(after) {
            Some(b'>') | Some(b' ') | Some(b'\t') | Some(b'\n') | Some(b'/') => {
                let content_start = lower[after..].find('>')? + after + 1;
                let close = format!("</{tag}>");
                let content_end = lower[content_start..].find(&close)? + content_start;
                return Some(&html[content_start..content_end]);
            }
            _ => from = after,
        }
    }
    None
}

/// Remove whole subtrees that never carry article text.
fn strip_subtrees(html: &str) -> String {
    const DROP: &[&str] = &[
        "script", "style", "nav", "header", "footer", "aside", "form", "button", "svg",
        "iframe", "noscript", "select", "textarea", "figure",
    ];
    let mut out = html.to_string();
    for tag in DROP {
        loop {
            let lower = out.to_ascii_lowercase();
            let open = format!("<{tag}");
            let Some(start) = find_tag_open(&lower, &open) else {
                break;
            };
            let Some(gt_rel) = lower[start..].find('>') else {
                break;
            };
            let content_start = start + gt_rel + 1;
            // Self-closing or void-ish: drop just the tag.
            if lower[start..content_start].ends_with("/>") {
                out.replace_range(start..content_start, " ");
                continue;
            }
            let close = format!("</{tag}>");
            match lower[content_start..].find(&close) {
                Some(rel) => {
                    let end = content_start + rel + close.len();
                    out.replace_range(start..end, " ");
                }
                // Unclosed dropped element: drop to the end
                // rather than leaking its text.
                None => {
                    out.truncate(start);
                    break;
                }
            }
        }
    }
    out
}

fn find_tag_open(lower: &str, open: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(rel) = lower[from..].find(open) {
        let start = from + rel;
        let after = start + open.len();
        match lower.as_bytes().get(after) {
            Some(b'>') | Some(b' ') | Some(b'\t') | Some(b'\n') | Some(b'/') => {
                return Some(start);
            }
            _ => from = after,
        }
    }
    None
}

/// `(tag, inner_html)` for every heading/paragraph/quote/
/// list-item element, in document order. Nested blocks of
/// the same family (li inside li, p inside blockquote) are
/// kept once via the outer element.
fn block_elements(html: &str) -> Vec<(String, &str)> {
    const TAGS: &[&str] = &[
        "h1", "h2", "h3", "h4", "h5", "h6", "p", "blockquote", "li",
    ];
    let lower = html.to_ascii_lowercase();
    let mut found: Vec<(usize, String, &str)> = Vec::new();
    for tag in TAGS {
        let open = format!("<{tag}");
        let close = format!("</{tag}>");
        let mut from = 0;
        while let Some(rel) = lower[from..].find(&open) {
            let start = from + rel;
            let after = start + open.len();
            let boundary = matches!(
                lower.as_bytes().get(after),
                Some(b'>') | Some(b' ') | Some(b'\t') | Some(b'\n') | Some(b'/')
            );
            if !boundary {
                from = after;
                continue;
            }
            let Some(gt_rel) = lower[after..].find('>') else {
                break;
            };
            let content_start = after + gt_rel + 1;
            let Some(close_rel) = lower[content_start..].find(&close) else {
                break;
            };
            let content_end = content_start + close_rel;
            found.push((start, tag.to_string(), &html[content_start..content_end]));
            from = content_end + close.len();
        }
    }
    found.sort_by_key(|(start, _, _)| *start);
    // Drop blocks nested inside an earlier kept block.
    let mut kept: Vec<(String, &str)> = Vec::new();
    let mut kept_end = 0usize;
    for (start, tag, inner) in found {
        if start < kept_end {
            continue;
        }
        kept_end = start + inner.len();
        kept.push((tag, inner));
    }
    kept
}

fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for ch in html.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        let Some(semi) = tail.find(';').filter(|&i| i <= 10) else {
            out.push('&');
            rest = &tail[1..];
            continue;
        };
        let entity = &tail[1..semi];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" | "#39" => Some('\''),
            "nbsp" => Some(' '),
            "mdash" => Some('—'),
            "ndash" => Some('–'),
            "hellip" => Some('…'),
            "lsquo" | "rsquo" => Some('\''),
            "ldquo" | "rdquo" => Some('"'),
            _ => entity
                .strip_prefix("#x")
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .or_else(|| entity.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match decoded {
            Some(ch) => out.push(ch),
            None => out.push_str(&tail[..=semi]),
        }
        rest = &tail[semi + 1..];
    }
    out.push_str(rest);
    out
}

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Word-wrap to `width` characters per line. Words longer
/// than the width are hard-split so nothing overflows.
fn wrap_text(text: &str, width: usize) -> String {
    let width = width.max(10);
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let mut word = word;
        while word.chars().count() > width {
            if !line.is_empty() {
                lines.push(std::mem::take(&mut line));
            }
            let split: String = word.chars().take(width).collect();
            lines.push(split);
            word = &word[word.char_indices().nth(width).map(|(i, _)| i).unwrap_or(word.len())..];
        }
        if line.is_empty() {
            line = word.to_string();
        } else if line.chars().count() + 1 + word.chars().count() <= width {
            line.push(' ');
            line.push_str(word);
        } else {
            lines.push(std::mem::take(&mut line));
            line = word.to_string();
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines.join("\n")
}

pluto_ext_sdk::register_extension!(ReaderFocus);
