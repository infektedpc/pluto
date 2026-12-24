//! Stage 4 nested browsing contexts: real child-process iframe.
//! Parent is in-process HeadlessTab; frame is spawned via
//! PLUTO_RENDERER_EXE pointing at cargo-built pluto-browser.
use std::time::Duration;
use pluto_browser::headless::HeadlessTab;
use pluto_embed::{EmbedConfig, JsEngineKind};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn serve(child_origin: String) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let parent_origin = format!("http://127.0.0.1:{}", addr.port());
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else { break };
            let child_origin = child_origin.clone();
            let parent_origin = parent_origin.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.split_whitespace().nth(1).unwrap_or("/");
                let (headers, body) = match path {
                    "/" => ("".to_string(), format!(r#"<!doctype html><body>
<iframe id=f src="{child_origin}/child" width=320 height=180></iframe>
<iframe id=s srcdoc="&lt;script&gt;parent.postMessage('srcdoc:'+location.origin,'*')&lt;/script&gt;&lt;p&gt;srcdoc&lt;/p&gt;"></iframe>
<script>
window.__log=[];
window.addEventListener('message',function(e){{window.__log.push('msg:'+e.data+':'+e.origin+':'+(e.source===document.getElementById('f').contentWindow)+':'+Array.isArray(e.data));}});
// Google ogs shape: create + append + immediately postMessage
// before the child frame spawns/commits. The init message must
// be queued and delivered to the committed child document,
// not dispatched into the initial about:blank realm and lost.
var dyn=document.createElement('iframe');
dyn.src='{child_origin}/child';
document.body.appendChild(dyn);
dyn.contentWindow.postMessage('init-early','{child_origin}');
document.getElementById('f').addEventListener('load',()=>{{
 window.__log.push('load:'+(document.getElementById('f').contentWindow!==null)+':'+(document.getElementById('f').contentDocument===null));
 document.getElementById('f').contentWindow.postMessage(['ping',1],'{child_origin}');
 document.getElementById('f').contentWindow.postMessage('wrong','{parent_origin}');
}});
</script></body>"#)),
                    _ => ("".to_string(), "nope".to_string()),
                };
                let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    format!("http://127.0.0.1:{}", addr.port())
}
async fn serve_child() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else { break };
            tokio::spawn(async move {
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf).await;
                let body = r#"<!doctype html><body style="background:#123456;color:white"><h1>child</h1><script>
window.addEventListener('message',function(e){ parent.postMessage('child:'+JSON.stringify(e.data)+':'+e.origin+':'+Array.isArray(e.data),'*'); });
parent.postMessage('hello','*');
</script></body>"#;
                let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    format!("http://127.0.0.1:{}", addr.port())
}

#[tokio::test]
async fn iframe_child_process_postmessage_and_srcdoc() {
    unsafe { std::env::set_var("PLUTO_RENDERER_EXE", env!("CARGO_BIN_EXE_pluto-browser")); }
    let child = serve_child().await;
    let parent = serve(child.clone()).await;
    let mut tab = HeadlessTab::spawn_with_config(EmbedConfig { js_engine: JsEngineKind::QuickJs, ..EmbedConfig::default() });
    let url = format!("{parent}/");
    tab.navigate(&url).await;
    assert!(tab.wait_commit(&url, Duration::from_secs(30)).await, "parent commits");
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let mut log: String;
    loop {
        log = tab.eval("window.__log ? window.__log.join('|') : ''", Duration::from_secs(5)).await.unwrap_or_default();
        if log.contains("msg:hello") && log.contains("load:true:true") && log.contains("init-early") && log.contains("srcdoc:") { break; }
        assert!(std::time::Instant::now() < deadline, "frame log incomplete: {log}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    println!("frame log={log}");
    assert!(log.contains(&format!("msg:hello:{child}:true")), "source identity/origin: {log}");
    assert!(log.contains("child:[\"ping\",1]"), "parent->frame: {log}");
    assert!(log.contains("child:\"init-early\""), "pre-spawn init delivered: {log}");
    assert!(!log.contains("wrong"), "targetOrigin enforced: {log}");
    assert!(log.contains(&format!("srcdoc:{parent}")), "srcdoc creator origin: {log}");
    tab.shutdown().await;
}
