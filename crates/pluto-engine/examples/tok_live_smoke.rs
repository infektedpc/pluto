//! Live-site corpus through the production headless tab.
//! Engine from PLUTO_JS_ENGINE (tok-js default since the
//! 2026-12-16 flip; =quickjs forces QuickJS). BUILD WITH
//! `--features tok-js`: pluto-engine's tok-js feature is
//! off by default (pluto-browser turns it on), so a plain
//! example build silently runs QuickJS while labelling
//! rows tok-js (caught 2026-12-22; the engine field now
//! reports the fallback honestly). One process
//! per engine (tok realm is one-per-process). URLs from
//! argv; default example + Wikipedia. Emits one
//! `CORPUS {json}` line per site: commit url/status,
//! title, DOM node count, body text length, last
//! display-list byte size, console line/error counts.
use pluto_engine::headless::HeadlessTab;
use pluto_paint::{DisplayItem, DisplayList};
use pluto_ipc::RendererToBrowser;
use std::time::{Duration, Instant};

#[tokio::main]
async fn main() {
    // Worker/renderer children re-execute this binary; without
    // dispatch they ran the corpus on their fd argument and
    // printed a bogus CORPUS line for url "16" (2026-12-19).
    if let Some(code) = pluto_engine::run_tok_worker_child_if_requested() {
        std::process::exit(code);
    }
    if let Some(code) = pluto_engine::run_renderer_child_if_requested() {
        std::process::exit(code);
    }
    let urls: Vec<String> = std::env::args().skip(1).collect();
    let urls = if urls.is_empty() {
        vec![
            "https://example.com/".to_string(),
            "https://en.wikipedia.org/wiki/Rust_(programming_language)".to_string(),
        ]
    } else {
        urls
    };
    let selected = std::env::var("PLUTO_JS_ENGINE").unwrap_or_else(|_| "tok-js".into());
    // Report the engine that will actually run, not the
    // selection: without the tok-js feature the renderer
    // falls back to QuickJS (see module doc).
    let engine = if selected != "quickjs" && !cfg!(feature = "tok-js") {
        "quickjs(fallback:no-tok-js-feature)".to_string()
    } else {
        selected
    };
    let mut tab = HeadlessTab::spawn();
    for url in &urls {
        let started = Instant::now();
        tab.navigate(url).await;
        // Collect events for up to 45 s, or until 6 s after
        // commit (scripts/subresources settle), whichever
        // first. Redirects commit a different URL than asked.
        let mut commit_url = String::new();
        let mut status = String::new();
        let mut failed = String::new();
        let mut title_event = String::new();
        let mut display_bytes = 0usize;
        let mut paint = serde_json::json!({});
        let mut frames = 0usize;
        let mut console_lines = 0usize;
        let mut console_errors: Vec<String> = Vec::new();
        let mut commit_at: Option<Instant> = None;
        loop {
            let elapsed = started.elapsed();
            if elapsed > Duration::from_secs(45) {
                break;
            }
            if let Some(c) = commit_at {
                if c.elapsed() > Duration::from_secs(6) {
                    break;
                }
            }
            match tokio::time::timeout(Duration::from_millis(500), tab.next_event()).await {
                Ok(Some(RendererToBrowser::DidCommit {
                    url: u, status: s, ..
                })) => {
                    commit_url = u;
                    status = s;
                    if commit_at.is_none() {
                        commit_at = Some(Instant::now());
                    }
                }
                Ok(Some(RendererToBrowser::LoadFailed { reason, .. })) => {
                    failed = reason;
                    if commit_at.is_none() {
                        commit_at = Some(Instant::now());
                    }
                }
                Ok(Some(RendererToBrowser::TitleChanged { title, .. })) => {
                    title_event = title;
                }
                Ok(Some(RendererToBrowser::SubmitDisplayList { bytes, .. })) => {
                    display_bytes = bytes.len();
                    frames += 1;
                    if let Ok(list) = DisplayList::from_bytes(&bytes) {
                        paint = paint_stats(&list);
                    }
                }
                Ok(Some(RendererToBrowser::ConsoleLines { lines })) => {
                    for (level, text) in lines {
                        console_lines += 1;
                        if level == "error" && console_errors.len() < 5 {
                            // 2000, not 160: the X toLowerCase / DDG observe
                            // stacks were truncated to the message line,
                            // hiding the root-cause frame (2026-12-22).
                            console_errors.push(text.chars().take(2000).collect());
                        }
                    }
                }
                Ok(Some(_)) => {}
                Ok(None) => {
                    failed = "worker died".into();
                    break;
                }
                Err(_) => {}
            }
        }
        // text_sample (first 200 chars of body text) is the
        // bot-wall classifier's evidence in scoreboard.py:
        // Reddit's js_challenge / network-security wall and
        // Cloudflare-style interstitials are blank by glyphs
        // but must classify "bot-wall", not Pluto blank
        // (painting queue item 5, 2026-12-19). Capped so a
        // painting page does not dump its article into the
        // corpus line.
        let obs = tab
            .eval(
                "JSON.stringify({title:document.title,href:location.href,\
                 nodes:document.getElementsByTagName('*').length,\
                 text:(document.body?document.body.innerText.length:-1),\
                 text_sample:(document.body?document.body.innerText.slice(0,200):''),\
                 ready:document.readyState})",
                Duration::from_secs(15),
            )
            .await;
        let out = serde_json::json!({
            "engine": engine,
            "url": url,
            "commit_url": commit_url,
            "status": status,
            "failed": failed,
            "title_event": title_event,
            "display_bytes": display_bytes,
            "paint": paint,
            "frames": frames,
            "console_lines": console_lines,
            "console_errors": console_errors,
            "ms": started.elapsed().as_millis(),
            "obs": obs,
        });
        println!("CORPUS {out}");
    }
    tab.shutdown().await;
}

/// Painting scoreboard stats for one display list (Phase A):
/// what actually reaches the screen, not just DOM size.
/// Viewport is the headless default 1024x768; rect areas are
/// clipped to it so off-screen page height cannot inflate
/// coverage. Black/white area fractions catch the historic
/// black-region and blank-white failure families.
fn paint_stats(list: &DisplayList) -> serde_json::Value {
    let (vw, vh) = (1024.0f32, 768.0f32);
    let viewport = (vw * vh) as f64;
    let clip_area = |x: f32, y: f32, w: f32, h: f32| -> f64 {
        let x0 = x.max(0.0);
        let y0 = y.max(0.0);
        let x1 = (x + w).min(vw);
        let y1 = (y + h).min(vh);
        if x1 > x0 && y1 > y0 {
            ((x1 - x0) * (y1 - y0)) as f64
        } else {
            0.0
        }
    };
    let (mut glyphs, mut images, mut blobs, mut rects, mut paths) = (0usize, 0, 0, 0, 0);
    let (mut black, mut white, mut coloured) = (0f64, 0f64, 0f64);
    let mut glyph_min_y = f32::MAX;
    let mut glyph_max_y = f32::MIN;
    for item in &list.0 {
        match item {
            DisplayItem::Glyphs { glyphs: gs, .. } => {
                glyphs += gs.len();
                for g in gs {
                    glyph_min_y = glyph_min_y.min(g.y);
                    glyph_max_y = glyph_max_y.max(g.y);
                }
            }
            DisplayItem::Image { .. } => images += 1,
            DisplayItem::Blob { .. } => blobs += 1,
            DisplayItem::VectorPath { .. } => paths += 1,
            DisplayItem::FillRect { x, y, width, height, color }
            | DisplayItem::RoundedRect { x, y, width, height, color, .. } => {
                rects += 1;
                if color[3] < 0.05 {
                    continue;
                }
                let area = clip_area(*x, *y, *width, *height);
                let lum = 0.2126 * color[0] + 0.7152 * color[1] + 0.0722 * color[2];
                if lum < 0.04 {
                    black += area;
                } else if lum > 0.96 {
                    white += area;
                } else {
                    coloured += area;
                }
            }
            _ => {}
        }
    }
    // Verdict: a page "paints" when real text (or text+media)
    // reaches the display list. Thresholds are deliberately
    // low — this separates blank/black/crashed from recognisable,
    // it does not grade layout quality.
    let verdict = if glyphs >= 50 || (glyphs >= 10 && images + blobs >= 1) {
        "painting"
    } else if glyphs > 0 || images + blobs > 0 {
        "partial"
    } else {
        "blank"
    };
    serde_json::json!({
        "items": list.0.len(),
        "glyphs": glyphs,
        "images": images,
        "blobs": blobs,
        "rects": rects,
        "paths": paths,
        "black_frac": (black / viewport * 1000.0).round() / 1000.0,
        "white_frac": (white / viewport * 1000.0).round() / 1000.0,
        "coloured_frac": (coloured / viewport * 1000.0).round() / 1000.0,
        "glyph_y_span": if glyphs > 0 { (glyph_max_y - glyph_min_y).round() } else { 0.0 },
        "verdict": verdict,
    })
}
