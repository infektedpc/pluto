use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use image::{imageops::FilterType, ImageFormat};
use serde::Serialize;
use std::{cell::RefCell, io::Cursor};

// Record 172 (M10 Rec 12): the archiver is the second
// consumer of the real extension contract — it generates
// against the same `browser.wit` the host links, importing
// `ui` + `archive` (capture-active-tab / post-json, gated by
// the `archive` permission in its signed manifest). The old
// standalone `wit/archiver.wit` contract and the demo host's
// mock capture are gone.
wit_bindgen::generate!({
    path: "../../crates/pluto-ext/wit/browser.wit",
    world: "browser-extension",
});

use pluto::browser::archive::{self, CapturedAsset};
use pluto::browser::ui::{self, ButtonProps, SliderProps, ToggleProps, UiNode, WidgetKind};

#[derive(Clone, Copy, PartialEq)]
enum Preset {
    Lossless,
    Balanced,
    UltraSlim,
    Custom,
}

impl Preset {
    fn as_str(&self) -> &'static str {
        match self {
            Preset::Lossless => "Lossless",
            Preset::Balanced => "Balanced",
            Preset::UltraSlim => "Ultra-Slim",
            Preset::Custom => "Custom",
        }
    }
}

struct ArchiverState {
    preset: Preset,
    quality: u8,
    max_image_width: u32,
    minify_html: bool,
    minify_css: bool,
    strip_scripts: bool,
    status_msg: String,
    vault_url: String,
    vault_token: String,
}

impl Default for ArchiverState {
    fn default() -> Self {
        Self {
            preset: Preset::Balanced,
            quality: 75,
            max_image_width: 1600,
            minify_html: true,
            minify_css: true,
            strip_scripts: true,
            status_msg: "Ready to archive active tab.".into(),
            vault_url: concat!("http://", "127.0.0.1", ":8420/api/snapshots").into(),
            vault_token: "dev-secret-token".into(),
        }
    }
}

thread_local! {
    static STATE: RefCell<ArchiverState> = RefCell::new(ArchiverState::default());
}

#[derive(Serialize)]
struct AssetUpload {
    url: String,
    mime_type: String,
    data_b64: String,
}

#[derive(Serialize)]
struct SnapshotUpload {
    url: String,
    title: String,
    preset: String,
    quality: u8,
    original_bytes: usize,
    optimized_html: String,
    assets: Vec<AssetUpload>,
}

struct ArchiverGuest;

impl Guest for ArchiverGuest {
    fn on_load() {
        STATE.with(|s| render_ui(&s.borrow()));
    }

    fn on_ui_event(id: String, _event_type: String, value: String) {
        STATE.with(|s| {
            let mut state = s.borrow_mut();
            match id.as_str() {
                "preset_lossless" => {
                    state.preset = Preset::Lossless;
                    state.quality = 100;
                    state.max_image_width = 0;
                    state.minify_html = false;
                    state.minify_css = false;
                }
                "preset_balanced" => {
                    state.preset = Preset::Balanced;
                    state.quality = 75;
                    state.max_image_width = 1600;
                    state.minify_html = true;
                    state.minify_css = true;
                }
                "preset_slim" => {
                    state.preset = Preset::UltraSlim;
                    state.quality = 35;
                    state.max_image_width = 800;
                    state.minify_html = true;
                    state.minify_css = true;
                }
                "quality_slider" => {
                    if let Ok(q) = value.parse::<f32>() {
                        state.quality = q.clamp(10.0, 100.0) as u8;
                        state.preset = Preset::Custom;
                    }
                }
                "toggle_html" => state.minify_html = !state.minify_html,
                "toggle_css" => state.minify_css = !state.minify_css,
                "toggle_scripts" => state.strip_scripts = !state.strip_scripts,
                "btn_save" => {
                    state.status_msg = "Capturing & compressing...".into();
                    render_ui(&state);
                    match run_archive_pipeline(&state) {
                        Ok(summary) => state.status_msg = summary,
                        Err(err) => state.status_msg = format!("Error: {}", err),
                    }
                }
                _ => {}
            }
            render_ui(&state);
        });
    }
}

fn render_ui(state: &ArchiverState) {
    let mut root_children: Vec<u32> = Vec::new();
    root_children.push(1);
    root_children.push(2);
    root_children.push(6);
    root_children.push(7);
    root_children.push(8);
    root_children.push(9);
    root_children.push(10);
    root_children.push(11);

    let mut row_children: Vec<u32> = Vec::new();
    row_children.push(3);
    row_children.push(4);
    row_children.push(5);

    let mut nodes: Vec<UiNode> = Vec::new();
    nodes.push(UiNode {
        kind: WidgetKind::Column,
        children: root_children,
    });
    nodes.push(UiNode {
        kind: WidgetKind::Text("Pluto Web Archiver".into()),
        children: Vec::new(),
    });
    nodes.push(UiNode {
        kind: WidgetKind::Row,
        children: row_children,
    });
    nodes.push(UiNode {
        kind: WidgetKind::Button(ButtonProps {
            id: "preset_lossless".into(),
            label: "Lossless".into(),
            active: state.preset == Preset::Lossless,
        }),
        children: Vec::new(),
    });
    nodes.push(UiNode {
        kind: WidgetKind::Button(ButtonProps {
            id: "preset_balanced".into(),
            label: "Balanced".into(),
            active: state.preset == Preset::Balanced,
        }),
        children: Vec::new(),
    });
    nodes.push(UiNode {
        kind: WidgetKind::Button(ButtonProps {
            id: "preset_slim".into(),
            label: "Ultra-Slim".into(),
            active: state.preset == Preset::UltraSlim,
        }),
        children: Vec::new(),
    });
    nodes.push(UiNode {
        kind: WidgetKind::Slider(SliderProps {
            id: "quality_slider".into(),
            label: format!("Image Quality: {}%", state.quality),
            min: 10.0,
            max: 100.0,
            value: state.quality as f32,
        }),
        children: Vec::new(),
    });
    nodes.push(UiNode {
        kind: WidgetKind::Toggle(ToggleProps {
            id: "toggle_html".into(),
            label: "Minify HTML".into(),
            checked: state.minify_html,
        }),
        children: Vec::new(),
    });
    nodes.push(UiNode {
        kind: WidgetKind::Toggle(ToggleProps {
            id: "toggle_css".into(),
            label: "Optimize CSS".into(),
            checked: state.minify_css,
        }),
        children: Vec::new(),
    });
    nodes.push(UiNode {
        kind: WidgetKind::Toggle(ToggleProps {
            id: "toggle_scripts".into(),
            label: "Strip Tracking Scripts".into(),
            checked: state.strip_scripts,
        }),
        children: Vec::new(),
    });
    nodes.push(UiNode {
        kind: WidgetKind::Button(ButtonProps {
            id: "btn_save".into(),
            label: "Save Snapshot to Vault".into(),
            active: true,
        }),
        children: Vec::new(),
    });
    nodes.push(UiNode {
        kind: WidgetKind::Text(state.status_msg.clone()),
        children: Vec::new(),
    });

    ui::render_popup(&nodes);
}

fn run_archive_pipeline(state: &ArchiverState) -> Result<String, String> {
    let raw = archive::capture_active_tab()?;

    let mut original_bytes = raw.serialized_html.len();
    for asset in &raw.assets {
        original_bytes += asset.data.len();
    }

    let mut html = raw.serialized_html;
    if state.strip_scripts {
        html = strip_script_tags(&html);
    }
    if state.minify_html {
        // Record 172: in-guest whitespace minify instead of
        // the minify-html + lightningcss crates — they pushed
        // the signed fixture past the repo's snapshot size cap.
        // Conservative: collapse inter-tag whitespace and
        // runs of blanks; never touch <pre>/<textarea> content
        // beyond what the tag-boundary rule already skips.
        html = minify_html_light(&html);
    }

    let mut optimized_assets = Vec::with_capacity(raw.assets.len());
    for asset in raw.assets {
        let (opt_mime, opt_bytes) = optimize_asset(state, &asset);
        optimized_assets.push(AssetUpload {
            url: asset.url,
            mime_type: opt_mime,
            data_b64: B64.encode(&opt_bytes),
        });
    }

    let payload = SnapshotUpload {
        url: raw.url,
        title: raw.title,
        preset: state.preset.as_str().into(),
        quality: state.quality,
        original_bytes,
        optimized_html: html,
        assets: optimized_assets,
    };

    let json_body = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
    let resp = archive::post_json(&state.vault_url, &state.vault_token, &json_body)?;
    Ok(format!("Archived! Server response: {}", resp))
}

fn optimize_asset(state: &ArchiverState, asset: &CapturedAsset) -> (String, Vec<u8>) {
    if asset.mime_type.contains("text/css") && state.minify_css {
        if let Ok(css_str) = std::str::from_utf8(&asset.data) {
            let minified = minify_css_light(css_str);
            if minified.len() < asset.data.len() {
                return ("text/css".into(), minified.into_bytes());
            }
        }
    }

    if asset.mime_type.starts_with("image/") && state.quality < 100 && asset.data.len() > 4096 {
        if let Ok(mut img) = image::load_from_memory(&asset.data) {
            if state.max_image_width > 0 && img.width() > state.max_image_width {
                let ratio = state.max_image_width as f32 / img.width() as f32;
                let new_height = (img.height() as f32 * ratio) as u32;
                img = img.resize(state.max_image_width, new_height, FilterType::Triangle);
            }

            let mut out = Cursor::new(Vec::new());if img.write_to(&mut out, ImageFormat::WebP).is_ok() {
let webp_bytes = out.into_inner();
if webp_bytes.len() < asset.data.len() {
return ("image/webp".into(), webp_bytes);
}
}
}
}
(asset.mime_type.clone(), asset.data.clone())
}
fn strip_script_tags(html: &str) -> String {
let mut result = String::with_capacity(html.len());
let mut rest = html;
while let Some(start) = rest.to_ascii_lowercase().find("<script") {
result.push_str(&rest[..start]);
if let Some(end) = rest[start..].to_ascii_lowercase().find("</script>") {
rest = &rest[start + end + 9..];
} else {
break;
}
}
result.push_str(rest);
result
}
export!(ArchiverGuest);

/// Conservative HTML whitespace minify (Record 172): drop
/// whitespace-only text between tags, collapse other runs to
/// one space. Content of <pre>/<textarea>/<script>/<style>
/// is passed through untouched.
fn minify_html_light(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    let lower = html.to_ascii_lowercase();
    let mut offset = 0usize;
    while !rest.is_empty() {
        if rest.starts_with('<') {
            // Verbatim elements: copy through the close tag.
            let verbatim = ["pre", "textarea", "script", "style"]
                .iter()
                .find(|tag| {
                    lower[offset..].starts_with(&format!("<{tag}"))
                        && matches!(
                            lower.as_bytes().get(offset + tag.len() + 1),
                            Some(b'>') | Some(b' ') | Some(b'\t') | Some(b'\n')
                        )
                });
            if let Some(tag) = verbatim {
                let close = format!("</{tag}>");
                if let Some(end) = lower[offset..].find(&close) {
                    let upto = end + close.len();
                    out.push_str(&rest[..upto]);
                    rest = &rest[upto..];
                    offset += upto;
                    continue;
                }
            }
            let end = rest.find('>').map(|i| i + 1).unwrap_or(rest.len());
            out.push_str(&rest[..end]);
            rest = &rest[end..];
            offset += end;
        } else {
            let end = rest.find('<').unwrap_or(rest.len());
            let text = &rest[..end];
            if text.trim().is_empty() {
                // Inter-tag whitespace: drop entirely.
            } else {
                let mut last_space = false;
                for c in text.chars() {
                    if c.is_whitespace() {
                        if !last_space {
                            out.push(' ');
                        }
                        last_space = true;
                    } else {
                        out.push(c);
                        last_space = false;
                    }
                }
            }
            rest = &rest[end..];
            offset += end;
        }
    }
    out
}

/// Conservative CSS minify (Record 172): strip comments and
/// collapse whitespace; drop spaces around punctuation.
fn minify_css_light(css: &str) -> String {
    let mut no_comments = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        no_comments.push_str(&rest[..start]);
        match rest[start..].find("*/") {
            Some(end) => rest = &rest[start + end + 2..],
            None => {
                rest = "";
                break;
            }
        }
    }
    no_comments.push_str(rest);
    let mut out = String::with_capacity(no_comments.len());
    let mut last_space = true;
    for c in no_comments.chars() {
        if c.is_whitespace() {
            if !last_space {
                out.push(' ');
            }
            last_space = true;
        } else {
            if "{}:;,>".contains(c) && out.ends_with(' ') {
                out.pop();
            }
            out.push(c);
            last_space = "{}:;,>".contains(c);
        }
    }
    out.trim().to_string()
}
