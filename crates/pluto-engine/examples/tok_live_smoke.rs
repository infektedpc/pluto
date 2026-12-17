//! Live-site corpus through the production headless tab.
//! Engine from PLUTO_JS_ENGINE (tok-js default since the
//! 2026-12-16 flip; =quickjs forces QuickJS). One process
//! per engine (tok realm is one-per-process). URLs from
//! argv; default example + Wikipedia. Emits one
//! `CORPUS {json}` line per site: commit url/status,
//! title, DOM node count, body text length, last
//! display-list byte size, console line/error counts.
use pluto_engine::headless::HeadlessTab;
use pluto_ipc::RendererToBrowser;
use std::time::{Duration, Instant};

#[tokio::main]
async fn main() {
    let urls: Vec<String> = std::env::args().skip(1).collect();
    let urls = if urls.is_empty() {
        vec![
            "https://example.com/".to_string(),
            "https://en.wikipedia.org/wiki/Rust_(programming_language)".to_string(),
        ]
    } else {
        urls
    };
    let engine = std::env::var("PLUTO_JS_ENGINE").unwrap_or_else(|_| "tok-js".into());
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
                }
                Ok(Some(RendererToBrowser::ConsoleLines { lines })) => {
                    for (level, text) in lines {
                        console_lines += 1;
                        if level == "error" && console_errors.len() < 5 {
                            console_errors.push(text.chars().take(160).collect());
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
        let obs = tab
            .eval(
                "JSON.stringify({title:document.title,href:location.href,\
                 nodes:document.getElementsByTagName('*').length,\
                 text:(document.body?document.body.innerText.length:-1),\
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
