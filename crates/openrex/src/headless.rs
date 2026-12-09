//! Running the UI without a window: connect, open a session, optionally
//! type, then save a screenshot and print each pane's text. Used by tests
//! and for checking rendering on machines without a display.

use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey};

use crate::config::Config;
use crate::controller::{SessionChoice, UiEvent};
use crate::ui::{KeyInput, Ui};

pub struct Shot {
    pub server: String,
    pub session: Option<String>,
    pub new_session: bool,
    pub size: (u32, u32),
    pub out: Option<std::path::PathBuf>,
    pub wait: Duration,
    pub type_text: Option<String>,
    pub scale: f32,
}

pub fn run(rt: tokio::runtime::Handle, shot: Shot) -> anyhow::Result<()> {
    let (tx, rx) = mpsc::channel::<UiEvent>();
    let tx = std::sync::Mutex::new(tx);
    let sink = Arc::new(move |ev| {
        let _ = tx.lock().unwrap().send(ev);
    });
    let mut config = Config::load();
    config.recent_servers.clear();
    let mut ui = Ui::new(rt, sink, config, shot.scale);
    ui.resize(shot.size.0, shot.size.1);
    ui.on_focus(true);
    ui.connect(&shot.server);

    let deadline = Instant::now() + Duration::from_secs(30);
    let mut choice = Some(if shot.new_session {
        SessionChoice::New(None)
    } else {
        match &shot.session {
            Some(s) => SessionChoice::Existing(s.clone()),
            None => SessionChoice::New(None),
        }
    });
    let mut live_at: Option<Instant> = None;
    let mut typed = false;
    let mut buf = vec![0u32; (shot.size.0 * shot.size.1) as usize];
    loop {
        if Instant::now() > deadline {
            bail!("timed out waiting for the session");
        }
        if let Ok(ev) = rx.recv_timeout(Duration::from_millis(50)) {
            let ended = matches!(&ev, UiEvent::SessionEnded(_));
            ui.on_event(ev);
            if ended {
                bail!("session ended: {}", ui.launcher_error().unwrap_or(""));
            }
        }
        if let Some(e) = ui.launcher_error() {
            bail!("{e}");
        }
        if ui.has_launcher_sessions() {
            if let Some(c) = choice.take() {
                ui.open_session(c);
            }
        }
        // Drawing also sends the panes' sizes to the server.
        ui.draw(&mut buf);
        if live_at.is_none() && ui.in_session() && ui.live_panes() > 0 {
            live_at = Some(Instant::now());
        }
        if let Some(t) = live_at {
            if !typed && t.elapsed() > Duration::from_millis(300) {
                typed = true;
                if let Some(text) = &shot.type_text {
                    type_into(&mut ui, text);
                }
            }
            if t.elapsed() >= shot.wait {
                break;
            }
        }
    }
    ui.draw(&mut buf);
    for (id, text) in ui.pane_texts() {
        println!("=== {id}\n{text}");
    }
    if let Some(out) = &shot.out {
        save_png(out, &buf, shot.size).with_context(|| format!("writing {}", out.display()))?;
        eprintln!("wrote {}", out.display());
    }
    ui.detach();
    std::thread::sleep(Duration::from_millis(200));
    Ok(())
}

/// Type text as key presses; `\n` presses Enter.
fn type_into(ui: &mut Ui, text: &str) {
    let mut chunk = String::new();
    for c in text.chars() {
        if c == '\n' {
            if !chunk.is_empty() {
                ui.on_text(&chunk);
                chunk.clear();
            }
            ui.on_key(KeyInput {
                code: Some(KeyCode::Enter),
                logical: Key::Named(NamedKey::Enter),
                unmodified: Key::Named(NamedKey::Enter),
                text: Some("\r".into()),
                pressed: true,
                repeat: false,
                mods: ModifiersState::empty(),
                right_side: [false; 4],
            });
        } else {
            chunk.push(c);
        }
    }
    if !chunk.is_empty() {
        ui.on_text(&chunk);
    }
}

pub(crate) fn save_png(path: &std::path::Path, buf: &[u32], (w, h): (u32, u32)) -> anyhow::Result<()> {
    let file = std::io::BufWriter::new(std::fs::File::create(path)?);
    let mut enc = png::Encoder::new(file, w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header()?;
    let mut data = Vec::with_capacity((w * h * 3) as usize);
    for &p in buf {
        data.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8]);
    }
    writer.write_image_data(&data)?;
    Ok(())
}
