//! Caption cue painting (Stage 5b host completion).
//!
//! Cues were parsed and exposed to JS but never painted. The
//! minimal honest seam that avoids pluto-layout (owned by
//! another worker this stage) is to burn the active showing
//! cue text into the presented frame's luma plane in
//! [`crate::session::MediaSession::advance`]: a translucent-
//! black box (luma 16, neutral chroma) centred near the
//! bottom of the frame with white bitmap glyphs
//! ([`crate::caption_font`]). This is real painted output —
//! it rides the existing `VideoFrame` IPC to the shell and
//! shows in `drawImage(video)` too — with stated limits:
//! ASCII glyphs only (other characters paint as `?`), VTT
//! markup tags are stripped, no cue settings/regions/styles,
//! and the text is part of the frame rather than a separate
//! composited layer.

use pluto_ipc::VideoFrame;

use crate::caption_font::{GLYPH_H, GLYPH_W, GLYPHS};

/// Strip WebVTT payload markup (`<c.class>`, `<v Speaker>`,
/// timestamps) and decode the common entities, leaving the
/// text a viewer should read.
pub fn cue_plain_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '<' {
            // Skip to the closing '>' (or end of text).
            for inner in chars.by_ref() {
                if inner == '>' {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
}

/// Wrap one cue's lines to at most `max_chars` columns,
/// word-wrapping long lines. At most 3 lines paint (the
/// last kept line is truncated with an ellipsis marker).
fn wrap_lines(lines: &[String], max_chars: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in lines {
        let mut current = String::new();
        for word in line.split_whitespace() {
            if current.is_empty() {
                current = word.to_string();
            } else if current.chars().count() + 1 + word.chars().count() <= max_chars {
                current.push(' ');
                current.push_str(word);
            } else {
                out.push(std::mem::take(&mut current));
                current = word.to_string();
            }
            while current.chars().count() > max_chars {
                let head: String = current.chars().take(max_chars).collect();
                let rest: String = current.chars().skip(max_chars).collect();
                out.push(head);
                current = rest;
            }
        }
        if !current.is_empty() {
            out.push(current);
        }
    }
    if out.len() > 3 {
        out.truncate(3);
        let last = &mut out[2];
        while last.chars().count() >= max_chars && max_chars > 3 {
            last.pop();
        }
        last.push_str("...");
    }
    out
}

/// Paint `cue_texts` (already plain text, one entry per
/// active cue, may contain `\n`) onto `frame`. Returns true
/// when anything was painted.
pub fn paint_captions(frame: &mut VideoFrame, cue_texts: &[String]) -> bool {
    let (w, h) = (frame.width as usize, frame.height as usize);
    if w < 64 || h < 48 || cue_texts.is_empty() {
        return false;
    }
    // Glyph scale: 1x at <=360p, 2x at 720p, 3x above.
    let scale = (h / 360).clamp(1, 3);
    let char_w = GLYPH_W * scale;
    let line_h = (GLYPH_H + 2) * scale;
    let max_chars = (w.saturating_sub(16 * scale) / char_w).max(8);
    let raw_lines: Vec<String> = cue_texts
        .iter()
        .flat_map(|t| t.lines().map(str::to_string).collect::<Vec<_>>())
        .collect();
    let lines = wrap_lines(&raw_lines, max_chars);
    if lines.is_empty() {
        return false;
    }
    let text_w = lines
        .iter()
        .map(|l| l.chars().count() * char_w)
        .max()
        .unwrap_or(0);
    let pad = 4 * scale;
    let box_w = (text_w + pad * 2).min(w);
    let box_h = lines.len() * line_h + pad * 2;
    if box_h >= h {
        return false;
    }
    let box_x = (w - box_w) / 2;
    let box_y = h - box_h - (h / 20).max(4);
    let y_stride = frame.y_stride as usize;
    // Backing box: near-black luma, neutral chroma.
    for row in box_y..box_y + box_h {
        let start = row * y_stride + box_x;
        if start + box_w <= frame.y.len() {
            frame.y[start..start + box_w].fill(16);
        }
    }
    let uv_stride = frame.uv_stride as usize;
    for plane in [&mut frame.u, &mut frame.v] {
        for row in box_y / 2..(box_y + box_h).div_ceil(2) {
            let start = row * uv_stride + box_x / 2;
            let width = box_w.div_ceil(2);
            if start + width <= plane.len() {
                plane[start..start + width].fill(128);
            }
        }
    }
    // Glyphs: white luma (235, limited range).
    for (li, line) in lines.iter().enumerate() {
        let line_w = line.chars().count() * char_w;
        let mut cx = box_x + (box_w.saturating_sub(line_w)) / 2;
        let cy = box_y + pad + li * line_h;
        for ch in line.chars() {
            let idx = if (' '..='~').contains(&ch) {
                ch as usize - 32
            } else {
                '?' as usize - 32
            };
            let glyph = &GLYPHS[idx];
            for (gy, bits) in glyph.iter().enumerate() {
                for gx in 0..GLYPH_W {
                    if bits & (0x80 >> gx) == 0 {
                        continue;
                    }
                    for sy in 0..scale {
                        for sx in 0..scale {
                            let px = cx + gx * scale + sx;
                            let py = cy + gy * scale + sy;
                            if px < w && py < h {
                                let at = py * y_stride + px;
                                if at < frame.y.len() {
                                    frame.y[at] = 235;
                                }
                            }
                        }
                    }
                }
            }
            cx += char_w;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(w: u32, h: u32) -> VideoFrame {
        VideoFrame {
            element_id: 1,
            frame_id: 1,
            width: w,
            height: h,
            pts_ms: 0.0,
            duration_ms: 40.0,
            y: vec![128; (w * h) as usize],
            u: vec![90; (w / 2 * h / 2) as usize],
            v: vec![160; (w / 2 * h / 2) as usize],
            y_stride: w,
            uv_stride: w / 2,
            origin_clean: true,
        }
    }

    #[test]
    fn cue_text_strips_markup_and_entities() {
        assert_eq!(
            cue_plain_text("<c.yellow>Hello</c> &amp; <v Ann>world</v>"),
            "Hello & world"
        );
    }

    #[test]
    fn captions_paint_box_and_glyphs_into_luma() {
        let mut f = frame(320, 240);
        assert!(paint_captions(&mut f, &["Hello captions".to_string()]));
        // Backing box painted near the bottom, glyphs white,
        // chroma neutralised inside the box, top untouched.
        let bottom = &f.y[(220 * 320)..(235 * 320)];
        assert!(bottom.iter().any(|&p| p == 16), "dark box");
        assert!(bottom.iter().any(|&p| p == 235), "white glyphs");
        assert!(f.y[..320 * 10].iter().all(|&p| p == 128), "top clean");
        assert!(f.u.iter().any(|&p| p == 128), "neutral chroma");
        // No cues / tiny frames paint nothing.
        let mut g = frame(320, 240);
        assert!(!paint_captions(&mut g, &[]));
        assert!(g.y.iter().all(|&p| p == 128));
    }

    #[test]
    fn long_cues_wrap_to_three_lines() {
        let lines = wrap_lines(
            &["one two three four five six seven eight nine ten".to_string()],
            12,
        );
        assert_eq!(lines.len(), 3);
        assert!(lines[2].ends_with("..."));
    }
}
