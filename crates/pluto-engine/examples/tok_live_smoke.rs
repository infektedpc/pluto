//! Live-site smoke through the production headless tab.
//! Engine from PLUTO_JS_ENGINE (quickjs default, tok-js
//! opt-in; needs --features tok-js for tok). One process
//! per engine (tok realm is one-per-process).
use pluto_engine::headless::HeadlessTab;
use std::time::Duration;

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
    let mut tab = HeadlessTab::spawn();
    for url in &urls {
        tab.navigate(url).await;
        let committed = tab.wait_commit(url, Duration::from_secs(60)).await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        let title = tab.eval("document.title", Duration::from_secs(15)).await;
        let text = tab
            .eval(
                "(document.body ? document.body.innerText.length : -1)",
                Duration::from_secs(15),
            )
            .await;
        println!("SMOKE url={url} committed={committed} title={title:?} body_text_len={text:?}");
    }
    tab.shutdown().await;
}
