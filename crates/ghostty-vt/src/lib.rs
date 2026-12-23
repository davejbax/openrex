//! A safe wrapper over the parts of libghostty-vt that a terminal client needs:
//!
//! - [`Terminal`]: a terminal emulator that consumes VT output;
//! - [`SnapshotDecoder`]: restores a terminal from Ghostty's binary snapshot
//!   format, which is how a Rex server starts every terminal stream;
//! - [`RenderState`]: reads what to draw, row by row, into plain Rust values
//!   ([`Frame`]).

use std::ffi::c_void;
use std::io::Read;
use std::ptr;

use ghostty_vt_sys as sys;

/// An error code from libghostty-vt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("out of memory")]
    OutOfMemory,
    #[error("invalid value")]
    InvalidValue,
    #[error("out of space")]
    OutOfSpace,
    #[error("no value")]
    NoValue,
    #[error("I/O error")]
    Io,
    #[error("limit exceeded")]
    LimitExceeded,
    #[error("rejected")]
    Rejected,
    #[error("unsupported")]
    Unsupported,
    #[error("libghostty-vt error {0}")]
    Other(i32),
}

pub type Result<T> = std::result::Result<T, Error>;

fn check(r: sys::GhosttyResult) -> Result<()> {
    match r {
        sys::GHOSTTY_SUCCESS => Ok(()),
        sys::GHOSTTY_OUT_OF_MEMORY => Err(Error::OutOfMemory),
        sys::GHOSTTY_INVALID_VALUE => Err(Error::InvalidValue),
        sys::GHOSTTY_OUT_OF_SPACE => Err(Error::OutOfSpace),
        sys::GHOSTTY_NO_VALUE => Err(Error::NoValue),
        sys::GHOSTTY_IO_ERROR => Err(Error::Io),
        sys::GHOSTTY_LIMIT_EXCEEDED => Err(Error::LimitExceeded),
        sys::GHOSTTY_REJECTED => Err(Error::Rejected),
        sys::GHOSTTY_UNSUPPORTED => Err(Error::Unsupported),
        other => Err(Error::Other(other as i32)),
    }
}

/// An RGB color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Rgb {
        Rgb { r, g, b }
    }
}

impl From<sys::GhosttyColorRgb> for Rgb {
    fn from(c: sys::GhosttyColorRgb) -> Rgb {
        Rgb::new(c.r, c.g, c.b)
    }
}

impl From<Rgb> for sys::GhosttyColorRgb {
    fn from(c: Rgb) -> sys::GhosttyColorRgb {
        sys::GhosttyColorRgb {
            r: c.r,
            g: c.g,
            b: c.b,
        }
    }
}

/// Initialize a "sized" struct: zeroed, with its leading `size` field set.
macro_rules! sized {
    ($t:ty) => {{
        // SAFETY: these are plain C structs for which all-zero is valid.
        let mut v: $t = unsafe { std::mem::zeroed() };
        v.size = std::mem::size_of::<$t>();
        v
    }};
}

// ---------------------------------------------------------------------------
// Terminal
// ---------------------------------------------------------------------------

/// A terminal emulator.
pub struct Terminal {
    raw: sys::GhosttyTerminal,
    /// Mouse selection state, made on first use.
    selection: Option<Selector>,
    /// Mouse reporting encoder and its reusable event, made on first use.
    mouse: Option<(sys::GhosttyMouseEncoder, sys::GhosttyMouseEvent)>,
}

/// libghostty's selection gesture and its reusable event objects.
struct Selector {
    gesture: sys::GhosttySelectionGesture,
    press: sys::GhosttySelectionGestureEvent,
    drag: sys::GhosttySelectionGestureEvent,
    release: sys::GhosttySelectionGestureEvent,
}

/// Where the pointer is, for a selection gesture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SelectPoint {
    /// The cell under the pointer, in viewport coordinates (clamped).
    pub col: u16,
    pub row: u16,
    /// The pointer in pixels from the terminal grid's top-left corner.
    pub x: f64,
    pub y: f64,
}

// SAFETY: a terminal has no thread affinity; Rust's borrow rules keep it
// from being used from two threads at once.
unsafe impl Send for Terminal {}

impl Terminal {
    pub fn new(cols: u16, rows: u16) -> Result<Terminal> {
        let mut raw = ptr::null_mut();
        check(unsafe { sys::ghostty_terminal_new(ptr::null(), &mut raw, cols.max(1), rows.max(1)) })?;
        Ok(Terminal { raw, selection: None, mouse: None })
    }

    /// Process program output.
    pub fn write(&mut self, bytes: &[u8]) {
        if !bytes.is_empty() {
            unsafe { sys::ghostty_terminal_vt_write(self.raw, bytes.as_ptr(), bytes.len()) }
        }
    }

    pub fn resize(&mut self, cols: u16, rows: u16, cell_width_px: u32, cell_height_px: u32) -> Result<()> {
        check(unsafe {
            sys::ghostty_terminal_resize(self.raw, cols.max(1), rows.max(1), cell_width_px, cell_height_px)
        })
    }

    fn get<T: Copy>(&self, key: sys::GhosttyTerminalData) -> Result<T> {
        let mut v = std::mem::MaybeUninit::<T>::zeroed();
        check(unsafe { sys::ghostty_terminal_get(self.raw, key, v.as_mut_ptr() as *mut c_void) })?;
        Ok(unsafe { v.assume_init() })
    }

    fn set_raw(&mut self, opt: sys::GhosttyTerminalOption, value: *const c_void) -> Result<()> {
        check(unsafe { sys::ghostty_terminal_set(self.raw, opt, value) })
    }

    pub fn cols(&self) -> u16 {
        self.get::<u16>(sys::GHOSTTY_TERMINAL_DATA_COLS).unwrap_or(0)
    }

    pub fn rows(&self) -> u16 {
        self.get::<u16>(sys::GHOSTTY_TERMINAL_DATA_ROWS).unwrap_or(0)
    }

    /// The title a program set with OSC 0/2, if any.
    pub fn title(&self) -> Option<String> {
        let s: sys::GhosttyString = self.get(sys::GHOSTTY_TERMINAL_DATA_TITLE).ok()?;
        if s.ptr.is_null() || s.len == 0 {
            return None;
        }
        let bytes = unsafe { std::slice::from_raw_parts(s.ptr, s.len) };
        Some(String::from_utf8_lossy(bytes).into_owned())
    }

    /// Set or clear (None) the default foreground color.
    pub fn set_default_foreground(&mut self, c: Option<Rgb>) -> Result<()> {
        self.set_color(sys::GHOSTTY_TERMINAL_OPT_COLOR_FOREGROUND, c)
    }

    pub fn set_default_background(&mut self, c: Option<Rgb>) -> Result<()> {
        self.set_color(sys::GHOSTTY_TERMINAL_OPT_COLOR_BACKGROUND, c)
    }

    /// The default foreground, if one is set.
    pub fn default_foreground(&self) -> Option<Rgb> {
        self.get::<sys::GhosttyColorRgb>(sys::GHOSTTY_TERMINAL_DATA_COLOR_FOREGROUND_DEFAULT)
            .ok()
            .map(Rgb::from)
    }

    /// The default background, if one is set.
    pub fn default_background(&self) -> Option<Rgb> {
        self.get::<sys::GhosttyColorRgb>(sys::GHOSTTY_TERMINAL_DATA_COLOR_BACKGROUND_DEFAULT)
            .ok()
            .map(Rgb::from)
    }

    pub fn set_default_cursor_color(&mut self, c: Option<Rgb>) -> Result<()> {
        self.set_color(sys::GHOSTTY_TERMINAL_OPT_COLOR_CURSOR, c)
    }

    fn set_color(&mut self, opt: sys::GhosttyTerminalOption, c: Option<Rgb>) -> Result<()> {
        match c {
            Some(c) => {
                let v: sys::GhosttyColorRgb = c.into();
                self.set_raw(opt, &v as *const _ as *const c_void)
            }
            None => self.set_raw(opt, ptr::null()),
        }
    }

    /// Set the default 256-color palette, or restore the built-in one.
    pub fn set_default_palette(&mut self, palette: Option<&[Rgb; 256]>) -> Result<()> {
        match palette {
            Some(p) => {
                let arr: [sys::GhosttyColorRgb; 256] = std::array::from_fn(|i| p[i].into());
                self.set_raw(sys::GHOSTTY_TERMINAL_OPT_COLOR_PALETTE, arr.as_ptr() as *const c_void)
            }
            None => self.set_raw(sys::GHOSTTY_TERMINAL_OPT_COLOR_PALETTE, ptr::null()),
        }
    }

    /// The built-in 256-color palette, before any program changed it.
    pub fn default_palette(&self) -> [Rgb; 256] {
        let arr: [sys::GhosttyColorRgb; 256] = self
            .get(sys::GHOSTTY_TERMINAL_DATA_COLOR_PALETTE_DEFAULT)
            .unwrap_or([sys::GhosttyColorRgb { r: 0, g: 0, b: 0 }; 256]);
        std::array::from_fn(|i| arr[i].into())
    }

    /// Limit scrollback memory. `usize::MAX` means unlimited.
    pub fn set_scrollback_max_bytes(&mut self, bytes: usize) -> Result<()> {
        self.set_raw(
            sys::GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES,
            &bytes as *const usize as *const c_void,
        )
    }

    /// Scroll the viewport.
    pub fn scroll(&mut self, s: Scroll) -> Result<()> {
        let mut b: sys::GhosttyTerminalScrollViewport = unsafe { std::mem::zeroed() };
        match s {
            Scroll::Top => b.tag = sys::GHOSTTY_TERMINAL_SCROLL_VIEWPORT_TOP,
            Scroll::Bottom => b.tag = sys::GHOSTTY_TERMINAL_SCROLL_VIEWPORT_BOTTOM,
            Scroll::Delta(d) => {
                b.tag = sys::GHOSTTY_TERMINAL_SCROLL_VIEWPORT_DELTA;
                b.value.delta = d;
            }
        }
        check(unsafe { sys::ghostty_terminal_scroll_viewport(self.raw, b) })
    }

    /// Whether the viewport shows the active area (isn't scrolled back).
    pub fn viewport_is_active(&self) -> bool {
        self.get::<bool>(sys::GHOSTTY_TERMINAL_DATA_VIEWPORT_ACTIVE)
            .unwrap_or(true)
    }

    /// Scrollback rows above the active area.
    pub fn scrollback_rows(&self) -> usize {
        self.get::<usize>(sys::GHOSTTY_TERMINAL_DATA_SCROLLBACK_ROWS)
            .unwrap_or(0)
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        unsafe {
            if let Some((enc, ev)) = self.mouse.take() {
                sys::ghostty_mouse_event_free(ev);
                sys::ghostty_mouse_encoder_free(enc);
            }
            if let Some(s) = self.selection.take() {
                sys::ghostty_selection_gesture_event_free(s.press);
                sys::ghostty_selection_gesture_event_free(s.drag);
                sys::ghostty_selection_gesture_event_free(s.release);
                sys::ghostty_selection_gesture_free(s.gesture, self.raw);
            }
            sys::ghostty_terminal_free(self.raw)
        }
    }
}

// ---------------------------------------------------------------------------
// Modes and mouse reporting
// ---------------------------------------------------------------------------

/// A mouse button, for reporting to a program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    /// The wheel turned up (away from the user).
    WheelUp,
    /// The wheel turned down.
    WheelDown,
}

/// What a mouse event did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseAction {
    Press,
    Release,
    Motion,
}

/// Modifier keys held during a mouse event.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MouseMods {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
}

/// A mouse event to report to the program.
#[derive(Debug, Clone, Copy)]
pub struct MouseReport {
    pub action: MouseAction,
    /// The button, or None for motion with no button held.
    pub button: Option<MouseButton>,
    pub mods: MouseMods,
    /// The pointer in pixels from the terminal grid's top-left corner.
    pub x: f32,
    pub y: f32,
    pub cell_width: u32,
    pub cell_height: u32,
    /// Whether any button is held, for motion events.
    pub any_button_pressed: bool,
}

impl Terminal {
    /// Whether a DEC private mode (`ansi` false) or ANSI mode is set.
    pub fn mode(&self, value: u16, ansi: bool) -> bool {
        let mut m = sys::GhosttyTerminalModeConfig {
            mode: (value & 0x7FFF) | ((ansi as u16) << 15),
            value: false,
        };
        let ok = check(unsafe {
            sys::ghostty_terminal_get(self.raw, sys::GHOSTTY_TERMINAL_DATA_MODE, &mut m as *mut _ as *mut c_void)
        });
        ok.is_ok() && m.value
    }

    /// Whether the alternate screen (full-screen programs) is showing.
    pub fn alternate_screen(&self) -> bool {
        self.get::<sys::GhosttyTerminalScreen>(sys::GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN)
            .is_ok_and(|s| s == sys::GHOSTTY_TERMINAL_SCREEN_ALTERNATE)
    }

    /// Whether the wheel should send arrow keys on the alternate screen
    /// (DEC mode 1007, "alternate scroll").
    pub fn alternate_scroll(&self) -> bool {
        self.mode(1007, false)
    }

    /// Encode a mouse event the way the program asked for with its mouse
    /// modes. Empty if the program doesn't want this event.
    pub fn encode_mouse(&mut self, r: MouseReport) -> Result<Vec<u8>> {
        if self.mouse.is_none() {
            unsafe {
                let mut enc = ptr::null_mut();
                check(sys::ghostty_mouse_encoder_new(ptr::null(), &mut enc))?;
                let mut ev = ptr::null_mut();
                if let Err(e) = check(sys::ghostty_mouse_event_new(ptr::null(), &mut ev)) {
                    sys::ghostty_mouse_encoder_free(enc);
                    return Err(e);
                }
                let on = true;
                check(sys::ghostty_mouse_encoder_set(
                    enc,
                    sys::GHOSTTY_MOUSE_ENCODER_OPT_TRACK_LAST_CELL,
                    &on as *const _ as *const c_void,
                ))?;
                self.mouse = Some((enc, ev));
            }
        }
        let (enc, ev) = self.mouse.unwrap();
        let (cols, rows) = (self.cols() as u32, self.rows() as u32);
        let size = sys::GhosttyMouseEncoderSize {
            size: std::mem::size_of::<sys::GhosttyMouseEncoderSize>(),
            screen_width: cols * r.cell_width.max(1),
            screen_height: rows * r.cell_height.max(1),
            cell_width: r.cell_width.max(1),
            cell_height: r.cell_height.max(1),
            padding_top: 0,
            padding_bottom: 0,
            padding_right: 0,
            padding_left: 0,
        };
        let mut mods: sys::GhosttyMods = 0;
        if r.mods.shift {
            mods |= sys::GHOSTTY_MODS_SHIFT as sys::GhosttyMods;
        }
        if r.mods.ctrl {
            mods |= sys::GHOSTTY_MODS_CTRL as sys::GhosttyMods;
        }
        if r.mods.alt {
            mods |= sys::GHOSTTY_MODS_ALT as sys::GhosttyMods;
        }
        unsafe {
            check(sys::ghostty_mouse_encoder_set_from_terminal(enc, self.raw))?;
            check(sys::ghostty_mouse_encoder_set(enc, sys::GHOSTTY_MOUSE_ENCODER_OPT_SIZE, &size as *const _ as *const c_void))?;
            let pressed = r.any_button_pressed;
            check(sys::ghostty_mouse_encoder_set(
                enc,
                sys::GHOSTTY_MOUSE_ENCODER_OPT_ANY_BUTTON_PRESSED,
                &pressed as *const _ as *const c_void,
            ))?;
            check(sys::ghostty_mouse_event_set_action(
                ev,
                match r.action {
                    MouseAction::Press => sys::GHOSTTY_MOUSE_ACTION_PRESS,
                    MouseAction::Release => sys::GHOSTTY_MOUSE_ACTION_RELEASE,
                    MouseAction::Motion => sys::GHOSTTY_MOUSE_ACTION_MOTION,
                },
            ))?;
            match r.button {
                Some(b) => check(sys::ghostty_mouse_event_set_button(
                    ev,
                    match b {
                        MouseButton::Left => sys::GHOSTTY_MOUSE_BUTTON_LEFT,
                        MouseButton::Right => sys::GHOSTTY_MOUSE_BUTTON_RIGHT,
                        MouseButton::Middle => sys::GHOSTTY_MOUSE_BUTTON_MIDDLE,
                        MouseButton::WheelUp => sys::GHOSTTY_MOUSE_BUTTON_FOUR,
                        MouseButton::WheelDown => sys::GHOSTTY_MOUSE_BUTTON_FIVE,
                    },
                ))?,
                None => check(sys::ghostty_mouse_event_clear_button(ev))?,
            }
            check(sys::ghostty_mouse_event_set_mods(ev, mods))?;
            check(sys::ghostty_mouse_event_set_position(ev, sys::GhosttyMousePosition { x: r.x, y: r.y }))?;
            let mut buf = [0u8; 64];
            let mut n = 0usize;
            check(sys::ghostty_mouse_encoder_encode(enc, ev, buf.as_mut_ptr(), buf.len(), &mut n))?;
            Ok(buf[..n.min(buf.len())].to_vec())
        }
    }
}

// ---------------------------------------------------------------------------
// Selection
// ---------------------------------------------------------------------------

impl Terminal {
    /// Whether the program asked for mouse events (any tracking mode).
    pub fn mouse_tracking(&self) -> bool {
        self.get::<bool>(sys::GHOSTTY_TERMINAL_DATA_MOUSE_TRACKING).unwrap_or(false)
    }

    pub fn has_selection(&self) -> bool {
        self.get::<sys::GhosttySelection>(sys::GHOSTTY_TERMINAL_DATA_SELECTION).is_ok()
    }

    pub fn clear_selection(&mut self) {
        if self.has_selection() {
            let _ = self.set_raw(sys::GHOSTTY_TERMINAL_OPT_SELECTION, ptr::null());
        }
    }

    /// The selected text, as plain text with trailing blanks trimmed.
    pub fn selection_text(&self) -> Option<String> {
        let sel: sys::GhosttySelection = self.get(sys::GHOSTTY_TERMINAL_DATA_SELECTION).ok()?;
        unsafe {
            let mut f: sys::GhosttyFormatter = ptr::null_mut();
            check(sys::ghostty_formatter_terminal_new(ptr::null(), &mut f, self.raw)).ok()?;
            let emit: sys::GhosttyFormatterFormat = sys::GHOSTTY_FORMATTER_FORMAT_PLAIN;
            let trim = true;
            let ok = check(sys::ghostty_formatter_set(f, sys::GHOSTTY_FORMATTER_OPT_EMIT, &emit as *const _ as *const c_void)).is_ok()
                && check(sys::ghostty_formatter_set(f, sys::GHOSTTY_FORMATTER_OPT_TRIM, &trim as *const _ as *const c_void)).is_ok()
                && check(sys::ghostty_formatter_set(f, sys::GHOSTTY_FORMATTER_OPT_SELECTION, &sel as *const _ as *const c_void)).is_ok();
            let mut buf: *mut u8 = ptr::null_mut();
            let mut len = 0usize;
            let text = if ok && check(sys::ghostty_formatter_format_alloc(f, ptr::null(), &mut buf, &mut len)).is_ok() {
                let t = String::from_utf8_lossy(std::slice::from_raw_parts(buf, len)).into_owned();
                sys::ghostty_free(ptr::null(), buf, len);
                Some(t)
            } else {
                None
            };
            sys::ghostty_formatter_free(f);
            text.filter(|t| !t.is_empty())
        }
    }

    fn selector(&mut self) -> Result<&Selector> {
        if self.selection.is_none() {
            unsafe {
                let mut gesture = ptr::null_mut();
                check(sys::ghostty_selection_gesture_new(ptr::null(), &mut gesture))?;
                let ev = |t| {
                    let mut e = ptr::null_mut();
                    check(sys::ghostty_selection_gesture_event_new(ptr::null(), &mut e, t)).map(|_| e)
                };
                let press = ev(sys::GHOSTTY_SELECTION_GESTURE_EVENT_TYPE_PRESS)?;
                // Both default to 0, which turns off double and triple clicks.
                // These match Windows' defaults.
                let interval: u64 = 500_000_000;
                let distance: f64 = 6.0;
                check(sys::ghostty_selection_gesture_event_set(press, sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_REPEAT_INTERVAL_NS, &interval as *const _ as *const c_void))?;
                check(sys::ghostty_selection_gesture_event_set(press, sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_REPEAT_DISTANCE, &distance as *const _ as *const c_void))?;
                self.selection = Some(Selector {
                    gesture,
                    press,
                    drag: ev(sys::GHOSTTY_SELECTION_GESTURE_EVENT_TYPE_DRAG)?,
                    release: ev(sys::GHOSTTY_SELECTION_GESTURE_EVENT_TYPE_RELEASE)?,
                });
            }
        }
        Ok(self.selection.as_ref().unwrap())
    }

    fn grid_ref(&self, p: &SelectPoint) -> Result<sys::GhosttyGridRef> {
        let col = p.col.min(self.cols().saturating_sub(1));
        let row = p.row.min(self.rows().saturating_sub(1));
        let point = sys::GhosttyPoint {
            tag: sys::GHOSTTY_POINT_TAG_VIEWPORT,
            value: sys::GhosttyPointValue {
                coordinate: sys::GhosttyPointCoordinate { x: col, y: row as u32 },
            },
        };
        let mut r: sys::GhosttyGridRef = unsafe { std::mem::zeroed() };
        check(unsafe { sys::ghostty_terminal_grid_ref(self.raw, point, &mut r) })?;
        Ok(r)
    }

    /// Install a gesture's result, if it produced one. Returns whether the
    /// selection changed.
    fn apply_gesture(&mut self, ev: sys::GhosttySelectionGestureEvent) -> Result<bool> {
        let g = self.selector()?.gesture;
        let mut sel: sys::GhosttySelection = unsafe { std::mem::zeroed() };
        let r = unsafe { sys::ghostty_selection_gesture_event(g, self.raw, ev, &mut sel) };
        if r == sys::GHOSTTY_NO_VALUE {
            return Ok(false);
        }
        check(r)?;
        self.set_raw(sys::GHOSTTY_TERMINAL_OPT_SELECTION, &sel as *const _ as *const c_void)?;
        Ok(true)
    }

    /// The mouse button went down. `time_ns` is a monotonic time, which lets
    /// double- and triple-clicks select words and lines. A plain click
    /// clears any selection.
    pub fn select_press(&mut self, p: SelectPoint, time_ns: u64) -> Result<()> {
        let r = self.grid_ref(&p)?;
        let ev = self.selector()?.press;
        let pos = sys::GhosttySurfacePosition { x: p.x, y: p.y };
        unsafe {
            check(sys::ghostty_selection_gesture_event_set(ev, sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_REF, &r as *const _ as *const c_void))?;
            check(sys::ghostty_selection_gesture_event_set(ev, sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_POSITION, &pos as *const _ as *const c_void))?;
            check(sys::ghostty_selection_gesture_event_set(ev, sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_TIME_NS, &time_ns as *const _ as *const c_void))?;
        }
        if !self.apply_gesture(ev)? {
            self.clear_selection();
        }
        Ok(())
    }

    /// The mouse moved with the button down. `cell_width` and `height` are
    /// the grid's cell width and total height in pixels.
    pub fn select_drag(&mut self, p: SelectPoint, cell_width: u32, height: u32) -> Result<()> {
        let r = self.grid_ref(&p)?;
        let geometry = sys::GhosttySelectionGestureGeometry {
            columns: self.cols().max(1) as u32,
            cell_width: cell_width.max(1),
            padding_left: 0,
            screen_height: height.max(1),
        };
        let ev = self.selector()?.drag;
        let pos = sys::GhosttySurfacePosition { x: p.x, y: p.y };
        unsafe {
            check(sys::ghostty_selection_gesture_event_set(ev, sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_REF, &r as *const _ as *const c_void))?;
            check(sys::ghostty_selection_gesture_event_set(ev, sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_POSITION, &pos as *const _ as *const c_void))?;
            check(sys::ghostty_selection_gesture_event_set(ev, sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_GEOMETRY, &geometry as *const _ as *const c_void))?;
        }
        self.apply_gesture(ev).map(|_| ())
    }

    /// The mouse button came up.
    pub fn select_release(&mut self, p: SelectPoint) -> Result<()> {
        let r = self.grid_ref(&p)?;
        let ev = self.selector()?.release;
        unsafe {
            check(sys::ghostty_selection_gesture_event_set(ev, sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_REF, &r as *const _ as *const c_void))?;
        }
        self.apply_gesture(ev).map(|_| ())
    }
}

/// How to move the viewport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scroll {
    Top,
    Bottom,
    /// Rows to move; negative is up (into history).
    Delta(isize),
}

// ---------------------------------------------------------------------------
// Snapshots
// ---------------------------------------------------------------------------

struct ReaderState {
    inner: Box<dyn Read + Send>,
}

unsafe extern "C" fn read_trampoline(
    userdata: *mut c_void,
    buffer: *mut u8,
    capacity: usize,
    out_read: *mut usize,
) -> bool {
    let state = unsafe { &mut *(userdata as *mut ReaderState) };
    let buf = unsafe { std::slice::from_raw_parts_mut(buffer, capacity) };
    loop {
        match state.inner.read(buf) {
            Ok(n) => {
                unsafe { *out_read = n };
                return true;
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return false,
        }
    }
}

/// Restores a [`Terminal`] from a Ghostty snapshot, reading it from a
/// blocking [`Read`]er. A zero-byte read means the source ended.
pub struct SnapshotDecoder {
    raw: sys::GhosttySnapshotDecoder,
    // Boxed so its address stays put; the decoder holds a pointer to it.
    _reader: Box<ReaderState>,
}

unsafe impl Send for SnapshotDecoder {}

/// What [`SnapshotDecoder::next`] restored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotProgress {
    /// A page of scrollback history, adding this many rows.
    HistoryPage { rows: usize },
    /// The pixels of a Kitty graphics image.
    Image,
}

impl SnapshotDecoder {
    pub fn new(reader: impl Read + Send + 'static) -> Result<SnapshotDecoder> {
        let mut state = Box::new(ReaderState {
            inner: Box::new(reader),
        });
        let r = sys::GhosttyReader {
            read: Some(read_trampoline),
            userdata: &mut *state as *mut ReaderState as *mut c_void,
        };
        let mut raw = ptr::null_mut();
        check(unsafe { sys::ghostty_snapshot_decoder_new(ptr::null(), &mut raw, r) })?;
        Ok(SnapshotDecoder { raw, _reader: state })
    }

    /// Decode up to the point where the terminal can be drawn. Older history
    /// follows with [`next`](Self::next).
    pub fn ready(&mut self) -> Result<Terminal> {
        let mut t = ptr::null_mut();
        check(unsafe { sys::ghostty_snapshot_decoder_ready(self.raw, &mut t) })?;
        Ok(Terminal { raw: t, selection: None, mouse: None })
    }

    /// Restore the next history page or image into `term`, which must be the
    /// terminal [`ready`](Self::ready) returned. `None` once the snapshot is
    /// complete.
    pub fn next(&mut self, term: &mut Terminal) -> Result<Option<SnapshotProgress>> {
        let _ = term; // The decoder uses its own pointer; `&mut` ensures exclusivity.
        match unsafe { sys::ghostty_snapshot_decoder_next(self.raw) } {
            sys::GHOSTTY_NO_VALUE => Ok(None),
            r => {
                check(r)?;
                let mut kind: sys::GhosttySnapshotDecoderProgressKind = 0;
                check(unsafe {
                    sys::ghostty_snapshot_decoder_get(
                        self.raw,
                        sys::GHOSTTY_SNAPSHOT_DECODER_DATA_PROGRESS_KIND,
                        &mut kind as *mut _ as *mut c_void,
                    )
                })?;
                if kind == sys::GHOSTTY_SNAPSHOT_DECODER_PROGRESS_KIND_PAGE {
                    let mut rows: usize = 0;
                    let _ = unsafe {
                        sys::ghostty_snapshot_decoder_get(
                            self.raw,
                            sys::GHOSTTY_SNAPSHOT_DECODER_DATA_PROGRESS_ROWS,
                            &mut rows as *mut usize as *mut c_void,
                        )
                    };
                    Ok(Some(SnapshotProgress::HistoryPage { rows }))
                } else {
                    Ok(Some(SnapshotProgress::Image))
                }
            }
        }
    }

    /// Snapshot bytes consumed so far. After the snapshot is complete, this
    /// is where the bytes that follow it begin.
    pub fn source_offset(&self) -> Result<usize> {
        let mut off: usize = 0;
        check(unsafe {
            sys::ghostty_snapshot_decoder_get(
                self.raw,
                sys::GHOSTTY_SNAPSHOT_DECODER_DATA_SOURCE_OFFSET,
                &mut off as *mut usize as *mut c_void,
            )
        })?;
        Ok(off)
    }
}

impl Drop for SnapshotDecoder {
    fn drop(&mut self) {
        unsafe { sys::ghostty_snapshot_decoder_free(self.raw) }
    }
}

/// Encode a terminal as a snapshot (mostly useful for tests).
pub fn encode_snapshot(term: &Terminal) -> Result<Vec<u8>> {
    let mut len = 0usize;
    match unsafe { sys::ghostty_snapshot_encode_buf(term.raw, ptr::null_mut(), 0, &mut len) } {
        sys::GHOSTTY_OUT_OF_SPACE | sys::GHOSTTY_SUCCESS => {}
        r => check(r)?,
    }
    let mut buf = vec![0u8; len];
    check(unsafe { sys::ghostty_snapshot_encode_buf(term.raw, buf.as_mut_ptr(), buf.len(), &mut len) })?;
    buf.truncate(len);
    Ok(buf)
}

// ---------------------------------------------------------------------------
// Render state
// ---------------------------------------------------------------------------

/// Style flags of a cell.
pub mod flags {
    pub const BOLD: u16 = 1 << 0;
    pub const ITALIC: u16 = 1 << 1;
    pub const FAINT: u16 = 1 << 2;
    pub const BLINK: u16 = 1 << 3;
    pub const INVERSE: u16 = 1 << 4;
    pub const INVISIBLE: u16 = 1 << 5;
    pub const STRIKETHROUGH: u16 = 1 << 6;
    pub const OVERLINE: u16 = 1 << 7;
    pub const UNDERLINE_SHIFT: u16 = 8;
    pub const UNDERLINE_MASK: u16 = 0x7 << 8;
}

/// How wide a cell is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Wide {
    #[default]
    Narrow,
    /// The first cell of a double-width character.
    Wide,
    /// The second cell of a double-width character; draw nothing.
    SpacerTail,
    /// At the end of a line, a wide character that wrapped to the next.
    SpacerHead,
}

/// One cell, ready to draw.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Cell {
    /// The cell's grapheme cluster, or empty.
    pub text: String,
    /// Its own foreground, or None for the default.
    pub fg: Option<Rgb>,
    /// Its own background, or None for the default.
    pub bg: Option<Rgb>,
    /// See [`flags`].
    pub flags: u16,
    pub wide: Wide,
    pub selected: bool,
}

impl Cell {
    pub fn underline(&self) -> u16 {
        (self.flags & flags::UNDERLINE_MASK) >> flags::UNDERLINE_SHIFT
    }
}

/// Cursor shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CursorStyle {
    Bar,
    #[default]
    Block,
    Underline,
    BlockHollow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Cursor {
    /// Where the cursor is in the viewport, if it's in it.
    pub position: Option<(u16, u16)>,
    pub visible: bool,
    pub blinking: bool,
    pub style: CursorStyle,
}

/// The terminal's current colors.
#[derive(Debug, Clone, PartialEq)]
pub struct Colors {
    pub background: Rgb,
    pub foreground: Rgb,
    pub cursor: Option<Rgb>,
    pub palette: Box<[Rgb; 256]>,
}

impl Default for Colors {
    fn default() -> Self {
        Colors {
            background: Rgb::new(0, 0, 0),
            foreground: Rgb::new(0xff, 0xff, 0xff),
            cursor: None,
            palette: Box::new([Rgb::default(); 256]),
        }
    }
}

/// Everything needed to draw a terminal, as plain data.
#[derive(Debug, Clone, Default)]
pub struct Frame {
    pub cols: u16,
    pub rows: u16,
    pub cells: Vec<Vec<Cell>>,
    pub cursor: Cursor,
    pub colors: Colors,
    /// Rows changed by the last [`RenderState::update`].
    pub dirty_rows: Vec<bool>,
}

impl Frame {
    /// The text of one row, for tests and debugging.
    pub fn row_text(&self, y: usize) -> String {
        let mut s = String::new();
        for c in self.cells.get(y).into_iter().flatten() {
            match c.wide {
                Wide::SpacerTail | Wide::SpacerHead => {}
                _ if c.text.is_empty() => s.push(' '),
                _ => s.push_str(&c.text),
            }
        }
        s.trim_end().to_string()
    }

    /// The text of the whole screen, trailing blank rows removed.
    pub fn text(&self) -> String {
        let mut lines: Vec<String> = (0..self.cells.len()).map(|y| self.row_text(y)).collect();
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        lines.join("\n")
    }
}

/// Reads a terminal's state for drawing. Keep one per terminal and call
/// [`update`](Self::update) before each frame; only changed rows are copied.
pub struct RenderState {
    raw: sys::GhosttyRenderState,
    rows: sys::GhosttyRenderStateRowIterator,
    cells: sys::GhosttyRenderStateRowCells,
    text_buf: Vec<u8>,
}

unsafe impl Send for RenderState {}

impl RenderState {
    pub fn new() -> Result<RenderState> {
        let mut raw = ptr::null_mut();
        check(unsafe { sys::ghostty_render_state_new(ptr::null(), &mut raw) })?;
        let mut rows = ptr::null_mut();
        let mut cells = ptr::null_mut();
        let r = unsafe { sys::ghostty_render_state_row_iterator_new(ptr::null(), &mut rows) };
        if let Err(e) = check(r) {
            unsafe { sys::ghostty_render_state_free(raw) };
            return Err(e);
        }
        let r = unsafe { sys::ghostty_render_state_row_cells_new(ptr::null(), &mut cells) };
        if let Err(e) = check(r) {
            unsafe {
                sys::ghostty_render_state_row_iterator_free(rows);
                sys::ghostty_render_state_free(raw);
            }
            return Err(e);
        }
        Ok(RenderState {
            raw,
            rows,
            cells,
            text_buf: vec![0; 64],
        })
    }

    fn get<T: Copy>(&self, key: sys::GhosttyRenderStateData) -> Result<T> {
        let mut v = std::mem::MaybeUninit::<T>::zeroed();
        check(unsafe { sys::ghostty_render_state_get(self.raw, key, v.as_mut_ptr() as *mut c_void) })?;
        Ok(unsafe { v.assume_init() })
    }

    /// Copy what changed in `term` into `frame`. Returns whether anything
    /// changed.
    pub fn update(&mut self, term: &Terminal, frame: &mut Frame) -> Result<bool> {
        check(unsafe { sys::ghostty_render_state_update(self.raw, term.raw) })?;
        let dirty: sys::GhosttyRenderStateDirty = self.get(sys::GHOSTTY_RENDER_STATE_DATA_DIRTY)?;
        let cols: u16 = self.get(sys::GHOSTTY_RENDER_STATE_DATA_COLS)?;
        let rows: u16 = self.get(sys::GHOSTTY_RENDER_STATE_DATA_ROWS)?;
        let resized = cols != frame.cols || rows != frame.rows;
        let full = dirty == sys::GHOSTTY_RENDER_STATE_DIRTY_FULL || resized;
        if dirty == sys::GHOSTTY_RENDER_STATE_DIRTY_FALSE && !resized {
            // Moving the cursor dirties nothing (typing a space over a blank,
            // backspace), so check it on its own.
            frame.dirty_rows.iter_mut().for_each(|d| *d = false);
            let cursor = self.cursor()?;
            let moved = cursor != frame.cursor;
            frame.cursor = cursor;
            return Ok(moved);
        }

        frame.cols = cols;
        frame.rows = rows;
        frame.cells.resize_with(rows as usize, Vec::new);
        frame.dirty_rows.clear();
        frame.dirty_rows.resize(rows as usize, full);

        let mut colors = sized!(sys::GhosttyRenderStateColors);
        check(unsafe {
            sys::ghostty_render_state_get(
                self.raw,
                sys::GHOSTTY_RENDER_STATE_DATA_COLORS,
                &mut colors as *mut _ as *mut c_void,
            )
        })?;
        frame.colors.background = colors.background.into();
        frame.colors.foreground = colors.foreground.into();
        frame.colors.cursor = colors.cursor_has_value.then(|| colors.cursor.into());
        for (i, c) in colors.palette.iter().enumerate() {
            frame.colors.palette[i] = (*c).into();
        }

        frame.cursor = self.cursor()?;

        check(unsafe {
            sys::ghostty_render_state_get(
                self.raw,
                sys::GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR,
                &mut self.rows as *mut _ as *mut c_void,
            )
        })?;
        let mut y = 0usize;
        while unsafe { sys::ghostty_render_state_row_iterator_next(self.rows) } {
            if y >= rows as usize {
                break;
            }
            let mut row_dirty = full;
            if !row_dirty {
                let mut d = false;
                let _ = unsafe {
                    sys::ghostty_render_state_row_get(
                        self.rows,
                        sys::GHOSTTY_RENDER_STATE_ROW_DATA_DIRTY,
                        &mut d as *mut bool as *mut c_void,
                    )
                };
                row_dirty = d;
            }
            if row_dirty {
                frame.dirty_rows[y] = true;
                self.read_row(&mut frame.cells[y], cols as usize)?;
            }
            y += 1;
        }
        check(unsafe { sys::ghostty_render_state_clean(self.raw) })?;
        Ok(true)
    }

    fn cursor(&self) -> Result<Cursor> {
        let mut cur = sized!(sys::GhosttyRenderStateCursor);
        check(unsafe {
            sys::ghostty_render_state_get(
                self.raw,
                sys::GHOSTTY_RENDER_STATE_DATA_CURSOR,
                &mut cur as *mut _ as *mut c_void,
            )
        })?;
        Ok(Cursor {
            position: cur.viewport_has_value.then_some((cur.viewport_x, cur.viewport_y)),
            visible: cur.visible,
            blinking: cur.blinking,
            style: match cur.visual_style {
                sys::GHOSTTY_CURSOR_STYLE_BAR => CursorStyle::Bar,
                sys::GHOSTTY_CURSOR_STYLE_UNDERLINE => CursorStyle::Underline,
                sys::GHOSTTY_CURSOR_STYLE_BLOCK_HOLLOW => CursorStyle::BlockHollow,
                _ => CursorStyle::Block,
            },
        })
    }

    fn read_row(&mut self, out: &mut Vec<Cell>, cols: usize) -> Result<()> {
        out.resize_with(cols, Cell::default);
        check(unsafe {
            sys::ghostty_render_state_row_get(
                self.rows,
                sys::GHOSTTY_RENDER_STATE_ROW_DATA_CELLS,
                &mut self.cells as *mut _ as *mut c_void,
            )
        })?;
        let mut x = 0usize;
        while unsafe { sys::ghostty_render_state_row_cells_next(self.cells) } {
            if x >= cols {
                break;
            }
            let cell = &mut out[x];
            cell.text.clear();
            cell.flags = 0;
            cell.fg = self.cell_color(sys::GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_FG_COLOR);
            cell.bg = self.cell_color(sys::GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_BG_COLOR);

            let mut has_style = false;
            self.cell_get(sys::GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_HAS_STYLING, &mut has_style);
            if has_style {
                let mut style: sys::GhosttyStyle = unsafe { std::mem::zeroed() };
                if self.cell_get(sys::GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_STYLE, &mut style) {
                    cell.flags = style.flags;
                }
            }

            let mut sel = false;
            self.cell_get(sys::GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_SELECTED, &mut sel);
            cell.selected = sel;

            let mut raw: sys::GhosttyCell = 0;
            cell.wide = Wide::Narrow;
            if self.cell_get(sys::GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_RAW, &mut raw) {
                let mut w: sys::GhosttyCellWide = 0;
                if check(unsafe {
                    sys::ghostty_cell_get(raw, sys::GHOSTTY_CELL_DATA_WIDE, &mut w as *mut _ as *mut c_void)
                })
                .is_ok()
                {
                    cell.wide = match w {
                        sys::GHOSTTY_CELL_WIDE_WIDE => Wide::Wide,
                        sys::GHOSTTY_CELL_WIDE_SPACER_TAIL => Wide::SpacerTail,
                        sys::GHOSTTY_CELL_WIDE_SPACER_HEAD => Wide::SpacerHead,
                        _ => Wide::Narrow,
                    };
                }
            }

            // The grapheme cluster as UTF-8.
            loop {
                let mut b = sys::GhosttyBuffer {
                    ptr: self.text_buf.as_mut_ptr(),
                    cap: self.text_buf.len(),
                    len: 0,
                };
                let r = unsafe {
                    sys::ghostty_render_state_row_cells_get(
                        self.cells,
                        sys::GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_UTF8,
                        &mut b as *mut _ as *mut c_void,
                    )
                };
                if r == sys::GHOSTTY_OUT_OF_SPACE && b.len > self.text_buf.len() {
                    self.text_buf.resize(b.len, 0);
                    continue;
                }
                if r == sys::GHOSTTY_SUCCESS && b.len > 0 {
                    cell.text
                        .push_str(&String::from_utf8_lossy(&self.text_buf[..b.len]));
                }
                break;
            }
            x += 1;
        }
        for c in out.iter_mut().skip(x) {
            *c = Cell::default();
        }
        Ok(())
    }

    fn cell_get<T>(&self, key: sys::GhosttyRenderStateRowCellsData, out: &mut T) -> bool {
        unsafe {
            sys::ghostty_render_state_row_cells_get(self.cells, key, out as *mut T as *mut c_void)
                == sys::GHOSTTY_SUCCESS
        }
    }

    fn cell_color(&self, key: sys::GhosttyRenderStateRowCellsData) -> Option<Rgb> {
        let mut c = sys::GhosttyColorRgb { r: 0, g: 0, b: 0 };
        self.cell_get(key, &mut c).then(|| c.into())
    }
}

impl Drop for RenderState {
    fn drop(&mut self) {
        unsafe {
            sys::ghostty_render_state_row_cells_free(self.cells);
            sys::ghostty_render_state_row_iterator_free(self.rows);
            sys::ghostty_render_state_free(self.raw);
        }
    }
}

#[cfg(test)]
mod tests {
    fn wheel(t: &mut Terminal, up: bool, x: f32, y: f32) -> Vec<u8> {
        t.encode_mouse(MouseReport {
            action: MouseAction::Press,
            button: Some(if up { MouseButton::WheelUp } else { MouseButton::WheelDown }),
            mods: MouseMods::default(),
            x,
            y,
            cell_width: 10,
            cell_height: 20,
            any_button_pressed: false,
        })
        .unwrap()
    }

    #[test]
    fn mouse_reporting_follows_program_modes() {
        let mut t = Terminal::new(80, 24).unwrap();
        // No mouse mode: nothing to report; alternate scroll is on by default.
        assert!(wheel(&mut t, true, 5.0, 5.0).is_empty());
        assert!(!t.alternate_screen());
        t.write(b"\x1b[?1049h");
        assert!(t.alternate_screen());
        assert!(t.alternate_scroll());
        // Normal tracking with SGR format: wheel up is button 64, at cell
        // (3, 2) counting from 1.
        t.write(b"\x1b[?1000h\x1b[?1006h");
        assert!(t.mouse_tracking());
        assert_eq!(wheel(&mut t, true, 25.0, 25.0), b"\x1b[<64;3;2M");
        assert_eq!(wheel(&mut t, false, 25.0, 25.0), b"\x1b[<65;3;2M");
        let click = |t: &mut Terminal, action| {
            t.encode_mouse(MouseReport {
                action,
                button: Some(MouseButton::Left),
                mods: MouseMods::default(),
                x: 0.0,
                y: 0.0,
                cell_width: 10,
                cell_height: 20,
                any_button_pressed: action == MouseAction::Press,
            })
            .unwrap()
        };
        assert_eq!(click(&mut t, MouseAction::Press), b"\x1b[<0;1;1M");
        assert_eq!(click(&mut t, MouseAction::Release), b"\x1b[<0;1;1m");
        t.write(b"\x1b[?1007l");
        assert!(!t.alternate_scroll());
    }

    use super::*;

    fn frame_of(t: &Terminal) -> Frame {
        let mut rs = RenderState::new().unwrap();
        let mut f = Frame::default();
        rs.update(t, &mut f).unwrap();
        f
    }

    #[test]
    fn cursor_moves_without_dirty_rows() {
        let mut t = Terminal::new(20, 3).unwrap();
        t.write(b"$ ");
        let mut rs = RenderState::new().unwrap();
        let mut f = Frame::default();
        rs.update(&t, &mut f).unwrap();
        assert_eq!(f.cursor.position, Some((2, 0)));
        // A space over a blank cell, then backspace: no visible change.
        t.write(b" ");
        assert!(rs.update(&t, &mut f).unwrap());
        assert_eq!(f.cursor.position, Some((3, 0)));
        t.write(b"\x08");
        assert!(rs.update(&t, &mut f).unwrap());
        assert_eq!(f.cursor.position, Some((2, 0)));
        assert!(!rs.update(&t, &mut f).unwrap(), "nothing changed");
    }

    #[test]
    fn drag_double_and_triple_click_select() {
        let mut t = Terminal::new(20, 3).unwrap();
        t.write(b"hello world\r\nsecond line");
        // Pointer in the left or right half of a 10x20 cell: a drag takes in
        // a cell once the pointer passes its middle.
        let at = |col, row| SelectPoint { col, row, x: col as f64 * 10.0 + 2.0, y: row as f64 * 20.0 + 5.0 };
        let past = |col, row| SelectPoint { x: col as f64 * 10.0 + 8.0, ..at(col, row) };
        let ms = 1_000_000u64;

        // Drag across "hello".
        t.select_press(at(0, 0), 1000 * ms).unwrap();
        assert!(!t.has_selection());
        t.select_drag(past(4, 0), 10, 60).unwrap();
        t.select_release(past(4, 0)).unwrap();
        assert_eq!(t.selection_text().as_deref(), Some("hello"));
        let f = frame_of(&t);
        assert!(f.cells[0][..5].iter().all(|c| c.selected));
        assert!(!f.cells[0][5].selected);

        // A plain click clears it.
        t.select_press(at(8, 1), 5000 * ms).unwrap();
        t.select_release(at(8, 1)).unwrap();
        assert!(!t.has_selection());

        // Double-click selects a word, triple-click the line.
        t.select_press(at(7, 0), 9000 * ms).unwrap();
        t.select_release(at(7, 0)).unwrap();
        t.select_press(at(7, 0), 9100 * ms).unwrap();
        assert_eq!(t.selection_text().as_deref(), Some("world"));
        t.select_release(at(7, 0)).unwrap();
        t.select_press(at(7, 0), 9200 * ms).unwrap();
        assert_eq!(t.selection_text().as_deref(), Some("hello world"));

        // Across lines.
        t.select_press(at(6, 0), 20000 * ms).unwrap();
        t.select_drag(past(5, 1), 10, 60).unwrap();
        assert_eq!(t.selection_text().as_deref(), Some("world\nsecond"));
        t.clear_selection();
        assert_eq!(t.selection_text(), None);
    }

    #[test]
    fn writes_and_renders() {
        let mut t = Terminal::new(20, 4).unwrap();
        t.write(b"hello \x1b[1;31mred\x1b[0m\r\n\xe4\xb8\xad!");
        let f = frame_of(&t);
        assert_eq!((f.cols, f.rows), (20, 4));
        assert_eq!(f.row_text(0), "hello red");
        assert_eq!(f.row_text(1), "\u{4e2d}!");
        let red = &f.cells[0][6];
        assert_eq!(red.text, "r");
        assert!(red.flags & flags::BOLD != 0);
        assert!(red.fg.is_some());
        assert_eq!(f.cells[1][0].wide, Wide::Wide);
        assert_eq!(f.cells[1][1].wide, Wide::SpacerTail);
        assert_eq!(f.cursor.position, Some((3, 1)));
    }

    #[test]
    fn incremental_updates_mark_dirty_rows() {
        let mut t = Terminal::new(10, 3).unwrap();
        let mut rs = RenderState::new().unwrap();
        let mut f = Frame::default();
        t.write(b"a\r\nb\r\nc");
        assert!(rs.update(&t, &mut f).unwrap());
        assert!(!rs.update(&t, &mut f).unwrap());
        t.write(b"\x1b[2;1Hx");
        assert!(rs.update(&t, &mut f).unwrap());
        assert!(f.dirty_rows[1]);
        assert_eq!(f.text(), "a\nx\nc");
    }

    #[test]
    fn snapshot_round_trip_with_trailing_bytes() {
        let mut t = Terminal::new(30, 5).unwrap();
        t.set_scrollback_max_bytes(usize::MAX).unwrap();
        for i in 0..200 {
            t.write(format!("line {i}\r\n").as_bytes());
        }
        t.write(b"prompt$ ");
        let mut snap = encode_snapshot(&t).unwrap();
        let snap_len = snap.len();
        snap.extend_from_slice(b"typed");

        let mut dec = SnapshotDecoder::new(std::io::Cursor::new(snap.clone())).unwrap();
        let mut restored = dec.ready().unwrap();
        let mut pages = 0;
        while let Some(p) = dec.next(&mut restored).unwrap() {
            if let SnapshotProgress::HistoryPage { .. } = p {
                pages += 1;
            }
        }
        let _ = pages;
        let off = dec.source_offset().unwrap();
        assert_eq!(off, snap_len);
        restored.write(&snap[off..]);
        let f = frame_of(&restored);
        assert_eq!(f.row_text(4), "prompt$ typed");
        assert_eq!(f.row_text(3), "line 199");
        assert!(restored.scrollback_rows() > 100);
    }

    #[test]
    fn colors_and_resize() {
        let mut t = Terminal::new(10, 2).unwrap();
        assert_eq!(t.default_background(), None);
        // The render state uses default colors only once both are set.
        t.set_default_background(Some(Rgb::new(1, 2, 3))).unwrap();
        t.set_default_foreground(Some(Rgb::new(4, 5, 6))).unwrap();
        let f = frame_of(&t);
        assert_eq!(f.colors.background, Rgb::new(1, 2, 3));
        assert_eq!(f.colors.foreground, Rgb::new(4, 5, 6));
        assert_eq!(t.default_background(), Some(Rgb::new(1, 2, 3)));
        t.resize(40, 10, 8, 16).unwrap();
        assert_eq!((t.cols(), t.rows()), (40, 10));
        let p = t.default_palette();
        assert_ne!(p[1], Rgb::default());
    }
}

