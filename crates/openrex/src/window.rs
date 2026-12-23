//! The native window: winit events in, softbuffer frames out.
//!
//! On Android the window comes and goes with the app (`resumed` and
//! `suspended`), part of it can be covered by system bars and the keyboard,
//! and input is touch, so those are handled here too.

use std::num::NonZeroU32;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{ElementState, KeyEvent, Modifiers, MouseButton, MouseScrollDelta, TouchPhase, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersKeyState, ModifiersState, NamedKey, PhysicalKey};
use winit::window::{Window, WindowId};

use crate::clipboard::Clipboard;
use crate::config::Config;
use crate::controller::{SessionChoice, UiEvent, UiSink};
use crate::draw::Rect;
use crate::touch::{Gesture, Phase, Touches};
use crate::ui::{KeyInput, Ui};

const BLINK: Duration = Duration::from_millis(530);

/// What to do once the window is up.
#[derive(Default)]
pub struct Startup {
    pub server: Option<String>,
    pub session: Option<String>,
    pub new_session: bool,
}

struct Surface {
    window: Rc<Window>,
    surface: softbuffer::Surface<Rc<Window>, Rc<Window>>,
    /// The part of the window the user can see (on Android, not under the
    /// status bar, navigation bar or keyboard), when that's not all of it.
    viewport: Option<Rect>,
    /// The UI's pixels when it's drawn into only part of the window.
    scratch: Vec<u32>,
}

struct App {
    ui: Option<Ui>,
    rt: tokio::runtime::Handle,
    proxy: EventLoopProxy<UiEvent>,
    redraw_pending: Arc<AtomicBool>,
    surface: Option<Surface>,
    modifiers: Modifiers,
    cursor: PhysicalPosition<f64>,
    startup: Startup,
    auto_open: Option<SessionChoice>,
    next_blink: Instant,
    title: String,
    touches: Touches,
    /// Modifiers, tracked from key presses where winit doesn't report
    /// them (Android).
    held: ModifiersState,
}

pub fn run(rt: tokio::runtime::Handle, startup: Startup) -> anyhow::Result<()> {
    run_loop(EventLoop::<UiEvent>::with_user_event().build()?, rt, startup)
}

/// Run the app on an event loop that's already built (Android builds its
/// own, tied to the activity).
pub fn run_loop(event_loop: EventLoop<UiEvent>, rt: tokio::runtime::Handle, startup: Startup) -> anyhow::Result<()> {
    let proxy = event_loop.create_proxy();
    let auto_open = match (&startup.session, startup.new_session) {
        (_, true) => Some(SessionChoice::New(None)),
        (Some(s), false) => Some(SessionChoice::Existing(s.clone())),
        _ => None,
    };
    let mut app = App {
        ui: None,
        rt,
        proxy,
        redraw_pending: Arc::default(),
        surface: None,
        modifiers: Modifiers::default(),
        cursor: PhysicalPosition::new(0.0, 0.0),
        startup,
        auto_open,
        next_blink: Instant::now() + BLINK,
        title: String::new(),
        touches: Touches::new(10.0, 20.0),
        held: ModifiersState::empty(),
    };
    event_loop.run_app(&mut app)?;
    if let Some(ui) = app.ui.as_mut() {
        ui.detach();
    }
    Ok(())
}

impl App {
    fn sink(&self) -> UiSink {
        let proxy = self.proxy.clone();
        let pending = self.redraw_pending.clone();
        Arc::new(move |ev| {
            if matches!(ev, UiEvent::Redraw) && pending.swap(true, Ordering::AcqRel) {
                return; // a redraw is already on its way
            }
            let _ = proxy.send_event(ev);
        })
    }

    fn request_redraw(&self) {
        if let Some(s) = &self.surface {
            s.window.request_redraw();
        }
    }

    fn redraw(&mut self) {
        let (Some(s), Some(ui)) = (self.surface.as_mut(), self.ui.as_mut()) else { return };
        let size = s.window.inner_size();
        let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else {
            return;
        };
        if s.surface.resize(w, h).is_err() {
            return;
        }
        let Ok(mut buffer) = s.surface.buffer_mut() else { return };
        match s.viewport {
            None => {
                ui.resize(size.width, size.height);
                ui.draw(&mut buffer);
            }
            Some(v) => {
                // Draw into the visible part only, and fill the rest.
                let (vw, vh) = (v.w as u32, v.h as u32);
                ui.resize(vw, vh);
                s.scratch.resize((vw * vh) as usize, 0);
                ui.draw(&mut s.scratch);
                buffer.fill(crate::draw::pack(crate::ui::BACKDROP));
                let stride = size.width as usize;
                for row in 0..vh as usize {
                    let dst = (v.y as usize + row) * stride + v.x as usize;
                    buffer[dst..dst + vw as usize].copy_from_slice(&s.scratch[row * vw as usize..][..vw as usize]);
                }
            }
        }
        let _ = buffer.present();
        if ui.title != self.title {
            self.title = ui.title.clone();
            s.window.set_title(&self.title);
        }
        if ui.quit {
            ui.quit = false;
        }
    }

    /// Window coordinates to the UI's, which start at the viewport.
    fn to_ui(&self, x: f64, y: f64) -> (f64, f64) {
        match self.surface.as_ref().and_then(|s| s.viewport) {
            Some(v) => (x - v.x as f64, y - v.y as f64),
            None => (x, y),
        }
    }

    /// Work out the viewport again; returns whether it changed.
    fn update_viewport(&mut self) -> bool {
        let Some(s) = self.surface.as_mut() else { return false };
        let size = s.window.inner_size();
        let full = Rect::new(0, 0, size.width as i32, size.height as i32);
        let visible = visible_rect().map(|r| {
            // Keep it inside the window.
            let x0 = r.x.clamp(0, full.w);
            let y0 = r.y.clamp(0, full.h);
            let x1 = (r.x + r.w).clamp(x0, full.w);
            let y1 = (r.y + r.h).clamp(y0, full.h);
            Rect::new(x0, y0, x1 - x0, y1 - y0)
        });
        let viewport = visible.filter(|r| *r != full && r.w > 0 && r.h > 0);
        if viewport != s.viewport {
            s.viewport = viewport;
            true
        } else {
            false
        }
    }

    /// Show or hide the on-screen keyboard, if the UI asked.
    fn apply_keyboard_request(&mut self) {
        let Some(ui) = self.ui.as_mut() else { return };
        let Some(show) = ui.keyboard_request.take() else { return };
        #[cfg(target_os = "android")]
        crate::android::show_keyboard(show);
        #[cfg(not(target_os = "android"))]
        let _ = show;
    }

    fn gesture(&mut self, g: Gesture) {
        let Some(ui) = self.ui.as_mut() else { return };
        match g {
            Gesture::Tap { x, y } => ui.on_tap(x, y),
            Gesture::LongPress { x, y } => ui.on_long_press(x, y),
            Gesture::SelectDrag { x, y } => {
                ui.on_select_drag(x, y);
            }
            Gesture::SelectEnd { x, y } => ui.on_select_end(x, y),
            Gesture::Scroll { x, y, lines } => ui.on_touch_scroll(x, y, lines),
            Gesture::Pinch { factor } => ui.on_pinch(factor),
        }
        if ui.quit {
            ui.quit = false;
        }
    }

    fn key_input(&self, event: &KeyEvent) -> KeyInput {
        let m = &self.modifiers;
        #[cfg(not(target_os = "android"))]
        let (unmodified, mods) = {
            use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;
            (event.key_without_modifiers(), m.state())
        };
        // winit on Android has neither the key without modifiers nor
        // modifier events; make do with the key's lowercase and the
        // modifier keys seen going down.
        #[cfg(target_os = "android")]
        let (unmodified, mods) = (
            match &event.logical_key {
                Key::Character(c) => Key::Character(c.to_lowercase().into()),
                k => k.clone(),
            },
            self.held,
        );
        KeyInput {
            code: match event.physical_key {
                PhysicalKey::Code(c) => Some(c),
                _ => None,
            },
            logical: event.logical_key.clone(),
            unmodified,
            text: event.text.as_ref().map(|t| t.to_string()),
            pressed: event.state == ElementState::Pressed,
            repeat: event.repeat,
            mods,
            right_side: [
                m.rshift_state() == ModifiersKeyState::Pressed,
                m.rcontrol_state() == ModifiersKeyState::Pressed,
                m.ralt_state() == ModifiersKeyState::Pressed,
                m.rsuper_state() == ModifiersKeyState::Pressed,
            ],
        }
    }

    /// Track modifier keys going up and down, for platforms that don't send
    /// `ModifiersChanged`.
    fn track_modifiers(&mut self, event: &KeyEvent) {
        let bit = match event.logical_key {
            Key::Named(NamedKey::Shift) => ModifiersState::SHIFT,
            Key::Named(NamedKey::Control) => ModifiersState::CONTROL,
            Key::Named(NamedKey::Alt) => ModifiersState::ALT,
            Key::Named(NamedKey::Super | NamedKey::Meta) => ModifiersState::SUPER,
            _ => return,
        };
        self.held.set(bit, event.state == ElementState::Pressed);
    }
}

/// The part of the window that's visible, if the platform says.
fn visible_rect() -> Option<Rect> {
    #[cfg(target_os = "android")]
    {
        crate::android::content_rect()
    }
    #[cfg(not(target_os = "android"))]
    {
        None
    }
}

impl ApplicationHandler<UiEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        // On Android this comes each time the app returns to the
        // foreground, with a new native window; the UI lives on.
        if self.surface.is_some() {
            return;
        }
        // On Wayland, the clipboard must be set up before the window exists:
        // it works only once its own keyboard has seen the window gain focus,
        // and a keyboard made after that never hears about it.
        #[allow(unused_mut)]
        let mut clipboard: Option<Clipboard> = None;
        #[cfg(all(unix, not(any(target_os = "android", target_os = "macos", target_os = "ios"))))]
        if self.ui.is_none() {
            use winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
            if let Ok(h) = event_loop.display_handle() {
                if let RawDisplayHandle::Wayland(w) = h.as_raw() {
                    let mut c = Clipboard::default();
                    // SAFETY: the event loop owns the display and outlives
                    // the app, and so the UI that keeps the clipboard.
                    unsafe { c.use_wayland(w.display.as_ptr()) };
                    clipboard = Some(c);
                }
            }
        }
        let attrs = Window::default_attributes()
            .with_title("OpenRex")
            .with_inner_size(LogicalSize::new(1100.0, 700.0))
            .with_min_inner_size(LogicalSize::new(320.0, 200.0));
        let window = match event_loop.create_window(attrs) {
            Ok(w) => Rc::new(w),
            Err(e) => {
                tracing::error!("couldn't create a window: {e}");
                event_loop.exit();
                return;
            }
        };
        let surface = match softbuffer::Context::new(window.clone())
            .and_then(|context| softbuffer::Surface::new(&context, window.clone()))
        {
            Ok(s) => s,
            Err(e) => {
                tracing::error!("couldn't draw to the window: {e}");
                event_loop.exit();
                return;
            }
        };
        let scale = window.scale_factor() as f32;
        // Touch thresholds in density-independent pixels.
        self.touches.slop = 8.0 * scale as f64;
        self.touches.line_px = 16.0 * scale as f64;
        match self.ui.as_mut() {
            Some(ui) => {
                ui.set_scale(scale);
                ui.on_focus(true);
            }
            None => {
                let mut ui = Ui::new(self.rt.clone(), self.sink(), Config::load(), scale);
                if let Some(clipboard) = clipboard.take() {
                    ui.set_clipboard(clipboard);
                }
                if let Some(server) = self.startup.server.take() {
                    ui.connect(&server);
                }
                self.ui = Some(ui);
            }
        }
        self.surface = Some(Surface { window, surface, viewport: None, scratch: Vec::new() });
        self.update_viewport();
        self.request_redraw();
    }

    fn suspended(&mut self, _event_loop: &ActiveEventLoop) {
        // The native window is going away (Android); drop what draws to it.
        // The session stays attached and reconnects if the OS cuts it off.
        self.surface = None;
        if let Some(ui) = self.ui.as_mut() {
            ui.on_focus(false);
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, ev: UiEvent) {
        let Some(ui) = self.ui.as_mut() else { return };
        if matches!(ev, UiEvent::Redraw) {
            self.redraw_pending.store(false, Ordering::Release);
        }
        let connected = matches!(ev, UiEvent::Connected(_));
        ui.on_event(ev);
        if connected && ui.has_launcher_sessions() {
            if let Some(choice) = self.auto_open.take() {
                ui.open_session(choice);
            }
        }
        if ui.quit {
            event_loop.exit();
        }
        self.apply_keyboard_request();
        self.request_redraw();
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let Some(ui) = self.ui.as_mut() else { return };
        match event {
            WindowEvent::CloseRequested => {
                ui.detach();
                event_loop.exit();
                return;
            }
            WindowEvent::RedrawRequested => {
                self.redraw();
                return;
            }
            WindowEvent::Resized(_) => {
                self.update_viewport();
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => ui.set_scale(scale_factor as f32),
            WindowEvent::Focused(f) => ui.on_focus(f),
            WindowEvent::ModifiersChanged(m) => {
                ui.mods = m.state();
                self.modifiers = m;
                return;
            }
            WindowEvent::KeyboardInput { event, .. } => {
                self.track_modifiers(&event);
                let ui = self.ui.as_mut().unwrap();
                // Android's Back button.
                if matches!(event.logical_key, Key::Named(NamedKey::BrowserBack | NamedKey::GoBack)) {
                    if event.state == ElementState::Pressed && !event.repeat && !ui.on_back() {
                        ui.detach();
                        event_loop.exit();
                        return;
                    }
                    self.apply_keyboard_request();
                    self.request_redraw();
                    return;
                }
                let k = self.key_input(&event);
                let ui = self.ui.as_mut().unwrap();
                ui.blink_on = true;
                self.next_blink = Instant::now() + BLINK;
                ui.on_key(k);
                if ui.quit {
                    event_loop.exit();
                    return;
                }
            }
            WindowEvent::Touch(t) => {
                let phase = match t.phase {
                    TouchPhase::Started => Phase::Start,
                    TouchPhase::Moved => Phase::Move,
                    TouchPhase::Ended => Phase::End,
                    TouchPhase::Cancelled => Phase::Cancel,
                };
                let (x, y) = self.to_ui(t.location.x, t.location.y);
                for g in self.touches.event(t.id, phase, x, y, Instant::now()) {
                    self.gesture(g);
                }
            }
            WindowEvent::Ime(winit::event::Ime::Commit(text)) => ui.on_text(&text),
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = position;
                let (x, y) = self.to_ui(position.x, position.y);
                let ui = self.ui.as_mut().unwrap();
                if !ui.on_mouse_move(x, y) {
                    return;
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let (x, y) = self.to_ui(self.cursor.x, self.cursor.y);
                let ui = self.ui.as_mut().unwrap();
                match (button, state) {
                    (MouseButton::Left, ElementState::Pressed) => ui.on_click(x, y),
                    (MouseButton::Left, ElementState::Released) => ui.on_mouse_up(x, y),
                    (MouseButton::Right, ElementState::Pressed) => ui.on_right_click(x, y),
                    (MouseButton::Right, ElementState::Released) => {
                        ui.on_other_button(ghostty_vt::MouseButton::Right, false, x, y)
                    }
                    (MouseButton::Middle, s) => {
                        ui.on_other_button(ghostty_vt::MouseButton::Middle, s == ElementState::Pressed, x, y)
                    }
                    _ => return,
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let lines = match delta {
                    MouseScrollDelta::LineDelta(_, y) => -(y as f64) * 3.0,
                    MouseScrollDelta::PixelDelta(p) => -p.y / ui.cell_size().1.max(1) as f64,
                };
                if lines != 0.0 {
                    let (x, y) = self.to_ui(self.cursor.x, self.cursor.y);
                    self.ui.as_mut().unwrap().on_wheel(x, y, lines);
                }
            }
            _ => return,
        }
        self.apply_keyboard_request();
        self.request_redraw();
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        // winit doesn't tell us when the visible area changes (such as when
        // Android's keyboard opens), but something always wakes the loop
        // then, so look each time.
        if self.update_viewport() {
            self.request_redraw();
        }
        // A finger held still becomes a long press.
        let now = Instant::now();
        if let Some(g) = self.touches.poll(now) {
            self.gesture(g);
            self.apply_keyboard_request();
            self.request_redraw();
        }
        let long_press = self.touches.deadline();
        let Some(ui) = self.ui.as_mut() else { return };
        let blink = if ui.wants_blink() {
            if now >= self.next_blink {
                ui.blink_on = !ui.blink_on;
                self.next_blink = now + BLINK;
                self.request_redraw();
            }
            Some(self.next_blink)
        } else {
            None
        };
        event_loop.set_control_flow(match (blink, long_press) {
            (Some(a), Some(b)) => ControlFlow::WaitUntil(a.min(b)),
            (Some(t), None) | (None, Some(t)) => ControlFlow::WaitUntil(t),
            (None, None) => ControlFlow::Wait,
        });
    }
}
