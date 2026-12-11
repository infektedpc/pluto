//! The shared Pluto command line (Stage 21, M9 stage 6): one
//! clap parser + one set of IPC request/response types, used by
//! BOTH the in-app DevTools terminal and the thin external `pluto`
//! binary, so the two front-ends can never drift apart. The
//! browser shell owns the one execution handler (see
//! `pluto_browser::cli`); this crate only parses and transports.
//!
//! The command list is deliberately an allow-list over things the
//! shell already does — there is no arbitrary OS exec, no
//! shell-out, and no `archive` command: capture needs the M10
//! capture-tab wiring, so it is omitted entirely rather than
//! shipped as a dead stub (see ARCHITECTURE.md Stage 21).

use clap::{Parser, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};

// ------------------------------------------------------------------ parser

/// The `pluto` command line: one parser for the external binary
/// and for the in-app terminal's input line (via
/// [`parse_command_line`], which feeds the same parser).
#[derive(Parser, Debug)]
#[command(
    name = "pluto",
    about = "Pluto browser command line — talk to a running Pluto",
    version,
    disable_version_flag = true
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: CliCommand,
}

/// One browser command. The variants are the allow-list: every
/// one wraps an existing shell method (see the shell's
/// `execute_cli_command`). Serde makes the same enum the IPC
/// payload, so the socket speaks exactly what the terminal does.
#[derive(Subcommand, Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum CliCommand {
    /// Set the theme preference: light, dark, or system.
    Theme {
        /// The theme to use.
        mode: ThemeMode,
    },
    /// Navigate the active tab — a URL, search words, or a
    /// bookmark keyword, exactly like the address bar.
    Go {
        /// The destination (words are joined with spaces).
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        target: Vec<String>,
    },
    /// List, switch, close, or open tabs (the vertical rail).
    Tab {
        #[command(subcommand)]
        action: TabAction,
    },
    /// Open or close the spatial canvas (Record 144, M10
    /// Rec 8): the zoomable tab view that replaces the page
    /// area. The canvas is chrome, not a navigation — opening
    /// it sends no resize to any worker.
    Canvas {
        #[command(subcommand)]
        action: CanvasAction,
    },
    /// List, add, or remove bookmarks.
    Bookmark {
        #[command(subcommand)]
        action: BookmarkAction,
    },
    /// Show recently visited URLs, newest first.
    History {
        /// How many entries to show (default 10).
        n: Option<usize>,
    },
    /// Reload the active tab.
    Reload,
    /// Go back in the active tab.
    Back,
    /// Go forward in the active tab.
    Forward,
    /// Go to the homepage.
    Home,
    /// Clear the active tab's network log.
    Network {
        #[command(subcommand)]
        action: NetworkAction,
    },
    /// Refresh the tracker-blocking lists (EasyList +
    /// EasyPrivacy) on the broker's shared loader (M10 Rec 1).
    /// The fetch is async: the answer is "refreshing…" and
    /// the per-list outcome lands in the log (and the in-app
    /// terminal panel) when it completes.
    Blocker {
        #[command(subcommand)]
        action: BlockerAction,
    },
    /// Clear the active tab's console lines.
    Console {
        #[command(subcommand)]
        action: ConsoleAction,
    },
    /// Hide the DevTools panel.
    #[command(name = "devtools")]
    DevTools {
        #[command(subcommand)]
        action: DevToolsAction,
    },
    /// Evaluate JavaScript in the active tab's page. Page
    /// privileges, like the Console REPL — the result appears
    /// in the Console tab.
    Js {
        /// The code to evaluate (words are joined with spaces).
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        code: Vec<String>,
    },
    /// Print the Pluto version and IPC protocol version.
    Version,
    /// Load, list, and drive native-Wasm extensions
    /// (Record 148, M10 Rec 11).
    Ext {
        #[command(subcommand)]
        action: ExtAction,
    },
}

/// The theme modes, spelled exactly like the persisted
/// preference keys (`light` / `dark` / `system`).
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[value(rename_all = "lowercase")]
pub enum ThemeMode {
    Light,
    Dark,
    System,
}

/// The `ext` subcommands (Record 148, M10 Rec 11): native-Wasm
/// extensions. `load` verifies the manifest + Ed25519
/// signature before anything runs; `popup` opens the
/// extension's popup as native widgets; `click` dispatches one
/// widget event and re-renders.
#[derive(Subcommand, Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ExtAction {
    /// Load an extension directory (manifest.toml + .wasm).
    Load {
        /// The extension directory.
        path: String,
    },
    /// List loaded extensions: id + name.
    List,
    /// Open an extension's popup (native widgets).
    Popup {
        /// The extension id.
        id: String,
    },
    /// Dispatch one widget event into the extension and
    /// re-render its popup: `ext click <id> <widget> [event]
    /// [value]` (event defaults to "click", value to "").
    Click {
        /// The extension id.
        id: String,
        /// The widget id.
        widget: String,
        /// The event type ("click" / "change").
        event: Option<String>,
        /// The new value ("" for clicks).
        value: Option<String>,
    },
}

/// The `tab` subcommands. A target is a 1-based rail index, or
/// a tab id — the shell tries the index first, then the id.
#[derive(Subcommand, Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum TabAction {
    /// List the tabs: index, title, URL (`*` = active).
    List,
    /// Activate a tab by index or id.
    Switch {
        /// The 1-based index or tab id.
        target: String,
    },
    /// Close a tab by index or id (the last tab cannot close).
    Close {
        /// The 1-based index or tab id.
        target: String,
    },
    /// Open a new tab (the homepage when no URL is given).
    Open {
        /// The URL to open.
        url: Option<String>,
    },
}

/// The `canvas` subcommands (Record 144, M10 Rec 8).
#[derive(Subcommand, Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum CanvasAction {
    /// Open the spatial canvas view (the header tab strip
    /// hides while it is open; Esc closes it).
    Open,
    /// Close the spatial canvas view, back to the page view.
    Close,
}

/// The `bookmark` subcommands.
#[derive(Subcommand, Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum BookmarkAction {
    /// List the bookmarks: title + URL.
    List,
    /// Add a bookmark — the current page when no URL is given.
    Add {
        /// The URL to bookmark.
        url: Option<String>,
        /// The title (words are joined with spaces).
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        title: Vec<String>,
    },
    /// Remove a bookmark by URL.
    Remove {
        /// The bookmark's URL.
        url: String,
    },
}

/// The `network` subcommands.
#[derive(Subcommand, Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum NetworkAction {
    /// Clear the active tab's network log.
    Clear,
}

/// The `blocker` subcommands (M10 Rec 1).
#[derive(Subcommand, Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum BlockerAction {
    /// Refresh the tracker lists now (EasyList + EasyPrivacy).
    /// The freshness gate (~4 h) still applies — a recent
    /// refresh is a no-op, reported as "skipped (recent)" per
    /// list. There is no force flag: the lists are fetched from
    /// their sources, and forcing a re-fetch would just
    /// re-download the same bytes.
    Refresh,
    /// Block stats for the active tab: requests seen, how many
    /// the filter blocked, and the other outcomes (Round 3,
    /// M10 Rec 10).
    Stats,
    /// Flip blocking for one site: disables it (writes
    /// `@@||host^$document` to the user list) when on, and
    /// re-enables it when off. With no host, the active tab's
    /// site. Takes effect on the next navigation — reload the
    /// page to see it (Round 3).
    Site {
        /// The site host; defaults to the active tab's site.
        host: Option<String>,
    },
}

/// The `console` subcommands.
#[derive(Subcommand, Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ConsoleAction {
    /// Clear the active tab's console lines.
    Clear,
}

/// The `devtools` subcommands.
#[derive(Subcommand, Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DevToolsAction {
    /// Hide the DevTools panel.
    Hide,
}

// ------------------------------------------------------------------ transport

/// One command over the Unix socket: the id lets the external
/// binary match a response to its request (it sends one per
/// invocation, id 1).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CliRequest {
    pub id: u64,
    pub command: CliCommand,
}

/// One command's answer: plain text either way — `ok` false
/// means the output is the error to show.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CliResponse {
    pub id: u64,
    pub ok: bool,
    pub output: String,
}

impl CliRequest {
    /// The JSON-lines encoding: one object per line.
    pub fn to_line(&self) -> String {
        format!("{}\n", serde_json::to_string(self).unwrap_or_default())
    }
}

impl CliResponse {
    /// The JSON-lines encoding: one object per line.
    pub fn to_line(&self) -> String {
        format!("{}\n", serde_json::to_string(self).unwrap_or_default())
    }
}

/// The Unix socket the browser listens on: `~/.pluto/pluto.sock`
/// — under HOME, never /tmp (wiped on reboot, instances
/// collide), per-user. `None` when there is no HOME.
pub fn cli_socket_path() -> Option<std::path::PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(
        std::path::PathBuf::from(home)
            .join(".pluto")
            .join("pluto.sock"),
    )
}

// ------------------------------------------------------------------ terminal input

/// Split a terminal input line into words: whitespace separates,
/// `'...'` and `"..."` quote (a quote joins words with spaces),
/// and `\` escapes the next character. An unterminated quote is
/// an error — the line is not run half-parsed.
pub fn split_command_line(line: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), '\\') => {
                // Inside quotes a backslash escapes the next char.
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            (Some(_), c) => current.push(c),
            (None, '\'') | (None, '"') => {
                quote = Some(c);
                in_word = true;
            }
            (None, '\\') => {
                if let Some(next) = chars.next() {
                    current.push(next);
                    in_word = true;
                }
            }
            (None, c) if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut current));
                    in_word = false;
                }
            }
            (None, c) => {
                current.push(c);
                in_word = true;
            }
        }
    }
    if quote.is_some() {
        return Err("unterminated quote".to_string());
    }
    if in_word {
        words.push(current);
    }
    Ok(words)
}

/// Parse one terminal input line into a command, through the
/// same clap parser the external binary uses. `Err` is text to
/// show the user (usage / the error, or the help text for
/// `help`); an empty string means the line was blank — a no-op
/// the terminal runs silently.
pub fn parse_command_line(line: &str) -> Result<CliCommand, String> {
    let argv = split_command_line(line)?;
    if argv.is_empty() {
        return Err(String::new());
    }
    let mut full = vec!["pluto".to_string()];
    full.extend(argv);
    match Cli::try_parse_from(full) {
        Ok(cli) => Ok(cli.command),
        Err(e) => Err(e.render().to_string()),
    }
}

/// Every spellable command, for Tab-completion: the bare group
/// names and the full subcommand spellings. A leaf command
/// carries no trailing space; a group name does, so completing
/// it leaves the cursor ready for the subcommand.
pub const COMMAND_SPELLINGS: &[&str] = &[
    "bookmark",
    "bookmark add",
    "bookmark list",
    "bookmark remove",
    "blocker",
    "blocker refresh",
    "blocker site",
    "blocker stats",
    "back",
    "canvas",
    "canvas close",
    "canvas open",
    "console",
    "console clear",
    "devtools",
    "devtools hide",
    "forward",
    "go",
    "help",
    "history",
    "home",
    "js",
    "network",
    "network clear",
    "reload",
    "tab",
    "tab close",
    "tab list",
    "tab open",
    "tab switch",
    "theme",
    "version",
];

/// The completion candidates for `prefix`: every spelling that
/// starts with it, in the table's order.
pub fn complete_command(prefix: &str) -> Vec<&'static str> {
    COMMAND_SPELLINGS
        .iter()
        .copied()
        .filter(|spelling| spelling.starts_with(prefix))
        .collect()
}

/// The longest common prefix of `candidates` (empty when there
/// are none, or when they share nothing).
pub fn common_prefix(candidates: &[&str]) -> String {
    let Some(first) = candidates.first() else {
        return String::new();
    };
    let mut prefix = first.to_string();
    for other in &candidates[1..] {
        let mut end = 0;
        for (a, b) in prefix.chars().zip(other.chars()) {
            if a != b {
                break;
            }
            end += a.len_utf8();
        }
        prefix.truncate(end);
        if prefix.is_empty() {
            break;
        }
    }
    prefix
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &str) -> CliCommand {
        parse_command_line(line).unwrap_or_else(|e| panic!("{line:?} failed to parse: {e}"))
    }

    #[test]
    fn every_command_parses() {
        assert_eq!(
            parse("theme dark"),
            CliCommand::Theme {
                mode: ThemeMode::Dark
            }
        );
        assert_eq!(
            parse("theme system"),
            CliCommand::Theme {
                mode: ThemeMode::System
            }
        );
        assert_eq!(
            parse("go example.com"),
            CliCommand::Go {
                target: vec!["example.com".to_string()]
            }
        );
        assert_eq!(
            parse("go hello world"),
            CliCommand::Go {
                target: vec!["hello".to_string(), "world".to_string()]
            }
        );
        assert_eq!(
            parse("tab list"),
            CliCommand::Tab {
                action: TabAction::List
            }
        );
        assert_eq!(
            parse("tab switch 2"),
            CliCommand::Tab {
                action: TabAction::Switch {
                    target: "2".to_string()
                }
            }
        );
        assert_eq!(
            parse("tab close 3"),
            CliCommand::Tab {
                action: TabAction::Close {
                    target: "3".to_string()
                }
            }
        );
        assert_eq!(
            parse("tab open"),
            CliCommand::Tab {
                action: TabAction::Open { url: None }
            }
        );
        assert_eq!(
            parse("tab open https://example.com"),
            CliCommand::Tab {
                action: TabAction::Open {
                    url: Some("https://example.com".to_string())
                }
            }
        );
        assert_eq!(
            parse("canvas open"),
            CliCommand::Canvas {
                action: CanvasAction::Open
            }
        );
        assert_eq!(
            parse("canvas close"),
            CliCommand::Canvas {
                action: CanvasAction::Close
            }
        );
        assert_eq!(
            parse("bookmark list"),
            CliCommand::Bookmark {
                action: BookmarkAction::List
            }
        );
        assert_eq!(
            parse("bookmark add"),
            CliCommand::Bookmark {
                action: BookmarkAction::Add {
                    url: None,
                    title: vec![]
                }
            }
        );
        assert_eq!(
            parse("bookmark remove https://example.com"),
            CliCommand::Bookmark {
                action: BookmarkAction::Remove {
                    url: "https://example.com".to_string()
                }
            }
        );
        assert_eq!(
            parse("history"),
            CliCommand::History { n: None }
        );
        assert_eq!(parse("history 5"), CliCommand::History { n: Some(5) });
        assert_eq!(parse("reload"), CliCommand::Reload);
        assert_eq!(parse("back"), CliCommand::Back);
        assert_eq!(parse("forward"), CliCommand::Forward);
        assert_eq!(parse("home"), CliCommand::Home);
        assert_eq!(
            parse("network clear"),
            CliCommand::Network {
                action: NetworkAction::Clear
            }
        );
        assert_eq!(
            parse("console clear"),
            CliCommand::Console {
                action: ConsoleAction::Clear
            }
        );
        assert_eq!(
            parse("devtools hide"),
            CliCommand::DevTools {
                action: DevToolsAction::Hide
            }
        );
        assert_eq!(
            parse("js document.title"),
            CliCommand::Js {
                code: vec!["document.title".to_string()]
            }
        );
        assert_eq!(parse("version"), CliCommand::Version);
        assert_eq!(
            parse("blocker refresh"),
            CliCommand::Blocker {
                action: BlockerAction::Refresh
            }
        );
        assert_eq!(
            parse("blocker stats"),
            CliCommand::Blocker {
                action: BlockerAction::Stats
            }
        );
        assert_eq!(
            parse("blocker site"),
            CliCommand::Blocker {
                action: BlockerAction::Site { host: None }
            }
        );
        assert_eq!(
            parse("blocker site example.com"),
            CliCommand::Blocker {
                action: BlockerAction::Site {
                    host: Some("example.com".to_string())
                }
            }
        );
    }

    #[test]
    fn quotes_join_words_and_escapes_work() {
        assert_eq!(
            parse("bookmark add https://example.com \"My Cool Page\""),
            CliCommand::Bookmark {
                action: BookmarkAction::Add {
                    url: Some("https://example.com".to_string()),
                    title: vec!["My Cool Page".to_string()],
                }
            }
        );
        assert_eq!(
            parse("go 'hello world'"),
            CliCommand::Go {
                target: vec!["hello world".to_string()]
            }
        );
        assert_eq!(
            parse_command_line("go \"unterminated"),
            Err("unterminated quote".to_string())
        );
        assert_eq!(parse_command_line("   "), Err(String::new()));
    }

    #[test]
    fn unknown_commands_fail_with_usage_not_a_panic() {
        let err = parse_command_line("frobnicate").unwrap_err();
        assert!(err.contains("unrecognized subcommand"), "{err}");
        let err = parse_command_line("theme purple").unwrap_err();
        assert!(err.contains("invalid value"), "{err}");
        let err = parse_command_line("tab").unwrap_err();
        assert!(err.contains("Usage"), "{err}");
    }

    #[test]
    fn archive_is_not_a_command() {
        // Stage 21: capture needs the M10 capture-tab wiring —
        // there is no `archive` command at all, in any spelling.
        for line in ["archive", "archive capture", "archive search", "archive list"] {
            let err = parse_command_line(line).unwrap_err();
            assert!(
                err.contains("unrecognized subcommand"),
                "{line:?} must fail as unknown: {err}"
            );
        }
        assert!(!COMMAND_SPELLINGS.iter().any(|s| s.contains("archive")));
    }

    #[test]
    fn help_renders_the_command_list() {
        let err = parse_command_line("help").unwrap_err();
        assert!(err.contains("theme"), "{err}");
        assert!(err.contains("tab"), "{err}");
        assert!(err.contains("canvas"), "{err}");
        assert!(err.contains("bookmark"), "{err}");
        assert!(err.contains("js"), "{err}");
    }

    #[test]
    fn completion_candidates() {
        assert_eq!(complete_command("t"), vec!["tab", "tab close", "tab list", "tab open", "tab switch", "theme"]);
        assert_eq!(
            complete_command("canvas"),
            vec!["canvas", "canvas close", "canvas open"]
        );
        assert_eq!(complete_command("canvas "), vec!["canvas close", "canvas open"]);
        assert_eq!(
            complete_command("tab "),
            vec!["tab close", "tab list", "tab open", "tab switch"]
        );
        assert_eq!(complete_command("tab s"), vec!["tab switch"]);
        assert_eq!(complete_command("zzz"), Vec::<&str>::new());
        assert_eq!(
            common_prefix(&["tab close", "tab list", "tab open", "tab switch"]),
            "tab "
        );
        assert_eq!(common_prefix(&["tab switch"]), "tab switch");
        assert_eq!(common_prefix(&[]), "");
    }

    #[test]
    fn socket_path_is_under_home_not_tmp() {
        let path = cli_socket_path().expect("HOME is set in tests");
        assert!(path.ends_with(".pluto/pluto.sock"), "{}", path.display());
        assert!(!path.starts_with("/tmp"));
    }

    #[test]
    fn request_response_json_lines_round_trip() {
        let req = CliRequest {
            id: 7,
            command: CliCommand::Theme {
                mode: ThemeMode::Light,
            },
        };
        let line = req.to_line();
        assert!(line.ends_with('\n'));
        let back: CliRequest = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(back.id, 7);
        assert_eq!(
            back.command,
            CliCommand::Theme {
                mode: ThemeMode::Light
            }
        );
        let resp = CliResponse {
            id: 7,
            ok: true,
            output: "theme: light".to_string(),
        };
        let back: CliResponse = serde_json::from_str(resp.to_line().trim()).unwrap();
        assert!(back.ok);
        assert_eq!(back.output, "theme: light");
    }
}
