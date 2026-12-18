//! Production wiring proof (flip blocker 1, 2026-12-16):
//! the real headless tab path (renderer worker, production
//! DomHost + fetch/storage backends, shell event driving)
//! running authored pages on QuickJS vs tok-js, observables
//! compared. Own process: tok-js claims its one realm here.
//! Run: cargo test -p pluto-engine --features tok-js \
//!   --test tok_production -- --nocapture
#![cfg(feature = "tok-js")]

use std::time::Duration;

use pluto_embed::{EmbedConfig, EmbedView, InputEvent, JsEngineKind, PointerKind};
use pluto_engine::headless::HeadlessTab;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const PAGE_A: &str = r#"<!doctype html><title>prod-a</title>
<body><button id="b" style="width:120px;height:40px">Go</button><div id="out"></div>
<script>
window.__log = [];
globalThis.__leak = 1;
var leakVar = 2;
Object.defineProperty(globalThis, "__nc", {value: 3});
Object.prototype.__polluted = 4;
localStorage.setItem("k", "v1");
document.getElementById("out").textContent = "mutated";
document.getElementById("b").addEventListener("click", function(e) {
  window.__log.push("click");
});
window.addEventListener("resize", function() {
  window.__log.push("resize:" + window.innerWidth);
});
console.log("hello-console");
fetch("/api.json").then(function(r) { return r.json(); }).then(function(j) {
  window.__log.push("fetch:" + j.n);
  requestAnimationFrame(function() {
    window.__log.push("raf");
    setTimeout(function() {
      window.__log.push("timer");
      window.__done = true;
    }, 10);
  });
});
</script></body>"#;

const PAGE_B: &str = r#"<!doctype html><title>prod-b</title>
<body><p>b</p><script>
window.__log = ["leak:" + typeof globalThis.__leak,
  "varleak:" + typeof leakVar,
  "nc:" + typeof globalThis.__nc,
  "polluted:" + String(({}).__polluted),
  "storage:" + localStorage.getItem("k")];
window.__done = true;
</script></body>"#;

const PAGE_M: &str = r#"<!doctype html><title>prod-m</title>
<body><div id="out"></div>
<script type="module">
import { n } from "/mod.js";
document.getElementById("out").textContent = "mod:" + n;
window.__log = ["module:" + n + ":runs" + localStorage.getItem("modRuns")];
window.__done = true;
</script></body>"#;

async fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.split_whitespace().nth(1).unwrap_or("/");
                // Deopt page: early script, then a pool-cap
                // script (160k statements, > CAP_TOK 262144) only QuickJS can
                // parse. On tok-js the tab must swap whole-tab
                // and re-run it; the marker/DOM/storage
                // observable must match the QuickJS run.
                let response = if path == "/deopt.html" {
                    let page = format!(
                        "<!doctype html><title>prod-deopt</title><body><div id=\"out\"></div>\
                         <script>localStorage.setItem('deoptK','dv');\
                         document.getElementById('out').textContent='early';</script>\
                         <script>{}window.__log=['marker:'+localStorage.getItem('deoptK')];\
                         document.getElementById('out').textContent='deopt-ran';\
                         window.__done=true;</script></body>",
                        "1;".repeat(160_000)
                    );
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        page.len(),
                        page
                    )
                } else {
                    let (ctype, body) = match path {
                        "/a.html" => ("text/html", PAGE_A),
                        "/b.html" => ("text/html", PAGE_B),
                        "/m.html" => ("text/html", PAGE_M),
                        "/mod.js" => (
                            "text/javascript",
                            "localStorage.setItem('modRuns', String(Number(localStorage.getItem('modRuns') || 0) + 1)); export const n = 42;",
                        ),
                        "/api.json" => ("application/json", "{\"n\":7}"),
                        _ => ("text/plain", "nope"),
                    };
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                };
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    });
    format!("http://127.0.0.1:{}", addr.port())
}

async fn wait_done(tab: &mut HeadlessTab) {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let done = tab
            .eval("window.__done === true", Duration::from_secs(5))
            .await;
        if done.as_deref() == Some("true") {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "page never finished: {done:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn observable(tab: &mut HeadlessTab) -> String {
    tab.eval(
        "JSON.stringify({title:document.title,log:window.__log,html:document.body.innerHTML})",
        Duration::from_secs(10),
    )
    .await
    .expect("observable eval")
}

async fn run_engine(base: &str, kind: JsEngineKind) -> (String, String, String, String) {
    let mut tab = HeadlessTab::spawn_with_config(EmbedConfig {
        js_engine: kind,
        ..EmbedConfig::default()
    });
    // Page A: DOM, storage, fetch, rAF, timer, console.
    let url = format!("{base}/a.html");
    tab.navigate(&url).await;
    assert!(
        tab.wait_commit(&url, Duration::from_secs(30)).await,
        "{kind:?} a commits"
    );
    wait_done(&mut tab).await;
    // Shell input driving: pointer click on the button.
    for kind_ev in [PointerKind::Down, PointerKind::Up] {
        EmbedView::input(
            &mut tab,
            InputEvent::Pointer {
                kind: kind_ev,
                x: 30.0,
                y: 20.0,
                button: Some(0),
                buttons: 1,
                modifiers: Default::default(),
                timestamp_ms: 0,
                pointer_id: 0,
            },
        );
    }
    // Shell resize driving.
    EmbedView::resize(&mut tab, 800.0, 600.0);
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        let log = tab
            .eval("window.__log.join(',')", Duration::from_secs(5))
            .await
            .unwrap_or_default();
        if log.contains("click") && log.contains("resize:800") {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{kind:?} input/resize not delivered: {log}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let a = observable(&mut tab).await;
    // Page B same tab: navigation reset + storage persistence.
    let url = format!("{base}/b.html");
    tab.navigate(&url).await;
    assert!(
        tab.wait_commit(&url, Duration::from_secs(30)).await,
        "{kind:?} b commits"
    );
    wait_done(&mut tab).await;
    let b = observable(&mut tab).await;
    // Module page.
    let url = format!("{base}/m.html");
    tab.navigate(&url).await;
    assert!(
        tab.wait_commit(&url, Duration::from_secs(30)).await,
        "{kind:?} m commits"
    );
    wait_done(&mut tab).await;
    let m = observable(&mut tab).await;
    // Module page again: fresh realm re-evaluates the module
    // (side-effect counter increments), no dedup leak.
    tab.navigate(&url).await;
    assert!(
        tab.wait_commit(&url, Duration::from_secs(30)).await,
        "{kind:?} m2 commits"
    );
    wait_done(&mut tab).await;
    let m2 = observable(&mut tab).await;
    tab.shutdown().await;
    (a, b, m, m2)
}

async fn run_deopt(base: &str, kind: JsEngineKind) -> String {
    let mut tab = HeadlessTab::spawn_with_config(EmbedConfig {
        js_engine: kind,
        ..EmbedConfig::default()
    });
    let url = format!("{base}/deopt.html");
    tab.navigate(&url).await;
    assert!(
        tab.wait_commit(&url, Duration::from_secs(30)).await,
        "{kind:?} deopt commits"
    );
    wait_done(&mut tab).await;
    // Not observable(): innerHTML would carry the 80 KB script.
    let out = tab
        .eval(
            "JSON.stringify({log:window.__log,out:document.getElementById('out').textContent})",
            Duration::from_secs(10),
        )
        .await
        .expect("deopt observable eval");
    // Next navigation: a tok-preferring tab retries tok-js
    // (log line); either way the page runs clean.
    let url = format!("{base}/b.html");
    tab.navigate(&url).await;
    assert!(
        tab.wait_commit(&url, Duration::from_secs(30)).await,
        "{kind:?} post-deopt commits"
    );
    wait_done(&mut tab).await;
    tab.shutdown().await;
    out
}

#[tokio::test]
async fn tok_production_tab_matches_quickjs() {
    let base = serve().await;
    let (qa, qb, qm, qm2) = run_engine(&base, JsEngineKind::QuickJs).await;
    println!("quick a={qa}\nquick b={qb}\nquick m={qm}\nquick m2={qm2}");
    let (ta, tb, tm, tm2) = run_engine(&base, JsEngineKind::TokJs).await;
    println!("tok   a={ta}\ntok   b={tb}\ntok   m={tm}\ntok   m2={tm2}");
    assert_eq!(qa, ta, "page A observable differs");
    assert_eq!(qm, tm, "module page observable differs");
    // Fresh-realm navigation (flip blocker 1): globals incl.
    // non-configurable + prototype pollution cleared on both,
    // storage persists, module re-evaluates on revisit.
    assert_eq!(qb, tb, "page B observable differs");
    assert_eq!(qm2, tm2, "module revisit observable differs");
    assert!(tm2.contains("runs2"), "module did not re-evaluate: {tm2}");
    // Deopt routing: pool-cap page script swaps the tok tab
    // to QuickJS mid-document and re-runs; observable
    // (marker log, DOM, storage) matches the QuickJS run.
    let qd = run_deopt(&base, JsEngineKind::QuickJs).await;
    let td = run_deopt(&base, JsEngineKind::TokJs).await;
    println!("quick deopt={qd}\ntok   deopt={td}");
    assert_eq!(qd, td, "deopt page observable differs");
    assert!(td.contains("deopt-ran"), "deopt script did not run: {td}");
}
