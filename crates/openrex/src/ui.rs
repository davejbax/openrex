//! The app's screens and their drawing, independent of the window system so
//! they can run headless (for tests and screenshots).
//!
//! - The **launcher** asks for a server, connects, and lists its sessions.
//! - The **session** screen shows the active window's terminals in their
//!   layout, a tab bar of the session's windows, and a status bar.
//!
//! In touch mode (Android) the screens are laid out for fingers: bigger
//! targets, a bar of extra keys (Esc, Ctrl, arrows…) that a phone keyboard
//! lacks, and a menu for what desktop shortcuts do. On any small screen,
//! split panes that would be too small show one at a time.

use std::collections::HashMap;
use std::sync::Arc;

use ghostty_vt::Rgb;
use rex_client::{ClientInfo, Connector, Endpoint, SessionView, SplitDirection};
use tokio::sync::mpsc::UnboundedSender;
use ghostty_vt::{MouseAction, MouseButton};
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey};

use crate::clipboard::{Clipboard, Kind as ClipboardKind};
use crate::config::{Config, DEFAULT_FONT_SIZE};
use crate::controller::{Command, Connection, SessionChoice, SessionController, UiEvent, UiSink};
use crate::draw::{self, Canvas, Rect, TerminalLook};
use crate::font::{Fonts, Style};
use crate::input::{self, RawKey};
use crate::pane::{Pane, PaneStatus};

mod palette {
    use ghostty_vt::Rgb;
    pub const CHROME: Rgb = Rgb::new(0x1b, 0x1c, 0x20);
    pub const TAB: Rgb = Rgb::new(0x24, 0x26, 0x2c);
    pub const TAB_ACTIVE: Rgb = Rgb::new(0x33, 0x36, 0x3f);
    pub const TEXT: Rgb = Rgb::new(0xd4, 0xd6, 0xdc);
    pub const DIM: Rgb = Rgb::new(0x8a, 0x8f, 0x9c);
    pub const ACCENT: Rgb = Rgb::new(0x7a, 0xa2, 0xf7);
    pub const ERROR: Rgb = Rgb::new(0xf7, 0x76, 0x8e);
    pub const WARN: Rgb = Rgb::new(0xe0, 0xaf, 0x68);
    pub const FIELD: Rgb = Rgb::new(0x11, 0x12, 0x15);
    pub const SELECT: Rgb = Rgb::new(0x2d, 0x3f, 0x66);
    pub const SPLIT: Rgb = Rgb::new(0x3a, 0x3d, 0x46);
    pub const KEY: Rgb = Rgb::new(0x2a, 0x2c, 0x33);
}

/// What fills the parts of the window the UI doesn't cover.
pub const BACKDROP: Rgb = palette::CHROME;

/// Panes smaller than this (in cells) are shown one at a time.
const MIN_PANE_COLS: i32 = 30;
const MIN_PANE_ROWS: i32 = 6;

/// A key on the touch keybar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BarKey {
    Esc,
    Tab,
    Ctrl,
    Alt,
    Left,
    Down,
    Up,
    Right,
    Keyboard,
    Pipe,
    Dash,
    Slash,
    Tilde,
    Home,
    End,
    PageUp,
    PageDown,
    Menu,
}

const BAR_ROWS: [&[BarKey]; 2] = {
    use BarKey::*;
    [
        &[Esc, Tab, Ctrl, Alt, Left, Down, Up, Right, Keyboard],
        &[Pipe, Dash, Slash, Tilde, Home, End, PageUp, PageDown, Menu],
    ]
};

impl BarKey {
    fn label(self) -> &'static str {
        use BarKey::*;
        match self {
            Esc => "Esc",
            Tab => "Tab",
            Ctrl => "Ctrl",
            Alt => "Alt",
            Left => "←",
            Down => "↓",
            Up => "↑",
            Right => "→",
            Keyboard => "Kbd",
            Pipe => "|",
            Dash => "-",
            Slash => "/",
            Tilde => "~",
            Home => "Home",
            End => "End",
            PageUp => "PgUp",
            PageDown => "PgDn",
            Menu => "≡",
        }
    }

    /// The key press this key sends, for keys that send one.
    fn key_input(self) -> Option<KeyInput> {
        use BarKey::*;
        let named = |code, n| (code, Key::<winit::keyboard::SmolStr>::Named(n), None::<String>, false);
        let ch = |code, c: &str, base: &str, shift| (code, Key::Character(c.into()), Some(base.to_string()), shift);
        let (code, logical, base, shift) = match self {
            Esc => named(KeyCode::Escape, NamedKey::Escape),
            Tab => named(KeyCode::Tab, NamedKey::Tab),
            Left => named(KeyCode::ArrowLeft, NamedKey::ArrowLeft),
            Down => named(KeyCode::ArrowDown, NamedKey::ArrowDown),
            Up => named(KeyCode::ArrowUp, NamedKey::ArrowUp),
            Right => named(KeyCode::ArrowRight, NamedKey::ArrowRight),
            Home => named(KeyCode::Home, NamedKey::Home),
            End => named(KeyCode::End, NamedKey::End),
            PageUp => named(KeyCode::PageUp, NamedKey::PageUp),
            PageDown => named(KeyCode::PageDown, NamedKey::PageDown),
            Pipe => ch(KeyCode::Backslash, "|", "\\", true),
            Dash => ch(KeyCode::Minus, "-", "-", false),
            Slash => ch(KeyCode::Slash, "/", "/", false),
            Tilde => ch(KeyCode::Backquote, "~", "`", true),
            Ctrl | Alt | Keyboard | Menu => return None,
        };
        let text = match (&logical, self) {
            (Key::Character(c), _) => Some(c.to_string()),
            (_, Tab) => Some("\t".into()),
            _ => None,
        };
        Some(KeyInput {
            code: Some(code),
            unmodified: base.map(|b| Key::Character(b.into())).unwrap_or_else(|| logical.clone()),
            logical,
            text,
            pressed: true,
            repeat: false,
            mods: if shift { ModifiersState::SHIFT } else { ModifiersState::empty() },
            right_side: [false; 4],
        })
    }
}

/// What the touch menu offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MenuItem {
    NewTab,
    SplitRight,
    SplitBelow,
    ClosePane,
    NextPane,
    Copy,
    Paste,
    Bigger,
    Smaller,
    Sessions,
}

const MENU: [(MenuItem, &str); 10] = [
    (MenuItem::NewTab, "New tab"),
    (MenuItem::SplitRight, "Split right"),
    (MenuItem::SplitBelow, "Split below"),
    (MenuItem::ClosePane, "Close pane"),
    (MenuItem::NextPane, "Next pane"),
    (MenuItem::Copy, "Copy"),
    (MenuItem::Paste, "Paste"),
    (MenuItem::Bigger, "Bigger text"),
    (MenuItem::Smaller, "Smaller text"),
    (MenuItem::Sessions, "Sessions"),
];

/// How the screens are drawn: for a mouse or for fingers.
#[derive(Clone, Copy)]
struct Look {
    touch: bool,
    /// Pixels per density-independent pixel (the window's scale factor).
    dp: f32,
}

impl Look {
    /// The height of something a finger should be able to hit.
    fn target(&self, fonts: &Fonts) -> i32 {
        let ch = fonts.cell_h as i32;
        if self.touch { ((40.0 * self.dp) as i32).max(ch + 8) } else { ch + 4 }
    }
}

/// A key press, with everything both screens need.
#[derive(Clone, Debug)]
pub struct KeyInput {
    pub code: Option<KeyCode>,
    pub logical: Key,
    pub unmodified: Key,
    pub text: Option<String>,
    pub pressed: bool,
    pub repeat: bool,
    pub mods: ModifiersState,
    pub right_side: [bool; 4],
}

impl KeyInput {
    fn raw(&self) -> RawKey<'_> {
        RawKey {
            code: self.code,
            state: if self.pressed {
                winit::event::ElementState::Pressed
            } else {
                winit::event::ElementState::Released
            },
            repeat: self.repeat,
            text: self.text.as_deref(),
            unmodified: Some(&self.unmodified),
            mods: self.mods,
            right_side: self.right_side,
        }
    }

    fn ctrl_shift(&self) -> bool {
        self.mods.control_key() && self.mods.shift_key() && !self.mods.alt_key()
    }
}

enum LauncherMode {
    Server,
    Connecting,
    Sessions(Option<Connection>),
}

struct Launcher {
    input: String,
    /// Recent servers (Server mode) or sessions (Sessions mode).
    items: Vec<(String, String)>,
    selected: Option<usize>,
    mode: LauncherMode,
    server: String,
    error: Option<String>,
    item_rects: Vec<Rect>,
    field_rect: Rect,
    connect_rect: Rect,
    paste_rect: Rect,
    /// How far the list is scrolled, in pixels.
    scroll: i32,
}

impl Launcher {
    fn new(input: String, items: Vec<(String, String)>, selected: Option<usize>, server: String, error: Option<String>) -> Launcher {
        Launcher {
            input,
            items,
            selected,
            mode: LauncherMode::Server,
            server,
            error,
            item_rects: Vec::new(),
            field_rect: Rect::default(),
            connect_rect: Rect::default(),
            paste_rect: Rect::default(),
            scroll: 0,
        }
    }
}

struct SessionUi {
    server: String,
    session_id: String,
    cmd: Option<UnboundedSender<Command>>,
    view: SessionView,
    panes: HashMap<String, Arc<Pane>>,
    status: Option<String>,
    sent_sizes: HashMap<String, (u16, u16, (u16, u16))>,
    tab_rects: Vec<(Rect, String)>,
    plus_rect: Rect,
    /// Each visible pane: block, outer rect, and the terminal grid's rect.
    pane_rects: Vec<(String, Rect, Rect)>,
    /// The block the user clicked, until the server's view catches up.
    focus_hint: Option<String>,
    /// Rendered rows of each pane, reused between frames.
    caches: HashMap<String, draw::RowCache>,
    /// The pane whose text the left mouse button is selecting.
    selecting: Option<String>,
    /// Touch mode: the extra keys, the menu (when it's open), and the
    /// button that shows the next pane (when panes are shown one at a time).
    keybar_rects: Vec<(Rect, BarKey)>,
    menu_open: bool,
    menu_rects: Vec<(Rect, MenuItem)>,
    pane_switch_rect: Rect,
    /// Wheel movement not yet used, less than a whole line.
    wheel_rest: f64,
    /// The pane whose program gets mouse events while a button is held, and
    /// the button.
    reporting: Option<(String, ghostty_vt::MouseButton)>,
}

enum Screen {
    Launcher(Launcher),
    Session(SessionUi),
}

pub struct Ui {
    rt: tokio::runtime::Handle,
    sink: UiSink,
    pub config: Config,
    fonts: Fonts,
    scale: f32,
    screen: Screen,
    pub width: u32,
    pub height: u32,
    pub focused: bool,
    pub blink_on: bool,
    pub title: String,
    pub quit: bool,
    clipboard: Clipboard,
    /// Lay the screens out for fingers (Android).
    pub touch_mode: bool,
    /// Whether the window should show (true) or hide the on-screen keyboard,
    /// set when that should change. The window takes it.
    pub keyboard_request: Option<bool>,
    /// Modifiers tapped on the keybar, for the next key.
    sticky: ModifiersState,
    /// Pinch zoom not yet turned into a font size step.
    pinch: f64,
    /// A short note shown in the status bar until the next tap or key.
    toast: Option<String>,
    /// For timing clicks (double- and triple-click selection).
    epoch: std::time::Instant,
    /// Modifier keys held, for mouse events.
    pub mods: ModifiersState,
}

fn font_px(points: f32, scale: f32) -> f32 {
    points * scale * 96.0 / 72.0
}

impl Ui {
    pub fn new(rt: tokio::runtime::Handle, sink: UiSink, config: Config, scale: f32) -> Ui {
        let custom = config
            .font_path
            .as_deref()
            .map(|p| (p, config.font_bold_path.as_deref()));
        let fonts = Fonts::new(font_px(config.font_size, scale), custom);
        let mut items: Vec<(String, String)> = config
            .recent_servers
            .iter()
            .map(|s| (s.clone(), s.clone()))
            .collect();
        if let Some(local) = Endpoint::local_default() {
            let s = local.to_string();
            if !items.iter().any(|(v, _)| *v == s) {
                items.push((s.clone(), format!("This computer ({s})")));
            }
        }
        let input = items.first().map(|(v, _)| v.clone()).unwrap_or_default();
        let selected = if items.is_empty() { None } else { Some(0) };
        Ui {
            rt,
            sink,
            config,
            fonts,
            scale,
            screen: Screen::Launcher(Launcher::new(input, items, selected, String::new(), None)),
            width: 960,
            height: 600,
            focused: true,
            blink_on: true,
            title: "OpenRex".into(),
            quit: false,
            clipboard: Clipboard::default(),
            touch_mode: cfg!(target_os = "android"),
            keyboard_request: None,
            sticky: ModifiersState::empty(),
            pinch: 1.0,
            toast: None,
            epoch: std::time::Instant::now(),
            mods: ModifiersState::empty(),
        }
    }

    pub fn cell_size(&self) -> (u32, u32) {
        (self.fonts.cell_w, self.fonts.cell_h)
    }

    pub fn set_scale(&mut self, scale: f32) {
        self.scale = scale;
        self.fonts.set_px(font_px(self.config.font_size, scale));
    }

    fn adjust_font(&mut self, delta: f32) {
        self.config.font_size = if delta == 0.0 { DEFAULT_FONT_SIZE } else { (self.config.font_size + delta).clamp(6.0, 48.0) };
        self.fonts.set_px(font_px(self.config.font_size, self.scale));
        self.config.save();
    }

    /// Whether anything on screen has a blinking cursor.
    pub fn wants_blink(&self) -> bool {
        match &self.screen {
            Screen::Launcher(l) => matches!(l.mode, LauncherMode::Server),
            Screen::Session(s) => self.focused && !s.panes.is_empty(),
        }
    }

    pub fn in_session(&self) -> bool {
        matches!(self.screen, Screen::Session(_))
    }

    // ---- connecting -------------------------------------------------------

    /// Connect to `server` from the launcher (also used for `--server`).
    pub fn connect(&mut self, server: &str) {
        let Screen::Launcher(l) = &mut self.screen else { return };
        let ep: Endpoint = match server.parse() {
            Ok(ep) => ep,
            Err(e) => {
                l.error = Some(e.to_string());
                return;
            }
        };
        if cfg!(target_os = "android") && matches!(ep, Endpoint::Ssh(_)) && self.config.ssh_program.is_none() {
            l.error = Some(format!(
                "Android has no ssh, so {server} can't be reached over SSH. Connect over TCP or TLS instead \
                 (host:port, such as box.tailnet.ts.net:7297 behind Tailscale Serve)."
            ));
            return;
        }
        l.server = server.to_string();
        l.input = server.to_string();
        l.error = None;
        self.keyboard_request = Some(false);
        l.mode = LauncherMode::Connecting;
        let connector = Arc::new(Connector::with_ssh_options(ep, self.config.ssh_options()));
        let sink = self.sink.clone();
        let info = ClientInfo::app("OpenRex", env!("CARGO_PKG_VERSION"));
        self.rt.spawn(async move {
            let r = Connection::open(connector, info).await;
            sink(UiEvent::Connected(r));
        });
    }

    /// Open a session on the launcher's connection (also used for
    /// `--session`/`--new`). `session` may be an ID or a label.
    pub fn open_session(&mut self, choice: SessionChoice) {
        let Screen::Launcher(l) = &mut self.screen else { return };
        let LauncherMode::Sessions(conn) = &mut l.mode else { return };
        let Some(conn) = conn.take() else { return };
        let choice = match choice {
            SessionChoice::Existing(s) => SessionChoice::Existing(
                conn.sessions
                    .iter()
                    .find(|x| x.session_id == s || x.label == s)
                    .map(|x| x.session_id.clone())
                    .unwrap_or(s),
            ),
            other => other,
        };
        let server = l.server.clone();
        self.config.remember_server(&server);
        self.config.save();
        SessionController::spawn(&self.rt, conn, choice, self.sink.clone());
        self.screen = Screen::Session(SessionUi {
            server,
            session_id: String::new(),
            cmd: None,
            view: SessionView::default(),
            panes: HashMap::new(),
            status: Some("Opening session…".into()),
            sent_sizes: HashMap::new(),
            tab_rects: Vec::new(),
            plus_rect: Rect::default(),
            pane_rects: Vec::new(),
            caches: HashMap::new(),
            selecting: None,
            wheel_rest: 0.0,
            reporting: None,
            focus_hint: None,
            keybar_rects: Vec::new(),
            menu_open: false,
            menu_rects: Vec::new(),
            pane_switch_rect: Rect::default(),
        });
    }

    fn back_to_launcher(&mut self, server: String, error: Option<String>, reconnect: bool) {
        let items = self
            .config
            .recent_servers
            .iter()
            .map(|s| (s.clone(), s.clone()))
            .collect::<Vec<_>>();
        self.screen = Screen::Launcher(Launcher::new(server.clone(), items, None, server.clone(), error));
        self.title = "OpenRex".into();
        if reconnect {
            self.connect(&server);
        }
    }

    pub fn has_launcher_sessions(&self) -> bool {
        matches!(&self.screen, Screen::Launcher(Launcher { mode: LauncherMode::Sessions(Some(_)), .. }))
    }

    pub fn launcher_error(&self) -> Option<&str> {
        match &self.screen {
            Screen::Launcher(l) => l.error.as_deref(),
            _ => None,
        }
    }

    /// Each visible pane's block ID and screen text (for headless runs).
    pub fn pane_texts(&self) -> Vec<(String, String)> {
        let Screen::Session(s) = &self.screen else { return Vec::new() };
        let mut v: Vec<(String, String)> = s
            .panes
            .iter()
            .map(|(id, p)| {
                let mut st = p.lock();
                st.refresh();
                (id.clone(), st.frame.text())
            })
            .collect();
        v.sort();
        v
    }

    /// How many panes are showing a live terminal.
    pub fn live_panes(&self) -> usize {
        let Screen::Session(s) = &self.screen else { return 0 };
        s.panes
            .values()
            .filter(|p| p.lock().status == PaneStatus::Live)
            .count()
    }

    /// Detach from the session, if any. The session keeps running.
    pub fn detach(&mut self) {
        if let Screen::Session(s) = &self.screen {
            if let Some(c) = &s.cmd {
                let _ = c.send(Command::Detach);
            }
        }
    }

    // ---- events from the controller ----------------------------------------

    pub fn on_event(&mut self, ev: UiEvent) {
        match ev {
            UiEvent::Redraw => {}
            UiEvent::Connected(r) => {
                let Screen::Launcher(l) = &mut self.screen else { return };
                match r {
                    Ok(conn) => {
                        l.items = conn
                            .sessions
                            .iter()
                            .map(|s| (s.session_id.clone(), s.label.clone()))
                            .collect();
                        l.items.push((String::new(), "+ New session".into()));
                        l.selected = Some(0);
                        l.mode = LauncherMode::Sessions(Some(conn));
                    }
                    Err(e) => {
                        l.mode = LauncherMode::Server;
                        l.error = Some(e);
                    }
                }
            }
            UiEvent::SessionOpened { session_id, cmd } => {
                if let Screen::Session(s) = &mut self.screen {
                    s.session_id = session_id;
                    s.cmd = Some(cmd);
                    s.status = None;
                    s.sent_sizes.clear();
                }
            }
            UiEvent::View(v) => {
                if let Screen::Session(s) = &mut self.screen {
                    let win = v.active_window().map(|w| w.label.clone()).unwrap_or_default();
                    self.title = format!("{} — {} — OpenRex", v.label, win);
                    if let (Some(h), Some(w)) = (&s.focus_hint, v.active_window()) {
                        if w.focused_block_id.as_ref() == Some(h) || w.block(h).is_none() {
                            s.focus_hint = None;
                        }
                    }
                    s.view = v;
                }
            }
            UiEvent::PaneOpened(p) => {
                if let Screen::Session(s) = &mut self.screen {
                    s.sent_sizes.remove(&p.block_id);
                    s.panes.insert(p.block_id.clone(), p);
                }
            }
            UiEvent::PaneClosed(id) => {
                if let Screen::Session(s) = &mut self.screen {
                    s.caches.remove(&id);
                    s.panes.remove(&id);
                    s.sent_sizes.remove(&id);
                }
            }
            UiEvent::Status(m) => {
                if let Screen::Session(s) = &mut self.screen {
                    s.status = m;
                }
            }
            UiEvent::SessionEnded(reason) => {
                let server = match &self.screen {
                    Screen::Session(s) => s.server.clone(),
                    Screen::Launcher(l) => l.server.clone(),
                };
                self.back_to_launcher(server, Some(reason), false);
            }
        }
    }

    // ---- input --------------------------------------------------------------

    pub fn on_focus(&mut self, focused: bool) {
        self.focused = focused;
        if let Screen::Session(s) = &self.screen {
            if focused {
                if let Some(c) = &s.cmd {
                    let _ = c.send(Command::TakeOwnership);
                }
            }
        }
    }

    pub fn on_key(&mut self, mut k: KeyInput) {
        if !k.pressed {
            return;
        }
        self.toast = None;
        if k.code.is_none() {
            // Some keyboards (phones' especially) type characters that have
            // no key of their own; give the common ones the key they'd be on.
            k.code = k.text.as_deref().and_then(code_for_text);
        }
        // Modifiers tapped on the keybar apply to this key.
        if !self.sticky.is_empty() && !is_modifier(&k) {
            k.mods |= self.sticky;
            if self.sticky.control_key() {
                // As on a real keyboard, Ctrl+letter types no text.
                if let Key::Character(c) = &k.logical {
                    k.unmodified = Key::Character(c.to_lowercase().into());
                }
                k.text = None;
            }
            self.sticky = ModifiersState::empty();
        }
        // Font size works everywhere.
        if k.mods.control_key() && !k.mods.alt_key() {
            match k.code {
                Some(KeyCode::Equal | KeyCode::NumpadAdd) => return self.adjust_font(1.0),
                Some(KeyCode::Minus | KeyCode::NumpadSubtract) => return self.adjust_font(-1.0),
                Some(KeyCode::Digit0 | KeyCode::Numpad0) => return self.adjust_font(0.0),
                _ => {}
            }
        }
        if matches!(self.screen, Screen::Launcher(_)) {
            self.launcher_key(k);
        } else {
            self.session_key(k);
        }
    }

    pub fn on_text(&mut self, text: &str) {
        match &mut self.screen {
            Screen::Launcher(l) => {
                if matches!(l.mode, LauncherMode::Server) {
                    l.input.push_str(text);
                    l.selected = None;
                }
            }
            Screen::Session(s) => {
                if let (Some(cmd), Some(b)) = (&s.cmd, focused_block(s)) {
                    let _ = cmd.send(Command::Key { block_id: b, key: input::text_key(text) });
                }
            }
        }
    }

    fn launcher_key(&mut self, k: KeyInput) {
        let Screen::Launcher(l) = &mut self.screen else { return };
        let n = l.items.len();
        match &k.logical {
            Key::Named(NamedKey::Escape) => match l.mode {
                LauncherMode::Sessions(_) => {
                    let server = l.server.clone();
                    let err = l.error.take();
                    self.back_to_launcher(server, err, false);
                }
                _ => self.quit = true,
            },
            Key::Named(NamedKey::ArrowDown) if n > 0 => {
                l.selected = Some(l.selected.map_or(0, |i| (i + 1) % n));
                if matches!(l.mode, LauncherMode::Server) {
                    l.input = l.items[l.selected.unwrap()].0.clone();
                }
            }
            Key::Named(NamedKey::ArrowUp) if n > 0 => {
                l.selected = Some(l.selected.map_or(n - 1, |i| (i + n - 1) % n));
                if matches!(l.mode, LauncherMode::Server) {
                    l.input = l.items[l.selected.unwrap()].0.clone();
                }
            }
            Key::Named(NamedKey::Enter) => self.launcher_activate(),
            Key::Named(NamedKey::Backspace) if matches!(l.mode, LauncherMode::Server) => {
                if k.mods.control_key() {
                    l.input.clear();
                } else {
                    l.input.pop();
                }
                l.selected = None;
            }
            Key::Character(c) if matches!(l.mode, LauncherMode::Sessions(_)) && c.eq_ignore_ascii_case("n") => {
                self.open_session(SessionChoice::New(None));
            }
            Key::Character(c) if k.mods.control_key() && c.eq_ignore_ascii_case("v") => {
                if matches!(l.mode, LauncherMode::Server) {
                    if let Some(t) = self.clipboard.get_text() {
                        if let Screen::Launcher(l) = &mut self.screen {
                            l.input.push_str(t.trim());
                        }
                    }
                }
            }
            _ => {
                if !k.mods.control_key() && !k.mods.alt_key() {
                    if let Some(t) = &k.text {
                        let t: String = t.chars().filter(|c| !c.is_control()).collect();
                        if !t.is_empty() {
                            self.on_text(&t);
                        }
                    }
                }
            }
        }
    }

    fn launcher_activate(&mut self) {
        let Screen::Launcher(l) = &mut self.screen else { return };
        match l.mode {
            LauncherMode::Server => {
                let server = l.input.trim().to_string();
                if !server.is_empty() {
                    self.connect(&server);
                }
            }
            LauncherMode::Connecting => {}
            LauncherMode::Sessions(_) => {
                let Some(i) = l.selected else { return };
                let id = l.items[i].0.clone();
                if id.is_empty() {
                    self.open_session(SessionChoice::New(None));
                } else {
                    self.open_session(SessionChoice::Existing(id));
                }
            }
        }
    }

    fn session_key(&mut self, k: KeyInput) {
        let Screen::Session(s) = &mut self.screen else { return };
        let Some(cmd) = s.cmd.clone() else { return };
        let focused = focused_block(s);

        // App shortcuts.
        if k.ctrl_shift() {
            let handled = match k.code {
                Some(KeyCode::KeyT) => {
                    let _ = cmd.send(Command::NewWindow);
                    true
                }
                Some(KeyCode::KeyW) => {
                    if let Some(b) = &focused {
                        let _ = cmd.send(Command::CloseBlock(b.clone()));
                    }
                    true
                }
                Some(KeyCode::KeyE) | Some(KeyCode::KeyO) => {
                    if let Some(b) = &focused {
                        let direction = if k.code == Some(KeyCode::KeyE) {
                            SplitDirection::Right
                        } else {
                            SplitDirection::Below
                        };
                        let _ = cmd.send(Command::Split { block_id: b.clone(), direction });
                    }
                    true
                }
                Some(KeyCode::KeyV) => {
                    self.paste();
                    true
                }
                Some(KeyCode::KeyC) => {
                    self.copy_selection(false);
                    true
                }
                Some(KeyCode::KeyS) => {
                    let server = s.server.clone();
                    let _ = cmd.send(Command::Detach);
                    self.back_to_launcher(server, None, true);
                    true
                }
                _ => false,
            };
            if handled {
                return;
            }
        }
        // Windows conventions: Ctrl+V pastes, and Ctrl+C copies when there's
        // a selection (otherwise it goes to the program as usual).
        let ctrl_only = k.mods.control_key() && !k.mods.shift_key() && !k.mods.alt_key() && !k.mods.super_key();
        if ctrl_only && k.code == Some(KeyCode::KeyV) && self.config.ctrl_v_paste {
            return self.paste();
        }
        if ctrl_only && k.code == Some(KeyCode::KeyC) && self.copy_selection(true) {
            return;
        }
        let Screen::Session(s) = &mut self.screen else { return };
        if k.mods.control_key() && !k.mods.alt_key() {
            let step = match k.code {
                Some(KeyCode::Tab) => Some(if k.mods.shift_key() { -1 } else { 1 }),
                Some(KeyCode::PageDown) if !k.mods.shift_key() => Some(1),
                Some(KeyCode::PageUp) if !k.mods.shift_key() => Some(-1),
                _ => None,
            };
            if let Some(step) = step {
                let wins = s.view.windows();
                if let Some(i) = wins.iter().position(|w| w.window_id == s.view.active_window_id) {
                    let j = (i as i64 + step).rem_euclid(wins.len() as i64) as usize;
                    if let Some(id) = &wins[j].window_id {
                        let _ = cmd.send(Command::FocusWindow(id.clone()));
                    }
                }
                return;
            }
        }
        if k.mods.shift_key() && !k.mods.control_key() {
            match k.code {
                Some(KeyCode::Insert) => return self.paste(),
                Some(c @ (KeyCode::PageUp | KeyCode::PageDown | KeyCode::Home | KeyCode::End)) => {
                    if let Some(p) = focused.as_ref().and_then(|b| s.panes.get(b)) {
                        let mut st = p.lock();
                        let rows = st.frame.rows.max(2) as isize - 1;
                        if let Some(t) = st.term.as_mut() {
                            let _ = t.scroll(match c {
                                KeyCode::PageUp => ghostty_vt::Scroll::Delta(-rows),
                                KeyCode::PageDown => ghostty_vt::Scroll::Delta(rows),
                                KeyCode::Home => ghostty_vt::Scroll::Top,
                                _ => ghostty_vt::Scroll::Bottom,
                            });
                        }
                    }
                    return;
                }
                _ => {}
            }
        }

        let Some(block) = focused else { return };
        let key = input::to_rex_key(&k.raw()).or_else(|| {
            // A key we can't name that typed something: send the text.
            let text: String = k.text.as_deref()?.chars().filter(|c| !c.is_control()).collect();
            (!text.is_empty() && !k.mods.control_key() && !k.mods.alt_key()).then(|| input::text_key(&text))
        });
        if let Some(key) = key {
            // Typing returns the view to the live screen and drops the
            // selection.
            if let Some(p) = s.panes.get(&block) {
                let mut st = p.lock();
                let scrolled = st.scrolled;
                if let Some(t) = st.term.as_mut() {
                    if scrolled {
                        let _ = t.scroll(ghostty_vt::Scroll::Bottom);
                    }
                    t.clear_selection();
                }
            }
            let _ = cmd.send(Command::Key { block_id: block, key });
        }
    }

    /// Copy the focused pane's selection to the clipboard. With `clear`, the
    /// selection goes away too. Returns whether there was one.
    fn copy_selection(&mut self, clear: bool) -> bool {
        let Screen::Session(s) = &self.screen else { return false };
        let Some(p) = focused_block(s).and_then(|b| s.panes.get(&b).cloned()) else { return false };
        let text = {
            let mut st = p.lock();
            let Some(t) = st.term.as_mut() else { return false };
            let text = t.selection_text();
            if clear && text.is_some() {
                t.clear_selection();
            }
            text
        };
        let Some(text) = text else { return false };
        self.clipboard.set_text(text);
        true
    }

    fn paste(&mut self) {
        let Some(text) = self.clipboard.get_text() else { return };
        let Screen::Session(s) = &self.screen else { return };
        if let (Some(cmd), Some(b)) = (&s.cmd, focused_block(s)) {
            let _ = cmd.send(Command::Paste { block_id: b, text });
        }
    }

    /// Use a Wayland window's connection for the clipboard.
    ///
    /// # Safety
    ///
    /// `display` must be a live `wl_display` that outlives the UI.
    #[cfg(all(unix, not(any(target_os = "android", target_os = "macos", target_os = "ios"))))]
    pub unsafe fn use_wayland_clipboard(&mut self, display: *mut std::ffi::c_void) {
        // SAFETY: as the caller promises.
        unsafe { self.clipboard.use_wayland(display) }
    }

    pub fn on_click(&mut self, x: f64, y: f64) {
        match &mut self.screen {
            Screen::Launcher(l) => {
                if let Some(i) = l.item_rects.iter().position(|r| r.contains(x, y)) {
                    if l.selected == Some(i) || matches!(l.mode, LauncherMode::Sessions(_)) {
                        l.selected = Some(i);
                        if matches!(l.mode, LauncherMode::Server) {
                            l.input = l.items[i].0.clone();
                        }
                        self.launcher_activate();
                    } else {
                        l.selected = Some(i);
                        l.input = l.items[i].0.clone();
                    }
                }
            }
            Screen::Session(s) => {
                let Some(cmd) = &s.cmd else { return };
                if s.plus_rect.contains(x, y) {
                    let _ = cmd.send(Command::NewWindow);
                } else if let Some((_, w)) = s.tab_rects.iter().find(|(r, _)| r.contains(x, y)) {
                    let _ = cmd.send(Command::FocusWindow(w.clone()));
                } else if let Some((b, _, inner)) = s.pane_rects.iter().rev().find(|(_, r, _)| r.contains(x, y)) {
                    if focused_block(s).as_ref() != Some(b) {
                        s.focus_hint = Some(b.clone());
                        let _ = cmd.send(Command::FocusBlock(b.clone()));
                    }
                    let (b, inner) = (b.clone(), *inner);
                    if report_mouse(s, &self.fonts, self.mods, x, y, MouseAction::Press, Some(MouseButton::Left)) {
                        return;
                    }
                    // Start selecting text.
                    let time = self.epoch.elapsed().as_nanos() as u64;
                    let point = select_point(&self.fonts, inner, x, y);
                    if let Some(p) = s.panes.get(&b) {
                        if let Some(t) = p.lock().term.as_mut() {
                            let _ = t.select_press(point, time);
                            s.selecting = Some(b);
                        }
                    }
                }
            }
        }
    }

    /// The pointer moved. Returns whether that changed anything on screen.
    pub fn on_mouse_move(&mut self, x: f64, y: f64) -> bool {
        let Screen::Session(s) = &mut self.screen else { return false };
        let Some(b) = &s.selecting else {
            let button = s.reporting.as_ref().map(|(_, b)| *b);
            report_mouse(s, &self.fonts, self.mods, x, y, MouseAction::Motion, button);
            return false;
        };
        let (Some(p), Some((_, _, inner))) = (s.panes.get(b), s.pane_rects.iter().find(|(id, _, _)| id == b)) else {
            return false;
        };
        let point = select_point(&self.fonts, *inner, x, y);
        let mut st = p.lock();
        let rows = st.frame.rows as u32;
        if let Some(t) = st.term.as_mut() {
            let _ = t.select_drag(point, self.fonts.cell_w, rows * self.fonts.cell_h);
        }
        true
    }

    /// The left button came up.
    pub fn on_mouse_up(&mut self, x: f64, y: f64) {
        let Screen::Session(s) = &mut self.screen else { return };
        if s.reporting.is_some() {
            report_mouse(s, &self.fonts, self.mods, x, y, MouseAction::Release, Some(MouseButton::Left));
            return;
        }
        let Some(b) = s.selecting.take() else { return };
        let (Some(p), Some((_, _, inner))) = (s.panes.get(&b), s.pane_rects.iter().find(|(id, _, _)| *id == b)) else {
            return;
        };
        let point = select_point(&self.fonts, *inner, x, y);
        let selected = p.lock().term.as_mut().and_then(|t| {
            let _ = t.select_release(point);
            t.selection_text()
        });
        // On Linux, selecting text makes it the primary selection.
        if let Some(text) = selected.filter(|_| Clipboard::HAS_PRIMARY) {
            self.clipboard.set(ClipboardKind::Primary, text);
        }
    }

    /// Right-click: copy the selection if there is one, otherwise paste (as
    /// in Windows Terminal).
    /// A program that asked for mouse events gets the click instead.
    pub fn on_right_click(&mut self, x: f64, y: f64) {
        if let Screen::Session(s) = &mut self.screen {
            if report_mouse(s, &self.fonts, self.mods, x, y, MouseAction::Press, Some(MouseButton::Right)) {
                return;
            }
        }
        if self.in_session() && !self.copy_selection(true) {
            self.paste();
        }
    }

    /// Another button went down or up: report it to a program that asked
    /// for mouse events.
    pub fn on_other_button(&mut self, button: MouseButton, pressed: bool, x: f64, y: f64) {
        let Screen::Session(s) = &mut self.screen else { return };
        let action = if pressed { MouseAction::Press } else { MouseAction::Release };
        if pressed || s.reporting.as_ref().is_some_and(|(_, b)| *b == button) {
            if report_mouse(s, &self.fonts, self.mods, x, y, action, Some(button)) {
                return;
            }
        }
        // On Linux, the middle button pastes the primary selection into the
        // pane under the pointer.
        if pressed && button == MouseButton::Middle && Clipboard::HAS_PRIMARY {
            let Some(b) = s.pane_rects.iter().rev().find(|(_, r, _)| r.contains(x, y)).map(|(b, _, _)| b.clone())
            else {
                return;
            };
            let Some(text) = self.clipboard.get(ClipboardKind::Primary) else { return };
            if let Some(cmd) = &s.cmd {
                let _ = cmd.send(Command::Paste { block_id: b, text });
            }
        }
    }

    /// Scroll by `lines` (positive is down) over the point (x, y).
    ///
    /// As in other terminals: a program that asked for mouse events gets
    /// wheel events; on the alternate screen (full-screen programs) the
    /// wheel sends Up and Down arrows if the program left "alternate scroll"
    /// on (DEC mode 1007); otherwise it scrolls the scrollback. Shift always
    /// scrolls the scrollback.
    pub fn on_wheel(&mut self, x: f64, y: f64, lines: f64) {
        let Screen::Session(s) = &mut self.screen else { return };
        let Some((b, _, inner)) = s.pane_rects.iter().rev().find(|(_, r, _)| r.contains(x, y)).cloned() else {
            return;
        };
        let Some(p) = s.panes.get(&b).cloned() else { return };
        s.wheel_rest += lines;
        let n = s.wheel_rest.trunc();
        s.wheel_rest -= n;
        if n == 0.0 {
            return;
        }
        let count = (n.abs() as usize).min(50);
        let shift = self.mods.shift_key();
        let mut st = p.lock();
        let Some(t) = st.term.as_mut() else { return };
        if t.mouse_tracking() && !shift {
            let button = if n < 0.0 { MouseButton::WheelUp } else { MouseButton::WheelDown };
            let one = mouse_bytes(t, &self.fonts, inner, self.mods, x, y, MouseAction::Press, Some(button), false);
            drop(st);
            if !one.is_empty() {
                if let Some(cmd) = &s.cmd {
                    let data = String::from_utf8_lossy(&one).repeat(count);
                    let _ = cmd.send(Command::Write { block_id: b, data });
                }
            }
        } else if t.alternate_screen() && t.alternate_scroll() && !shift {
            drop(st);
            if let Some(cmd) = &s.cmd {
                for _ in 0..count {
                    let _ = cmd.send(Command::Key { block_id: b.clone(), key: input::arrow_key(n < 0.0) });
                }
            }
        } else {
            let _ = t.scroll(ghostty_vt::Scroll::Delta(n as isize));
        }
    }

    // ---- touch ----------------------------------------------------------------

    /// A finger tapped (x, y).
    pub fn on_tap(&mut self, x: f64, y: f64) {
        self.toast = None;
        match &mut self.screen {
            Screen::Launcher(l) => {
                let server_mode = matches!(l.mode, LauncherMode::Server);
                if server_mode && l.connect_rect.contains(x, y) {
                    self.launcher_activate();
                } else if server_mode && l.paste_rect.contains(x, y) {
                    if let Some(t) = self.clipboard.get_text() {
                        if let Screen::Launcher(l) = &mut self.screen {
                            l.input = t.trim().to_string();
                            l.selected = None;
                        }
                    }
                } else if server_mode && l.field_rect.contains(x, y) {
                    self.keyboard_request = Some(true);
                } else if let Some(i) = l.item_rects.iter().position(|r| r.contains(x, y)) {
                    l.selected = Some(i);
                    if server_mode {
                        l.input = l.items[i].0.clone();
                    }
                    self.launcher_activate();
                }
            }
            Screen::Session(s) => {
                if s.menu_open {
                    s.menu_open = false;
                    if let Some(&(_, item)) = s.menu_rects.iter().find(|(r, _)| r.contains(x, y)) {
                        self.menu_action(item);
                    }
                    return;
                }
                if let Some(&(_, key)) = s.keybar_rects.iter().find(|(r, _)| r.contains(x, y)) {
                    return self.bar_key(key);
                }
                if s.pane_switch_rect.contains(x, y) {
                    return self.menu_action(MenuItem::NextPane);
                }
                let Some(cmd) = &s.cmd else { return };
                if s.plus_rect.contains(x, y) {
                    let _ = cmd.send(Command::NewWindow);
                } else if let Some((_, w)) = s.tab_rects.iter().find(|(r, _)| r.contains(x, y)) {
                    let _ = cmd.send(Command::FocusWindow(w.clone()));
                } else if let Some((b, _, _)) = s.pane_rects.iter().rev().find(|(_, r, _)| r.contains(x, y)) {
                    let b = b.clone();
                    if focused_block(s).as_ref() != Some(&b) {
                        s.focus_hint = Some(b.clone());
                        let _ = cmd.send(Command::FocusBlock(b.clone()));
                    }
                    if let Some(p) = s.panes.get(&b) {
                        if let Some(t) = p.lock().term.as_mut() {
                            t.clear_selection();
                        }
                    }
                    self.keyboard_request = Some(true);
                }
            }
        }
    }

    /// A finger was held still at (x, y): select the word there, or paste
    /// into the launcher's server field.
    pub fn on_long_press(&mut self, x: f64, y: f64) {
        match &mut self.screen {
            Screen::Launcher(l) => {
                if matches!(l.mode, LauncherMode::Server) && l.field_rect.contains(x, y) {
                    if let Some(t) = self.clipboard.get_text() {
                        if let Screen::Launcher(l) = &mut self.screen {
                            l.input = t.trim().to_string();
                            l.selected = None;
                        }
                    }
                }
            }
            Screen::Session(s) => {
                if s.menu_open {
                    return;
                }
                let Some((b, _, inner)) = s.pane_rects.iter().rev().find(|(_, r, _)| r.contains(x, y)).cloned() else {
                    return;
                };
                if focused_block(s).as_ref() != Some(&b) {
                    s.focus_hint = Some(b.clone());
                    if let Some(cmd) = &s.cmd {
                        let _ = cmd.send(Command::FocusBlock(b.clone()));
                    }
                }
                let point = select_point(&self.fonts, inner, x, y);
                let time = self.epoch.elapsed().as_nanos() as u64;
                if let Some(p) = s.panes.get(&b) {
                    if let Some(t) = p.lock().term.as_mut() {
                        // Press twice, as a double-click does, to select a
                        // word; dragging then extends it word by word.
                        let _ = t.select_press(point, time);
                        let _ = t.select_release(point);
                        let _ = t.select_press(point, time + 1_000_000);
                        s.selecting = Some(b);
                    }
                }
            }
        }
    }

    /// The finger that long-pressed moved: extend the selection.
    pub fn on_select_drag(&mut self, x: f64, y: f64) -> bool {
        self.on_mouse_move(x, y)
    }

    /// The finger that was selecting came up: copy what it selected.
    pub fn on_select_end(&mut self, x: f64, y: f64) {
        let was_selecting = matches!(&self.screen, Screen::Session(s) if s.selecting.is_some());
        self.on_mouse_up(x, y);
        if was_selecting && self.copy_selection(false) {
            self.toast = Some("Copied".into());
        }
    }

    /// A one-finger drag: scroll what's under (x, y) by `lines`.
    pub fn on_touch_scroll(&mut self, x: f64, y: f64, lines: f64) {
        match &mut self.screen {
            Screen::Launcher(l) => l.scroll = (l.scroll + (lines * self.fonts.cell_h as f64) as i32).max(0),
            Screen::Session(s) => {
                if !s.menu_open {
                    self.on_wheel(x, y, lines);
                }
            }
        }
    }

    /// Two fingers pinched by `factor`: change the font size in steps.
    pub fn on_pinch(&mut self, factor: f64) {
        self.pinch *= factor;
        while self.pinch > 1.15 {
            self.pinch /= 1.15;
            self.adjust_font(1.0);
        }
        while self.pinch < 1.0 / 1.15 {
            self.pinch *= 1.15;
            self.adjust_font(-1.0);
        }
    }

    /// Android's Back button. Returns false when there's nothing left to go
    /// back from (the app should close).
    pub fn on_back(&mut self) -> bool {
        match &mut self.screen {
            Screen::Session(s) => {
                if s.menu_open {
                    s.menu_open = false;
                } else {
                    self.menu_action(MenuItem::Sessions);
                }
                true
            }
            Screen::Launcher(l) => match l.mode {
                LauncherMode::Sessions(_) | LauncherMode::Connecting => {
                    let server = l.server.clone();
                    self.back_to_launcher(server, None, false);
                    true
                }
                LauncherMode::Server => false,
            },
        }
    }

    fn bar_key(&mut self, key: BarKey) {
        match key {
            BarKey::Ctrl => self.sticky.toggle(ModifiersState::CONTROL),
            BarKey::Alt => self.sticky.toggle(ModifiersState::ALT),
            BarKey::Keyboard => self.keyboard_request = Some(true),
            BarKey::Menu => {
                if let Screen::Session(s) = &mut self.screen {
                    s.menu_open = true;
                }
            }
            _ => {
                if let Some(k) = key.key_input() {
                    self.on_key(k);
                }
            }
        }
    }

    fn menu_action(&mut self, item: MenuItem) {
        let Screen::Session(s) = &mut self.screen else { return };
        let Some(cmd) = s.cmd.clone() else {
            // Still opening: the only way is back.
            if item == MenuItem::Sessions {
                let server = s.server.clone();
                self.back_to_launcher(server, None, false);
            }
            return;
        };
        let focused = focused_block(s);
        match item {
            MenuItem::NewTab => {
                let _ = cmd.send(Command::NewWindow);
            }
            MenuItem::SplitRight | MenuItem::SplitBelow => {
                if let Some(b) = focused {
                    let direction =
                        if item == MenuItem::SplitRight { SplitDirection::Right } else { SplitDirection::Below };
                    let _ = cmd.send(Command::Split { block_id: b, direction });
                }
            }
            MenuItem::ClosePane => {
                if let Some(b) = focused {
                    let _ = cmd.send(Command::CloseBlock(b));
                }
            }
            MenuItem::NextPane => {
                let Some(w) = s.view.active_window() else { return };
                let blocks: Vec<String> = w.placements().into_iter().map(|(b, _)| b).collect();
                if blocks.len() > 1 {
                    let i = focused.and_then(|f| blocks.iter().position(|b| *b == f)).unwrap_or(0);
                    let next = blocks[(i + 1) % blocks.len()].clone();
                    s.focus_hint = Some(next.clone());
                    let _ = cmd.send(Command::FocusBlock(next));
                }
            }
            MenuItem::Copy => {
                if self.copy_selection(true) {
                    self.toast = Some("Copied".into());
                }
            }
            MenuItem::Paste => self.paste(),
            MenuItem::Bigger => self.adjust_font(1.0),
            MenuItem::Smaller => self.adjust_font(-1.0),
            MenuItem::Sessions => {
                let server = s.server.clone();
                let _ = cmd.send(Command::Detach);
                self.back_to_launcher(server, None, true);
            }
        }
    }

    // ---- drawing --------------------------------------------------------------

    pub fn resize(&mut self, w: u32, h: u32) {
        self.width = w.max(1);
        self.height = h.max(1);
    }

    /// Draw everything into `buf` (`width * height` pixels, 0RGB).
    pub fn draw(&mut self, buf: &mut [u32]) {
        let (w, h) = (self.width, self.height);
        let mut canvas = Canvas::new(buf, w, h);
        let fonts = &mut self.fonts;
        let look = Look { touch: self.touch_mode, dp: self.scale };
        match &mut self.screen {
            Screen::Launcher(l) => draw_launcher(&mut canvas, fonts, l, self.blink_on, look),
            Screen::Session(s) => {
                let bar = Bar { sticky: self.sticky, toast: self.toast.as_deref() };
                draw_session(&mut canvas, fonts, s, self.focused, self.blink_on, look, bar);
            }
        }
    }
}

fn is_modifier(k: &KeyInput) -> bool {
    matches!(
        k.logical,
        Key::Named(NamedKey::Shift | NamedKey::Control | NamedKey::Alt | NamedKey::Super | NamedKey::AltGraph)
    )
}

/// The US-layout key that types `text`, for keyboards that don't say.
fn code_for_text(text: &str) -> Option<KeyCode> {
    let mut it = text.chars();
    let (Some(c), None) = (it.next(), it.next()) else { return None };
    use KeyCode::*;
    const LETTERS: [KeyCode; 26] = [
        KeyA, KeyB, KeyC, KeyD, KeyE, KeyF, KeyG, KeyH, KeyI, KeyJ, KeyK, KeyL, KeyM, KeyN, KeyO, KeyP, KeyQ, KeyR,
        KeyS, KeyT, KeyU, KeyV, KeyW, KeyX, KeyY, KeyZ,
    ];
    const DIGITS: [KeyCode; 10] = [Digit0, Digit1, Digit2, Digit3, Digit4, Digit5, Digit6, Digit7, Digit8, Digit9];
    Some(match c.to_ascii_lowercase() {
        c @ 'a'..='z' => LETTERS[(c as u8 - b'a') as usize],
        c @ '0'..='9' => DIGITS[(c as u8 - b'0') as usize],
        ' ' => Space,
        '-' | '_' => Minus,
        '=' | '+' => Equal,
        '[' | '{' => BracketLeft,
        ']' | '}' => BracketRight,
        '\\' | '|' => Backslash,
        ';' | ':' => Semicolon,
        '\'' | '"' => Quote,
        ',' | '<' => Comma,
        '.' | '>' => Period,
        '/' | '?' => Slash,
        '`' | '~' => Backquote,
        '!' => Digit1,
        '@' => Digit2,
        '#' => Digit3,
        '$' => Digit4,
        '%' => Digit5,
        '^' => Digit6,
        '&' => Digit7,
        '*' => Digit8,
        '(' => Digit9,
        ')' => Digit0,
        _ => return None,
    })
}

/// `s` cut to `max` characters, with an ellipsis if it was longer.
fn fit(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// `s` broken into lines of at most `max` characters, at spaces where it can.
fn wrap(s: &str, max: usize) -> Vec<String> {
    let max = max.max(1);
    let mut lines = Vec::new();
    for para in s.lines() {
        let mut line = String::new();
        for word in para.split(' ') {
            let (n, w) = (line.chars().count(), word.chars().count());
            if n > 0 && n + 1 + w > max {
                lines.push(std::mem::take(&mut line));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
            while line.chars().count() > max {
                let head: String = line.chars().take(max).collect();
                line = line.chars().skip(max).collect();
                lines.push(head);
            }
        }
        lines.push(line);
    }
    lines
}

/// Encode a mouse event at window point (x, y) for the terminal in `inner`.
#[allow(clippy::too_many_arguments)]
fn mouse_bytes(
    t: &mut ghostty_vt::Terminal,
    fonts: &Fonts,
    inner: Rect,
    mods: ModifiersState,
    x: f64,
    y: f64,
    action: MouseAction,
    button: Option<MouseButton>,
    any_button_pressed: bool,
) -> Vec<u8> {
    t.encode_mouse(ghostty_vt::MouseReport {
        action,
        button,
        mods: ghostty_vt::MouseMods { shift: mods.shift_key(), ctrl: mods.control_key(), alt: mods.alt_key() },
        x: (x - inner.x as f64) as f32,
        y: (y - inner.y as f64) as f32,
        cell_width: fonts.cell_w,
        cell_height: fonts.cell_h,
        any_button_pressed,
    })
    .unwrap_or_default()
}

/// Send a mouse event to the program in the pane under (x, y), or in the
/// pane that has the pointer while a button is held, if that program asked
/// for mouse events. Holding Shift keeps clicks for selecting text, as in
/// other terminals. Returns whether the event went to the program.
fn report_mouse(
    s: &mut SessionUi,
    fonts: &Fonts,
    mods: ModifiersState,
    x: f64,
    y: f64,
    action: MouseAction,
    button: Option<MouseButton>,
) -> bool {
    let target = match &s.reporting {
        Some((b, _)) => s.pane_rects.iter().find(|(id, _, _)| id == b),
        None => s.pane_rects.iter().rev().find(|(_, r, _)| r.contains(x, y)),
    };
    let Some((b, _, inner)) = target.cloned() else { return false };
    let Some(p) = s.panes.get(&b).cloned() else { return false };
    let mut st = p.lock();
    let Some(t) = st.term.as_mut() else { return false };
    if !t.mouse_tracking() || (mods.shift_key() && s.reporting.is_none()) {
        return false;
    }
    let held = match action {
        MouseAction::Press => true,
        MouseAction::Release => false,
        MouseAction::Motion => s.reporting.is_some(),
    };
    let bytes = mouse_bytes(t, fonts, inner, mods, x, y, action, button, held);
    drop(st);
    match (action, button) {
        (MouseAction::Press, Some(b2)) => s.reporting = Some((b.clone(), b2)),
        (MouseAction::Release, _) => s.reporting = None,
        _ => {}
    }
    if !bytes.is_empty() {
        if let Some(cmd) = &s.cmd {
            let _ = cmd.send(Command::Write { block_id: b, data: String::from_utf8_lossy(&bytes).into_owned() });
        }
    }
    true
}

/// The cell under (x, y) in a terminal grid at `inner`, for selection.
fn select_point(fonts: &Fonts, inner: Rect, x: f64, y: f64) -> ghostty_vt::SelectPoint {
    let (rx, ry) = (x - inner.x as f64, y - inner.y as f64);
    ghostty_vt::SelectPoint {
        col: (rx / fonts.cell_w as f64).floor().clamp(0.0, u16::MAX as f64) as u16,
        row: (ry / fonts.cell_h as f64).floor().clamp(0.0, u16::MAX as f64) as u16,
        x: rx,
        y: ry,
    }
}

fn focused_block(s: &SessionUi) -> Option<String> {
    let w = s.view.active_window();
    if let Some(h) = &s.focus_hint {
        if s.panes.contains_key(h) || w.is_some_and(|w| w.block(h).is_some() || w.placements().iter().any(|(b, _)| b == h)) {
            return Some(h.clone());
        }
    }
    let w = w?;
    w.focused_block_id
        .clone()
        .or_else(|| w.placements().first().map(|(b, _)| b.clone()))
}

/// Text centred in `r`.
fn centered(c: &mut Canvas, fonts: &mut Fonts, text: &str, r: Rect, fg: Rgb, style: Style) {
    let cw = fonts.cell_w as i32;
    let max = (r.w / cw.max(1)).max(0) as usize;
    let text = fit(text, max);
    let tw = text.chars().count() as i32 * cw;
    let top = r.y + (r.h - fonts.cell_h as i32) / 2;
    c.text(fonts, &text, r.x + (r.w - tw) / 2, top, fg, style);
}

fn button(c: &mut Canvas, fonts: &mut Fonts, label: &str, r: Rect, fg: Rgb, bg: Rgb) {
    c.fill(r, bg);
    c.outline(r, palette::SPLIT, 1);
    centered(c, fonts, label, r, fg, Style::REGULAR);
}

fn draw_launcher(c: &mut Canvas, fonts: &mut Fonts, l: &mut Launcher, blink_on: bool, look: Look) {
    c.fill(Rect::new(0, 0, c.width, c.height), palette::CHROME);
    let cw = fonts.cell_w as i32;
    let ch = fonts.cell_h as i32;
    let panel_w = (64 * cw).min(c.width - 2 * cw).max(cw);
    let cols = (panel_w / cw).max(1) as usize;
    let x = ((c.width - panel_w) / 2).max(cw.min(c.width / 8));
    let mut y = if look.touch { (c.height / 10).clamp(ch / 2, 3 * ch) } else { (c.height / 6).max(ch) };
    let bold = Style { bold: true, italic: false };
    let target = look.target(fonts);
    let narrow = cols < 40;

    c.text(fonts, "OpenRex", x, y, palette::ACCENT, bold);
    y += ch;
    let subtitle = match &l.mode {
        LauncherMode::Server => "Connect to a Rex server".to_string(),
        LauncherMode::Connecting => format!("Connecting to {}…", l.server),
        LauncherMode::Sessions(_) => format!("Sessions on {}", l.server),
    };
    for line in wrap(&subtitle, cols) {
        c.text(fonts, &line, x, y, palette::DIM, Style::REGULAR);
        y += ch;
    }
    y += ch;

    l.field_rect = Rect::default();
    l.connect_rect = Rect::default();
    l.paste_rect = Rect::default();
    if matches!(l.mode, LauncherMode::Server | LauncherMode::Connecting) {
        // The label goes above the field when there's no room beside it.
        let fx = if narrow {
            c.text(fonts, "Server", x, y, palette::TEXT, Style::REGULAR);
            y += ch + ch / 2;
            x + 4
        } else {
            c.text(fonts, "Server", x, y + (target - 4 - ch) / 2, palette::TEXT, Style::REGULAR);
            x + 8 * cw
        };
        let fh = target.max(ch + 6);
        let field = Rect::new(fx - 4, y - 3, x + panel_w - (fx - 4), fh);
        let ty = field.y + (fh - ch) / 2;
        c.fill(field, palette::FIELD);
        c.outline(field, palette::SPLIT, 1);
        l.field_rect = field;
        let visible = (field.w / cw - 2).max(1) as usize;
        let shown: String = {
            let chars: Vec<char> = l.input.chars().collect();
            chars[chars.len().saturating_sub(visible)..].iter().collect()
        };
        let end = c.text(fonts, &shown, fx, ty, palette::TEXT, Style::REGULAR);
        if blink_on && matches!(l.mode, LauncherMode::Server) {
            c.fill(Rect::new(end, ty, 2, ch), palette::ACCENT);
        }
        y = field.y + field.h + ch;
        if look.touch && matches!(l.mode, LauncherMode::Server) {
            let gap = cw;
            let bw = (panel_w - gap) / 2;
            l.connect_rect = Rect::new(x - 4, y, bw, target);
            l.paste_rect = Rect::new(x - 4 + bw + gap, y, bw, target);
            button(c, fonts, "Connect", l.connect_rect, palette::FIELD, palette::ACCENT);
            button(c, fonts, "Paste", l.paste_rect, palette::TEXT, palette::KEY);
            y += target + ch;
        }
        let examples = if cfg!(target_os = "android") {
            "Examples: box.tailnet.ts.net:7297   devbox:7297   https://devbox"
        } else {
            "Examples: ssh://me@devbox   devbox   devbox:7297 (TCP/Tailscale)"
        };
        for line in wrap(examples, cols) {
            c.text(fonts, &line, x, y, palette::DIM, Style::REGULAR);
            y += ch;
        }
        y += ch;
    }

    // What goes below the list, measured first so the list can scroll
    // above it when it doesn't fit.
    let hint = l.mode_hint(look.touch);
    let mut footer: Vec<(String, Rgb)> = wrap(hint, cols).into_iter().map(|t| (t, palette::DIM)).collect();
    if let Some(e) = &l.error {
        footer.push((String::new(), palette::DIM));
        footer.extend(wrap(e, cols).into_iter().take(12).map(|t| (t, palette::ERROR)));
    }

    l.item_rects.clear();
    if !l.items.is_empty() && !matches!(l.mode, LauncherMode::Connecting) {
        if matches!(l.mode, LauncherMode::Server) {
            c.text(fonts, "Recent", x, y, palette::DIM, Style::REGULAR);
            y += ch + ch / 2;
        }
        let item_h = if look.touch { target } else { ch + 4 };
        let step = item_h + 2;
        let list_h = l.items.len() as i32 * step;
        // Room for the list: down to the footer, but at least a few items.
        let room = (c.height - y - (footer.len() as i32 + 1) * ch).max(3 * step).min(list_h);
        l.scroll = l.scroll.clamp(0, (list_h - room).max(0));
        let area = Rect::new(0, y - 2, c.width, room);
        c.set_clip(Some(area));
        for (i, (_, label)) in l.items.iter().enumerate() {
            let top = y - l.scroll + i as i32 * step;
            let r = Rect::new(x - 4, top - 2, panel_w, item_h);
            if top + item_h < area.y || top > area.y + area.h {
                l.item_rects.push(Rect::default());
                continue;
            }
            if l.selected == Some(i) {
                c.fill(r, palette::SELECT);
            } else if look.touch {
                c.fill(r, palette::TAB);
            }
            let marker = if l.selected == Some(i) { "▸ " } else { "  " };
            let color = if label.starts_with('+') { palette::ACCENT } else { palette::TEXT };
            let text = fit(&format!("{marker}{label}"), cols);
            c.text(fonts, &text, x, top + (item_h - 4 - ch) / 2, color, Style::REGULAR);
            // Only the visible part of a row can be tapped.
            let y0 = r.y.max(area.y);
            let y1 = (r.y + r.h).min(area.y + area.h);
            l.item_rects.push(Rect::new(r.x, y0, r.w, (y1 - y0).max(0)));
        }
        c.set_clip(None);
        y += room + ch;
    }

    for (line, color) in footer {
        c.text(fonts, &line, x, y, color, Style::REGULAR);
        y += ch;
    }
}

impl Launcher {
    fn mode_hint(&self, touch: bool) -> &'static str {
        match (&self.mode, touch) {
            (LauncherMode::Server, false) => "Enter connect · ↑↓ recent · Esc quit",
            (LauncherMode::Server, true) => "Tap a recent server, or type one and tap Connect.",
            (LauncherMode::Connecting, _) => "",
            (LauncherMode::Sessions(_), false) => "Enter open · N new session · Esc back",
            (LauncherMode::Sessions(_), true) => "Tap a session to open it. Back changes server.",
        }
    }
}

/// What the session screen's bottom bars show besides the session.
struct Bar<'a> {
    sticky: ModifiersState,
    toast: Option<&'a str>,
}

fn draw_session(
    c: &mut Canvas,
    fonts: &mut Fonts,
    s: &mut SessionUi,
    focused: bool,
    blink_on: bool,
    look: Look,
    bar: Bar,
) {
    let cw = fonts.cell_w as i32;
    let ch = fonts.cell_h as i32;
    let tab_h = if look.touch { look.target(fonts) } else { ch + 10 };
    // Tall enough to tap in touch mode, where it can hold a button.
    let status_h = if look.touch { ((32.0 * look.dp) as i32).max(ch + 6) } else { ch + 6 };
    c.fill(Rect::new(0, 0, c.width, tab_h), palette::CHROME);

    // Tabs. Labels shrink to fit, and when even that's too wide, the tabs
    // scroll to keep the active one in view.
    s.tab_rects.clear();
    let active = s.view.active_window_id.clone();
    let wins = s.view.windows();
    let plus_w = if look.touch { (3 * cw).max(tab_h) } else { 3 * cw };
    let room = (c.width - 4 - plus_w).max(cw);
    let labels: Vec<String> = wins
        .iter()
        .enumerate()
        .map(|(i, w)| if w.label.is_empty() { format!("Tab {}", i + 1) } else { w.label.clone() })
        .collect();
    // At least 8 characters each: fewer readable tabs beat many unreadable
    // ones (the active tab is always among those shown).
    let per_tab = if wins.is_empty() { 24 } else { (room / wins.len() as i32 / cw - 2).clamp(8, 24) as usize };
    let widths: Vec<i32> = labels.iter().map(|l| (l.chars().count().min(per_tab) as i32 + 2) * cw + 2).collect();
    let active_i = wins.iter().position(|w| w.window_id == active).unwrap_or(0);
    let mut first = 0;
    while first < active_i && widths[first..=active_i].iter().sum::<i32>() > room {
        first += 1;
    }
    let mut x = 4;
    for (i, w) in wins.iter().enumerate().skip(first) {
        let label = fit(&labels[i], per_tab);
        let tw = widths[i] - 2;
        if x + tw > 4 + room {
            break;
        }
        let r = Rect::new(x, 4, tw, tab_h - 4);
        let is_active = w.window_id == active;
        c.fill(r, if is_active { palette::TAB_ACTIVE } else { palette::TAB });
        if is_active {
            c.fill(Rect::new(r.x, r.y, r.w, 2), palette::ACCENT);
        }
        c.text(
            fonts,
            &label,
            x + cw,
            4 + (tab_h - 4 - ch) / 2,
            if is_active { palette::TEXT } else { palette::DIM },
            Style::REGULAR,
        );
        if let Some(id) = &w.window_id {
            s.tab_rects.push((r, id.clone()));
        }
        x += tw + 2;
    }
    s.plus_rect = Rect::new(x, 4, plus_w, tab_h - 4);
    centered(c, fonts, "+", s.plus_rect, palette::DIM, Style::REGULAR);

    // The keybar (touch mode), at the very bottom where thumbs are.
    s.keybar_rects.clear();
    let mut bottom = c.height;
    if look.touch {
        let key_h = (look.target(fonts) * 9 / 10).max(ch + 6);
        let min_key_w = ((44.0 * look.dp) as i32).max(4 * cw + 4);
        // One row when all the keys fit at a comfortable width, else two.
        let all = BAR_ROWS[0].len() + BAR_ROWS[1].len();
        let rows: Vec<Vec<BarKey>> = if c.width / all as i32 >= min_key_w {
            vec![BAR_ROWS.iter().flat_map(|r| r.iter().copied()).collect()]
        } else {
            BAR_ROWS.iter().map(|r| r.to_vec()).collect()
        };
        bottom -= rows.len() as i32 * key_h;
        c.fill(Rect::new(0, bottom, c.width, c.height - bottom), palette::CHROME);
        for (ri, row) in rows.iter().enumerate() {
            let y = bottom + ri as i32 * key_h;
            let n = row.len() as i32;
            for (i, &key) in row.iter().enumerate() {
                let x0 = c.width * i as i32 / n;
                let x1 = c.width * (i as i32 + 1) / n;
                let r = Rect::new(x0 + 1, y + 1, x1 - x0 - 2, key_h - 2);
                let on = match key {
                    BarKey::Ctrl => bar.sticky.control_key(),
                    BarKey::Alt => bar.sticky.alt_key(),
                    BarKey::Menu => s.menu_open,
                    _ => false,
                };
                c.fill(r, if on { palette::ACCENT } else { palette::KEY });
                centered(c, fonts, key.label(), r, if on { palette::FIELD } else { palette::TEXT }, Style::REGULAR);
                s.keybar_rects.push((r, key));
            }
        }
    }

    // Status bar.
    let sy = bottom - status_h;
    c.fill(Rect::new(0, sy, c.width, status_h), palette::CHROME);
    let ty = sy + (status_h - ch) / 2;
    let cols = (c.width / cw.max(1)) as usize;
    let mut sx = c.text(fonts, &fit(&format!(" {} ", s.view.label), cols / 2), 0, ty, palette::ACCENT, Style::REGULAR);
    let left = (c.width - sx) / cw.max(1);
    let note = s.status.as_deref().map(|m| (m, palette::WARN)).or(bar.toast.map(|t| (t, palette::TEXT)));
    if let Some((msg, color)) = note {
        c.text(fonts, &fit(&format!(" {msg}"), left.max(0) as usize), sx, ty, color, Style::REGULAR);
    } else {
        sx = c.text(fonts, &fit(&format!(" {}", s.server), (left as usize).saturating_sub(1)), sx, ty, palette::DIM, Style::REGULAR);
        let hint = if look.touch { "" } else { "Ctrl+Shift+T tab · E/O split · W close · S sessions " };
        let hx = c.width - hint.chars().count() as i32 * cw;
        if !hint.is_empty() && hx > sx + 2 * cw {
            c.text(fonts, hint, hx, ty, palette::DIM, Style::REGULAR);
        }
    }

    // Panes.
    let area = Rect::new(0, tab_h, c.width, (sy - tab_h).max(0));
    c.fill(area, palette::SPLIT);
    s.pane_rects.clear();
    s.pane_switch_rect = Rect::default();
    let focused_id = focused_block(s);
    let Some(win) = s.view.active_window() else {
        let msg = if s.cmd.is_none() {
            "Opening…"
        } else if look.touch {
            "This session has no tabs. Tap + to open one."
        } else {
            "This session has no tabs. Press Ctrl+Shift+T to open one."
        };
        c.fill(area, palette::CHROME);
        for (i, line) in wrap(msg, (area.w / cw - 4).max(1) as usize).iter().enumerate() {
            c.text(fonts, line, area.x + 2 * cw, area.y + (2 + i as i32) * ch, palette::DIM, Style::REGULAR);
        }
        draw_menu(c, fonts, s, look, bottom);
        return;
    };
    let mut placements = win.placements();
    // When splits would leave a pane too small to use (a phone, a small
    // window), show just the focused pane, full size.
    let total = placements.len();
    let too_small = placements.iter().any(|(_, [_, _, fw, fh])| {
        ((fw * area.w as f64) as i32 / cw) < MIN_PANE_COLS || ((fh * area.h as f64) as i32 / ch) < MIN_PANE_ROWS
    });
    if total > 1 && too_small {
        let i = focused_id
            .as_ref()
            .and_then(|f| placements.iter().position(|(b, _)| b == f))
            .unwrap_or(0);
        let block = placements.swap_remove(i).0;
        placements = vec![(block, [0.0, 0.0, 1.0, 1.0])];
        // Say which pane this is, with a button for the next.
        let label = format!(" pane {}/{} ▸ ", i + 1, total);
        let lw = label.chars().count() as i32 * cw;
        let r = Rect::new(c.width - lw - 2, sy, lw + 2, status_h);
        c.fill(r, palette::TAB_ACTIVE);
        c.text(fonts, &label, r.x + 1, ty, palette::TEXT, Style::REGULAR);
        s.pane_switch_rect = r;
    }
    let multi = placements.len() > 1;
    let mut resizes = Vec::new();
    for (block, [fx, fy, fw, fh]) in placements {
        let x0 = area.x + (fx * area.w as f64).round() as i32;
        let y0 = area.y + (fy * area.h as f64).round() as i32;
        let x1 = area.x + ((fx + fw) * area.w as f64).round() as i32;
        let y1 = area.y + ((fy + fh) * area.h as f64).round() as i32;
        // Leave a 1px seam between panes.
        let mut r = Rect::new(x0, y0, x1 - x0, y1 - y0);
        if x0 > area.x {
            r.x += 1;
            r.w -= 1;
        }
        if y0 > area.y {
            r.y += 1;
            r.h -= 1;
        }
        let is_focused = focused_id.as_ref() == Some(&block);
        // A little padding inside each pane.
        let inner = r.inset(2);
        s.pane_rects.push((block.clone(), r, inner));
        let cols = (inner.w / cw).max(1) as u16;
        let rows = (inner.h / ch).max(1) as u16;
        resizes.push((block.clone(), cols, rows));

        let Some(pane) = s.panes.get(&block) else {
            c.fill(r, palette::CHROME);
            continue;
        };
        let mut st = pane.lock();
        st.refresh();
        let status = st.status.clone();
        if st.term.is_some() {
            let bg = st.frame.colors.background;
            c.fill(r, bg);
            let look = TerminalLook {
                focused: focused && is_focused,
                cursor_blink_on: blink_on,
                selection_bg: palette::SELECT,
            };
            let cache = s.caches.entry(block.clone()).or_default();
            let dirty = match st.take_damage() {
                Some(d) => d,
                None => {
                    cache.invalidate();
                    Vec::new()
                }
            };
            draw::terminal(c, fonts, inner, &st.frame, &dirty, cache, &look);
            if st.scrolled {
                let tag = " scrollback ";
                let tw = tag.len() as i32 * cw;
                c.fill(Rect::new(inner.x + inner.w - tw, inner.y, tw, ch), palette::WARN);
                c.text(fonts, tag, inner.x + inner.w - tw, inner.y, palette::FIELD, Style::REGULAR);
            }
        } else {
            c.fill(r, palette::FIELD);
        }
        drop(st);
        let note = match status {
            PaneStatus::Connecting => Some(("Connecting…".to_string(), palette::DIM)),
            PaneStatus::Live => None,
            PaneStatus::Exited(code) => Some((
                match code {
                    Some(c) => format!("[process exited with code {c}]"),
                    None => "[process exited]".to_string(),
                },
                palette::DIM,
            )),
            PaneStatus::Error(e) => Some((e, palette::ERROR)),
        };
        if let Some((text, color)) = note {
            let ty = r.y + r.h - ch - 4;
            c.set_clip(Some(r));
            c.fill(Rect::new(r.x, ty - 2, r.w, ch + 4), palette::CHROME);
            c.text(fonts, &format!(" {text}"), r.x, ty, color, Style::REGULAR);
            c.set_clip(None);
        }
        if multi && is_focused {
            c.outline(r, palette::ACCENT, 1);
        }
    }

    // Ask the server to size each terminal to its pane.
    if let Some(cmd) = &s.cmd {
        let cell = (fonts.cell_w as u16, fonts.cell_h as u16);
        for (block, cols, rows) in resizes {
            if s.sent_sizes.get(&block) != Some(&(cols, rows, cell)) && s.panes.contains_key(&block) {
                s.sent_sizes.insert(block.clone(), (cols, rows, cell));
                let _ = cmd.send(Command::Resize { block_id: block, cols, rows, cell });
            }
        }
    }

    draw_menu(c, fonts, s, look, bottom);
}

/// The touch menu, when it's open: a list above the keybar's ≡ key.
fn draw_menu(c: &mut Canvas, fonts: &mut Fonts, s: &mut SessionUi, look: Look, bottom: i32) {
    s.menu_rects.clear();
    if !s.menu_open {
        return;
    }
    let cw = fonts.cell_w as i32;
    let item_h = look.target(fonts);
    let w = (16 * cw).max((180.0 * look.dp) as i32).min(c.width);
    let h = (MENU.len() as i32 * item_h).min(bottom);
    let x = c.width - w;
    let y = (bottom - h).max(0);
    c.fill(Rect::new(x - 1, y - 1, w + 1, h + 1), palette::SPLIT);
    for (i, (item, label)) in MENU.iter().enumerate() {
        let r = Rect::new(x, y + i as i32 * item_h, w, item_h);
        if r.y + r.h > bottom {
            break;
        }
        c.fill(r, if i % 2 == 0 { palette::TAB } else { palette::KEY });
        c.text(fonts, label, r.x + cw, r.y + (item_h - fonts.cell_h as i32) / 2, palette::TEXT, Style::REGULAR);
        s.menu_rects.push((r, *item));
    }
}

#[allow(dead_code)]
fn _assert_send() {
    fn is_send<T: Send>() {}
    is_send::<Command>();
    let _ = Rgb::default();
}

#[cfg(test)]
mod tests {
    //! The touch layout at phone sizes, without a server: a session view is
    //! made up, and the commands the UI sends are read off its channel.
    //! Set `OPENREX_TEST_SHOTS=dir` to save what each test drew.

    use super::*;
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    /// A phone in portrait: 1080x2000 pixels at 2.625x.
    const PHONE: (u32, u32, f32) = (1080, 2000, 2.625);

    fn ui(touch: bool, (w, h, scale): (u32, u32, f32)) -> (tokio::runtime::Runtime, Ui) {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let mut config = Config::default();
        config.font_size = 9.0;
        let mut ui = Ui::new(rt.handle().clone(), Arc::new(|_| {}), config, scale);
        ui.touch_mode = touch;
        ui.resize(w, h);
        (rt, ui)
    }

    /// A session with `tabs` tabs; the first is split into `splits` panes
    /// side by side.
    fn session(ui: &mut Ui, tabs: usize, splits: usize) -> UnboundedReceiver<Command> {
        let leaf = |b: &str, x: f64, w: f64| serde_json::json!({ "block_id": b, "rect": [x, 0.0, w, 1.0] });
        let mut layout = leaf("b0", 0.0, 1.0);
        for i in 1..splits {
            let w = 1.0 / splits as f64;
            layout = serde_json::json!({ "split": {
                "direction": "right", "ratio": 0.5,
                "before": layout,
                "after": leaf(&format!("b{i}"), w * i as f64, w),
            }});
        }
        let windows: Vec<_> = (0..tabs)
            .map(|i| {
                serde_json::json!({
                    "window_id": format!("w{i}"),
                    "label": format!("window number {i}"),
                    "focused_block_id": if i == 0 { "b0".to_string() } else { format!("t{i}") },
                    "layers": [{ "kind": "tiled", "layout": if i == 0 { layout.clone() } else { leaf(&format!("t{i}"), 0.0, 1.0) } }],
                })
            })
            .collect();
        let view: SessionView = serde_json::from_value(serde_json::json!({
            "label": "work", "active_window_id": "w0", "windows": windows,
        }))
        .unwrap();
        let (tx, rx) = unbounded_channel();
        ui.screen = Screen::Session(SessionUi {
            server: "box.tailnet.ts.net:7297".into(),
            session_id: "s1".into(),
            cmd: Some(tx),
            view,
            panes: HashMap::new(),
            status: None,
            sent_sizes: HashMap::new(),
            tab_rects: Vec::new(),
            plus_rect: Rect::default(),
            pane_rects: Vec::new(),
            focus_hint: None,
            caches: HashMap::new(),
            selecting: None,
            keybar_rects: Vec::new(),
            menu_open: false,
            menu_rects: Vec::new(),
            pane_switch_rect: Rect::default(),
            wheel_rest: 0.0,
            reporting: None,
        });
        rx
    }

    fn draw(ui: &mut Ui, name: &str) {
        let mut buf = vec![0u32; (ui.width * ui.height) as usize];
        ui.draw(&mut buf);
        if let Some(dir) = std::env::var_os("OPENREX_TEST_SHOTS") {
            let path = std::path::Path::new(&dir).join(format!("{name}.png"));
            crate::headless::save_png(&path, &buf, (ui.width, ui.height)).unwrap();
        }
    }

    fn s(ui: &Ui) -> &SessionUi {
        match &ui.screen {
            Screen::Session(s) => s,
            _ => panic!("not in a session"),
        }
    }

    fn center(r: Rect) -> (f64, f64) {
        (r.x as f64 + r.w as f64 / 2.0, r.y as f64 + r.h as f64 / 2.0)
    }

    fn tap_key(ui: &mut Ui, key: BarKey) {
        let r = s(ui).keybar_rects.iter().find(|(_, k)| *k == key).expect("key on the bar").0;
        let (x, y) = center(r);
        ui.on_tap(x, y);
    }

    fn keys(rx: &mut UnboundedReceiver<Command>) -> Vec<rex_client::KeyEvent> {
        std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|c| match c {
                Command::Key { key, .. } => Some(key),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn launcher_fits_a_phone() {
        let (_rt, mut ui) = ui(true, PHONE);
        if let Screen::Launcher(l) = &mut ui.screen {
            l.items = vec![("a-really-long-server-name.example.ts.net:7297".into(), "a-really-long-server-name.example.ts.net:7297".into())];
            l.error = Some("couldn't connect to a-really-long-server-name.example.ts.net:7297: connection refused (os error 111)".into());
        }
        draw(&mut ui, "launcher-phone");
        let Screen::Launcher(l) = &ui.screen else { unreachable!() };
        for r in [l.field_rect, l.connect_rect, l.paste_rect] {
            assert!(r.w > 0 && r.x >= 0 && r.x + r.w <= 1080, "{r:?} is off screen");
            assert!(r.h as f32 >= 40.0 * PHONE.2 - 1.0, "{r:?} is too small to tap");
        }
        assert!(l.item_rects[0].y > l.connect_rect.y);
    }

    #[test]
    fn keybar_sends_keys_and_sticky_modifiers() {
        let (_rt, mut ui) = ui(true, PHONE);
        let mut rx = session(&mut ui, 1, 1);
        draw(&mut ui, "session-phone");
        assert_eq!(s(&ui).keybar_rects.len(), 18);

        tap_key(&mut ui, BarKey::Esc);
        tap_key(&mut ui, BarKey::Pipe);
        let k = keys(&mut rx);
        assert_eq!((k[0].key.as_str(), k[0].mods.as_str()), ("escape", ""));
        assert_eq!((k[1].key.as_str(), k[1].text.as_str(), k[1].mods.as_str()), ("backslash", "|", "shift"));

        // Ctrl, then a "c" from the on-screen keyboard: Ctrl+C, once.
        tap_key(&mut ui, BarKey::Ctrl);
        draw(&mut ui, "session-phone-ctrl");
        let c = || KeyInput {
            code: Some(KeyCode::KeyC),
            logical: Key::Character("c".into()),
            unmodified: Key::Character("c".into()),
            text: Some("c".into()),
            pressed: true,
            repeat: false,
            mods: ModifiersState::empty(),
            right_side: [false; 4],
        };
        ui.on_key(c());
        ui.on_key(c());
        let k = keys(&mut rx);
        assert_eq!((k[0].key.as_str(), k[0].mods.as_str(), k[0].text.as_str()), ("key_c", "ctrl", ""));
        assert_eq!((k[1].mods.as_str(), k[1].text.as_str()), ("", "c"));
    }

    #[test]
    fn characters_without_a_key_still_type() {
        let (_rt, mut ui) = ui(true, PHONE);
        let mut rx = session(&mut ui, 1, 1);
        ui.on_key(KeyInput {
            code: None,
            logical: Key::Character("é".into()),
            unmodified: Key::Character("é".into()),
            text: Some("é".into()),
            pressed: true,
            repeat: false,
            mods: ModifiersState::empty(),
            right_side: [false; 4],
        });
        let k = keys(&mut rx);
        assert_eq!(k[0].text, "é");
    }

    #[test]
    fn small_screens_show_one_pane_at_a_time() {
        let (_rt, mut ui) = ui(true, PHONE);
        let mut rx = session(&mut ui, 1, 3);
        draw(&mut ui, "session-phone-split");
        let st = s(&ui);
        assert_eq!(st.pane_rects.len(), 1);
        assert_eq!(st.pane_rects[0].0, "b0");
        assert!(st.pane_switch_rect.w > 0);
        let (x, y) = center(st.pane_switch_rect);
        ui.on_tap(x, y);
        let focus: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|c| match c {
                Command::FocusBlock(b) => Some(b),
                _ => None,
            })
            .collect();
        assert_eq!(focus, ["b1"]);
        draw(&mut ui, "session-phone-split-next");
        assert_eq!(s(&ui).pane_rects[0].0, "b1");

        // A big window shows the split as it is.
        let (_rt2, mut wide) = super::tests::ui(false, (1600, 900, 1.0));
        session(&mut wide, 1, 3);
        draw(&mut wide, "session-desktop-split");
        assert_eq!(s(&wide).pane_rects.len(), 3);
        assert_eq!(s(&wide).pane_switch_rect, Rect::default());
    }

    #[test]
    fn many_tabs_keep_the_active_one_and_plus_in_view() {
        let (_rt, mut ui) = ui(true, PHONE);
        session(&mut ui, 12, 1);
        if let Screen::Session(s) = &mut ui.screen {
            s.view.active_window_id = Some("w11".into());
        }
        draw(&mut ui, "session-phone-tabs");
        let st = s(&ui);
        assert!(st.tab_rects.iter().any(|(_, w)| w == "w11"), "the active tab is shown");
        assert!(st.plus_rect.x + st.plus_rect.w <= 1080, "+ is on screen");
        assert!(st.tab_rects.iter().all(|(r, _)| r.x + r.w <= st.plus_rect.x));
    }

    #[test]
    fn menu_actions() {
        let (_rt, mut ui) = ui(true, PHONE);
        let mut rx = session(&mut ui, 1, 1);
        draw(&mut ui, "session-phone");
        tap_key(&mut ui, BarKey::Menu);
        draw(&mut ui, "session-phone-menu");
        let r = s(&ui).menu_rects.iter().find(|(_, m)| *m == MenuItem::SplitRight).unwrap().0;
        let (x, y) = center(r);
        ui.on_tap(x, y);
        assert!(!s(&ui).menu_open);
        let split = std::iter::from_fn(|| rx.try_recv().ok()).any(|c| matches!(c, Command::Split { block_id, .. } if block_id == "b0"));
        assert!(split);
        // Back closes an open menu before it leaves the session.
        tap_key(&mut ui, BarKey::Menu);
        assert!(ui.on_back());
        assert!(ui.in_session());
    }

    #[test]
    fn fit_and_wrap() {
        assert_eq!(fit("abcdef", 4), "abc…");
        assert_eq!(fit("abc", 4), "abc");
        assert_eq!(wrap("one two three", 7), ["one two", "three"]);
        assert_eq!(wrap("abcdefghij", 4), ["abcd", "efgh", "ij"]);
        assert_eq!(code_for_text("A"), Some(KeyCode::KeyA));
        assert_eq!(code_for_text("|"), Some(KeyCode::Backslash));
        assert_eq!(code_for_text("ab"), None);
    }
}
