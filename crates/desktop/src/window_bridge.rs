//! The window bridge between the remote panel and the native window.
//!
//! The panel can draw its own title bar. It can ask for window commands only:
//! move, resize from an edge, minimize, maximize or restore, and close.
//!
//! Trust model:
//! - The script message handler exists only in a private script world
//!   ([`WORLD`]). Page scripts and frames run in the main world and cannot
//!   see or call it. A script in that world is injected only into the top
//!   frame of the controller origin. It listens for fixed DOM events on the
//!   top document and posts a small number for each one. A subframe cannot
//!   dispatch events on the top document (the panel's embedded frames are
//!   sandboxed with an opaque origin), so it has no way to reach the handler.
//! - The native side also checks that the web view shows the controller
//!   origin, and accepts only numbers from a fixed list. It never converts
//!   a page value to a string.
//! - The OS title bar stays on until the loaded document registers its own
//!   title bar ([`TitleBar`]). Any navigation, reload, load failure or web
//!   process crash turns it back on.

use crate::Config;
use url::Url;

/// The name of the WebKit script message handler (private world only).
pub const HANDLER: &str = "entropyWindow";
/// The private script world that owns the handler.
pub const WORLD: &str = "entropy-window";
/// The DOM event that tells the panel the current window state.
pub const STATE_EVENT: &str = "entropy-desktop-state";
/// The prefix of the DOM events that the page wrapper sends.
pub const EVENT_PREFIX: &str = "entropy-window:";

/// The platform name the panel sees on `window.entropyDesktop.platform`.
#[cfg(target_os = "windows")]
const PLATFORM: &str = "windows";
/// See [`PLATFORM`]. WebViewGTK is the only other native shell today.
#[cfg(not(target_os = "windows"))]
const PLATFORM: &str = "linux";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    North,
    South,
    East,
    West,
    NorthEast,
    NorthWest,
    SouthEast,
    SouthWest,
}

const EDGES: [(&str, Edge); 8] = [
    ("n", Edge::North),
    ("s", Edge::South),
    ("e", Edge::East),
    ("w", Edge::West),
    ("ne", Edge::NorthEast),
    ("nw", Edge::NorthWest),
    ("se", Edge::SouthEast),
    ("sw", Edge::SouthWest),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowCommand {
    Drag,
    Minimize,
    ToggleMaximize,
    Close,
    Resize(Edge),
}

/// One message from the private-world script.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Message {
    Command(WindowCommand),
    /// The document starts (true) or stops (false) drawing its own title bar.
    TitleBar(bool),
}

/// Event name (after [`EVENT_PREFIX`]) and the code the private script posts.
fn table() -> Vec<(String, u32, Message)> {
    let mut rows = vec![
        ("drag".to_string(), 1, Message::Command(WindowCommand::Drag)),
        (
            "minimize".into(),
            2,
            Message::Command(WindowCommand::Minimize),
        ),
        (
            "toggle-maximize".into(),
            3,
            Message::Command(WindowCommand::ToggleMaximize),
        ),
        ("close".into(), 4, Message::Command(WindowCommand::Close)),
        ("titlebar-on".into(), 5, Message::TitleBar(true)),
        ("titlebar-off".into(), 6, Message::TitleBar(false)),
    ];
    for (i, (name, edge)) in EDGES.iter().enumerate() {
        rows.push((
            format!("resize-{name}"),
            10 + i as u32,
            Message::Command(WindowCommand::Resize(*edge)),
        ));
    }
    rows
}

impl Message {
    /// Reads one message code. The native side reads a page value only after
    /// JavaScriptCore reports a number, so no page string is ever copied.
    pub fn from_code(code: f64) -> Option<Self> {
        if !code.is_finite() || code.fract() != 0.0 || !(0.0..=255.0).contains(&code) {
            return None;
        }
        let code = code as u32;
        table()
            .into_iter()
            .find(|(_, c, _)| *c == code)
            .map(|(_, _, message)| message)
    }
}

/// True only when the page is on the configured controller origin
/// (same scheme, host and port, and no credentials in the URL).
pub fn accepts_sender(config: &Config, page_uri: Option<&str>) -> bool {
    page_uri
        .and_then(|uri| Url::parse(uri).ok())
        .is_some_and(|url| config.allows(&url))
}

/// True only when a navigation to `uri` may load at the top level or in a
/// child frame: an http(s) URL of the controller origin without credentials.
/// An unparseable URI and every other scheme fail closed, before the
/// document loads.
pub fn navigation_allowed(config: &Config, uri: &str) -> bool {
    Url::parse(uri).ok().is_some_and(|url| config.allows(&url))
}

/// Load events of the web view that change the title bar state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Load {
    /// A navigation or reload started.
    Started,
    /// A new document was committed. `trusted` is true for the controller origin.
    Committed { trusted: bool },
    /// The load failed.
    Failed,
    /// The web process ended.
    Terminated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// No trusted document yet, or a navigation is in progress.
    Loading,
    /// A trusted document is committed and has not registered a title bar.
    Document,
    /// The current document draws a working title bar.
    Active,
}

/// The decoration state of the window. The OS title bar is on unless the
/// current trusted document has registered its own title bar.
#[derive(Debug)]
pub struct TitleBar(Phase);

impl Default for TitleBar {
    fn default() -> Self {
        Self(Phase::Loading)
    }
}

impl TitleBar {
    /// True while the window must show the OS title bar and borders.
    pub fn decorated(&self) -> bool {
        self.0 != Phase::Active
    }

    /// True while the panel draws the title bar (sent to the page).
    pub fn active(&self) -> bool {
        self.0 == Phase::Active
    }

    pub fn on_load(&mut self, event: Load) {
        self.0 = match event {
            Load::Committed { trusted: true } => Phase::Document,
            _ => Phase::Loading,
        };
    }

    /// Applies one accepted message. Returns a window command to run.
    /// Commands run only while the current document has a title bar. A
    /// registration from a document that is being replaced is ignored.
    pub fn on_message(&mut self, message: Message) -> Option<WindowCommand> {
        match (message, self.0) {
            (Message::TitleBar(true), Phase::Document | Phase::Active) => {
                self.0 = Phase::Active;
                None
            }
            (Message::TitleBar(false), Phase::Active) => {
                self.0 = Phase::Document;
                None
            }
            (Message::Command(command), Phase::Active) => Some(command),
            _ => None,
        }
    }
}

fn js(value: &str) -> String {
    serde_json::to_string(value).expect("serialize a string")
}

/// The main-world script. It gives the top document of the controller origin
/// a frozen, read-only `window.entropyDesktop`. Its methods only dispatch
/// fixed DOM events on the document; it has no access to the handler.
///
/// WebView2 has no script worlds: on Windows the same script also forwards
/// those events to `window.chrome.webview`, and the native side enforces the
/// origin and code table instead of world isolation.
pub fn page_script(config: &Config, version: &str) -> String {
    let (origin, version, event, prefix, platform) = (
        js(&config.origin()),
        js(version),
        js(STATE_EVENT),
        js(EVENT_PREFIX),
        js(PLATFORM),
    );
    #[cfg(target_os = "windows")]
    let forwarding = {
        let codes = table()
            .into_iter()
            .map(|(name, code, _)| format!("[{}, {code}]", js(&name)))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            r#"
  for (const [name, code] of [{codes}]) {{
    document.addEventListener({prefix} + name, e => {{
      if (e.target === document && window.chrome && window.chrome.webview) {{
        window.chrome.webview.postMessage(code);
      }}
    }}, true);
  }};"#
        )
    };
    #[cfg(not(target_os = "windows"))]
    let forwarding = "";
    format!(
        r#"(() => {{
  if (window.top !== window || location.origin !== {origin} || 'entropyDesktop' in window) return;
  let maximized = false, titleBar = false;
  const edges = ['n', 's', 'e', 'w', 'ne', 'nw', 'se', 'sw'];
  const send = name => {{ document.dispatchEvent(new Event({prefix} + name)); }};
  const api = Object.freeze({{
    desktop: true,
    platform: {platform},
    version: {version},
    get maximized() {{ return maximized; }},
    get titleBar() {{ return titleBar; }},
    drag: () => send('drag'),
    minimize: () => send('minimize'),
    toggleMaximize: () => send('toggle-maximize'),
    close: () => send('close'),
    resize: edge => {{ if (edges.includes(edge)) send('resize-' + edge); }},
    setTitleBar: on => send(on === true ? 'titlebar-on' : 'titlebar-off'),
  }});
  Object.defineProperty(window, 'entropyDesktop', {{value: api, enumerable: false, configurable: false, writable: false}});
  window.addEventListener({event}, e => {{
    if (typeof e.detail?.maximized === 'boolean') maximized = e.detail.maximized;
    if (typeof e.detail?.titleBar === 'boolean') titleBar = e.detail.titleBar;
  }}, true);{forwarding}
}})();"#
    )
}

/// The private-world script. It is the only code that can post to the
/// handler. It forwards the fixed events of the top document as numbers.
///
/// WebView2 has no script worlds; [`page_script`] carries this forwarding on
/// Windows. The variant stays available so the bridge contract is testable on
/// every platform.
#[cfg(not(target_os = "windows"))]
pub fn world_script(config: &Config) -> String {
    let (origin, handler, prefix) = (js(&config.origin()), js(HANDLER), js(EVENT_PREFIX));
    let codes = table()
        .into_iter()
        .map(|(name, code, _)| format!("[{}, {code}]", js(&name)))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        r#"(() => {{
  if (window.top !== window || location.origin !== {origin}) return;
  const port = window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers[{handler}];
  if (!port) return;
  for (const [name, code] of [{codes}]) {{
    document.addEventListener({prefix} + name, e => {{ if (e.target === document) port.postMessage(code); }}, true);
  }}
}})();"#
    )
}

/// The WebView2 variant of [`world_script`]: `window.chrome.webview` is the
/// only post channel, and it is reachable from every frame and world.
#[cfg(target_os = "windows")]
pub fn world_script(config: &Config) -> String {
    let (origin, prefix) = (js(&config.origin()), js(EVENT_PREFIX));
    let codes = table()
        .into_iter()
        .map(|(name, code, _)| format!("[{}, {code}]", js(&name)))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        r#"(() => {{
  if (window.top !== window || location.origin !== {origin}) return;
  const port = window.chrome && window.chrome.webview;
  if (!port) return;
  for (const [name, code] of [{codes}]) {{
    document.addEventListener({prefix} + name, e => {{ if (e.target === document) port.postMessage(code); }}, true);
  }}
}})();"#
    )
}

/// The script that the native side runs to report a window state change.
pub fn state_script(maximized: bool, title_bar: bool) -> String {
    format!(
        "window.entropyDesktop && window.dispatchEvent(new CustomEvent({}, {{detail: {{maximized: {maximized}, titleBar: {title_bar}}}}}));",
        js(STATE_EVENT)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_the_listed_codes() {
        assert_eq!(
            Message::from_code(1.0),
            Some(Message::Command(WindowCommand::Drag))
        );
        assert_eq!(
            Message::from_code(4.0),
            Some(Message::Command(WindowCommand::Close))
        );
        assert_eq!(Message::from_code(5.0), Some(Message::TitleBar(true)));
        assert_eq!(Message::from_code(6.0), Some(Message::TitleBar(false)));
        assert_eq!(
            Message::from_code(16.0),
            Some(Message::Command(WindowCommand::Resize(Edge::SouthEast)))
        );
        for code in [
            0.0,
            7.0,
            9.0,
            18.0,
            -1.0,
            1.5,
            f64::NAN,
            f64::INFINITY,
            1e300,
            4294967297.0,
        ] {
            assert_eq!(Message::from_code(code), None, "{code}");
        }
        // Every event name has its own code.
        let rows = table();
        let mut codes = rows.iter().map(|r| r.1).collect::<Vec<_>>();
        codes.dedup();
        assert_eq!(codes.len(), rows.len());
    }

    #[test]
    fn navigation_policy_allows_only_the_controller_origin() {
        let config = Config::parse("https://panel.example.test:8443/panel/").unwrap();
        for uri in [
            "http://panel.example.test:8443/",
            "https://panel.example.test/",
            "https://panel.example.test:8444/",
            "https://panel.example.test:8443.evil.test/",
            "https://user:pw@panel.example.test:8443/",
            "ftp://panel.example.test:8443/",
            "file:///etc/passwd",
            "data:text/html,x",
            "about:blank",
            "",
            "not a url",
        ] {
            assert!(
                !navigation_allowed(&config, uri),
                "{uri:?} must fail closed"
            );
        }
        for uri in [
            "https://panel.example.test:8443/",
            "https://panel.example.test:8443/panel/board",
            "https://panel.example.test:8443/child",
        ] {
            assert!(navigation_allowed(&config, uri), "{uri:?} must load");
        }
    }

    #[test]
    fn accepts_only_the_controller_origin() {
        let config = Config::parse("https://panel.example.test:8443/panel/").unwrap();
        assert!(accepts_sender(
            &config,
            Some("https://panel.example.test:8443/")
        ));
        assert!(accepts_sender(
            &config,
            Some("https://panel.example.test:8443/panel/#board")
        ));
        for uri in [
            None,
            Some(""),
            Some("about:blank"),
            Some("about:srcdoc"),
            Some("https://panel.example.test/"),
            Some("http://panel.example.test:8443/"),
            Some("https://panel.example.test:8444/"),
            Some("https://panel.example.test:8443.evil.test/"),
            Some("https://user:pw@panel.example.test:8443/"),
            Some("file:///etc/passwd"),
            Some("data:text/html,<script></script>"),
            Some("blob:https://panel.example.test:8443/x"),
        ] {
            assert!(!accepts_sender(&config, uri), "{uri:?}");
        }
    }

    #[test]
    fn os_title_bar_stays_on_until_the_loaded_document_registers() {
        let mut bar = TitleBar::default();
        assert!(bar.decorated());
        // Before a trusted document: no registration and no commands.
        assert_eq!(bar.on_message(Message::TitleBar(true)), None);
        assert!(bar.decorated());
        bar.on_load(Load::Committed { trusted: false });
        bar.on_message(Message::TitleBar(true));
        assert!(bar.decorated(), "an untrusted document cannot register");
        bar.on_load(Load::Committed { trusted: true });
        assert!(bar.decorated(), "a loaded panel without a title bar");
        assert_eq!(
            bar.on_message(Message::Command(WindowCommand::Close)),
            None,
            "no commands before the title bar is registered"
        );
        bar.on_message(Message::TitleBar(true));
        assert!(!bar.decorated() && bar.active());
        assert_eq!(
            bar.on_message(Message::Command(WindowCommand::Minimize)),
            Some(WindowCommand::Minimize)
        );
    }

    #[test]
    fn os_title_bar_returns_on_navigation_failure_crash_and_unregister() {
        for event in [
            Load::Started,
            Load::Failed,
            Load::Terminated,
            Load::Committed { trusted: false },
            Load::Committed { trusted: true },
        ] {
            let mut bar = TitleBar::default();
            bar.on_load(Load::Committed { trusted: true });
            bar.on_message(Message::TitleBar(true));
            assert!(!bar.decorated());
            bar.on_load(event);
            assert!(bar.decorated(), "{event:?}");
            assert_eq!(bar.on_message(Message::Command(WindowCommand::Close)), None);
        }
        // A late registration from the old document during a navigation.
        let mut bar = TitleBar::default();
        bar.on_load(Load::Committed { trusted: true });
        bar.on_load(Load::Started);
        bar.on_message(Message::TitleBar(true));
        assert!(bar.decorated());
        // The panel stops drawing its title bar.
        bar.on_load(Load::Committed { trusted: true });
        bar.on_message(Message::TitleBar(true));
        bar.on_message(Message::TitleBar(false));
        assert!(bar.decorated());
        assert_eq!(bar.on_message(Message::Command(WindowCommand::Drag)), None);
    }

    #[test]
    fn scripts_are_bound_to_the_origin_and_the_handler_is_private() {
        let config = Config::parse("http://127.0.0.1:18390/").unwrap();
        let page = page_script(&config, "0.3.0\"</script>");
        assert!(page.contains(r#"location.origin !== "http://127.0.0.1:18390""#));
        assert!(page.contains(r#"version: "0.3.0\"</script>""#));
        assert!(page.contains("writable: false") && page.contains("Object.freeze"));
        assert!(page.contains("window.top !== window"));
        assert!(
            !page.contains("messageHandlers"),
            "the page script never touches the handler"
        );
        let world = world_script(&config);
        assert!(world.contains(r#"location.origin !== "http://127.0.0.1:18390""#));
        assert!(world.contains("window.top !== window"));
        assert!(world.contains("e.target === document"));
        assert!(world.contains(r#"["resize-se", 16]"#));
        assert_eq!(
            state_script(true, false),
            r#"window.entropyDesktop && window.dispatchEvent(new CustomEvent("entropy-desktop-state", {detail: {maximized: true, titleBar: false}}));"#
        );
    }
}
