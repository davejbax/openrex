//! A pane: the local mirror of one Rex terminal.
//!
//! Each pane has a worker thread that owns the decoding pipeline. Stream bytes
//! arrive from the network task over a channel; the worker restores the
//! terminal from the snapshot at the start of the stream, then applies program
//! output and Rex's messages (resize, theme, child exit) in stream order. The
//! UI thread locks the pane to draw it.

use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};

use ghostty_vt::{Frame, RenderState, Rgb, SnapshotDecoder, Terminal};
use rex_client::terminal_stream::{RexMessage, RexMessageFilter, Segment, ThemeMessage, parse_hex_color};

/// What a pane shows when it has no terminal to draw.
#[derive(Debug, Clone, PartialEq)]
pub enum PaneStatus {
    Connecting,
    Live,
    Exited(Option<i64>),
    Error(String),
}

pub struct PaneState {
    pub term: Option<Terminal>,
    render: RenderState,
    pub frame: Frame,
    pub status: PaneStatus,
    /// The size the server's terminal has, from its latest resize message.
    pub server_size: Option<(u16, u16)>,
    /// Rows the user scrolled back locally. 0 means following output.
    pub scrolled: bool,
    /// Rows changed since the last draw took them; `None` means all of them.
    damage: Option<Vec<bool>>,
}

impl PaneState {
    /// Bring `frame` up to date with the terminal. Returns whether it changed.
    pub fn refresh(&mut self) -> bool {
        match &self.term {
            Some(t) => {
                let changed = self.render.update(t, &mut self.frame).unwrap_or(false);
                self.scrolled = !t.viewport_is_active();
                if let Some(d) = &mut self.damage {
                    if d.len() != self.frame.dirty_rows.len() {
                        self.damage = None;
                    } else {
                        d.iter_mut().zip(&self.frame.dirty_rows).for_each(|(a, b)| *a |= b);
                    }
                }
                changed
            }
            None => false,
        }
    }

    /// The rows that changed since the last call, for drawing; `None` means
    /// redraw everything.
    pub fn take_damage(&mut self) -> Option<Vec<bool>> {
        let rows = self.frame.dirty_rows.len();
        self.damage.replace(vec![false; rows])
    }

    /// Make the next draw redraw every row.
    pub fn damage_all(&mut self) {
        self.damage = None;
    }
}

/// One terminal block's local state, shared by the network side and the UI.
pub struct Pane {
    pub block_id: String,
    state: Mutex<PaneState>,
    notify: Arc<dyn Fn() + Send + Sync>,
    generation: std::sync::atomic::AtomicU64,
}

impl Pane {
    pub fn new(block_id: String, notify: Arc<dyn Fn() + Send + Sync>) -> Arc<Pane> {
        Arc::new(Pane {
            block_id,
            state: Mutex::new(PaneState {
                term: None,
                render: RenderState::new().expect("libghostty-vt render state"),
                frame: Frame::default(),
                status: PaneStatus::Connecting,
                server_size: None,
                scrolled: false,
                damage: None,
            }),
            notify,
            generation: Default::default(),
        })
    }

    pub fn lock(&self) -> MutexGuard<'_, PaneState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_status(&self, status: PaneStatus) {
        self.lock().status = status;
        (self.notify)();
    }

    /// Start decoding a new stream. The returned sender takes stream chunks;
    /// dropping it ends the stream. Any previous stream's worker stops
    /// touching the pane.
    pub fn start_stream(self: &Arc<Self>, nonce: u64) -> Sender<Vec<u8>> {
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = channel();
        let pane = self.clone();
        std::thread::Builder::new()
            .name(format!("pane {}", short_id(&self.block_id)))
            .spawn(move || pane.run_worker(rx, nonce, generation))
            .expect("spawn pane worker");
        tx
    }

    fn current(&self, generation: u64) -> bool {
        self.generation.load(Ordering::SeqCst) == generation
    }

    fn run_worker(self: Arc<Self>, rx: Receiver<Vec<u8>>, nonce: u64, generation: u64) {
        let reader = ChannelReader::new(rx);
        let shared = reader.shared.clone();
        let mut decoder = match SnapshotDecoder::new(reader) {
            Ok(d) => d,
            Err(e) => return self.fail(generation, format!("snapshot decoder: {e}")),
        };
        let mut term = match decoder.ready() {
            Ok(t) => t,
            Err(e) => {
                if shared.lock().unwrap().ended {
                    return; // the stream ended before the snapshot did
                }
                return self.fail(generation, format!("couldn't restore the terminal: {e}"));
            }
        };
        let _ = term.set_scrollback_max_bytes(10 << 20);
        let palette_base = term.default_palette();
        // Theme messages leave out built-in colors, and libghostty only
        // reports default colors once both are set, so fill in Ghostty's.
        if term.default_foreground().is_none() {
            let _ = term.set_default_foreground(Some(DEFAULT_FG));
        }
        if term.default_background().is_none() {
            let _ = term.set_default_background(Some(DEFAULT_BG));
        }

        // The terminal is drawable now; older history follows. History is
        // restored while holding the lock, a page at a time, so the UI can
        // draw in between.
        {
            let mut st = self.lock();
            if !self.current(generation) {
                return;
            }
            st.term = Some(term);
            st.status = PaneStatus::Live;
            st.frame = Frame::default();
            st.damage_all();
        }
        (self.notify)();

        loop {
            let mut st = self.lock();
            if !self.current(generation) {
                return;
            }
            let term = st.term.as_mut().unwrap();
            match decoder.next(term) {
                Ok(Some(_)) => continue,
                Ok(None) => break,
                Err(e) => {
                    drop(st);
                    return self.fail(generation, format!("snapshot history: {e}"));
                }
            }
        }

        let offset = match decoder.source_offset() {
            Ok(o) => o,
            Err(e) => return self.fail(generation, format!("snapshot offset: {e}")),
        };
        drop(decoder);
        let (leftover, rx) = {
            let mut s = shared.lock().unwrap();
            let at = offset.min(s.data.len());
            let leftover = s.data.split_off(at);
            (leftover, s.rx.take())
        };

        let mut filter = RexMessageFilter::new(nonce);
        let mut apply = |pane: &Pane, chunk: &[u8]| -> bool {
            let mut st = pane.lock();
            if !pane.current(generation) {
                return false;
            }
            let st = &mut *st;
            let Some(term) = st.term.as_mut() else { return false };
            let follow = term.viewport_is_active();
            filter.feed(chunk, &mut |seg| match seg {
                Segment::Output(b) => term.write(b),
                Segment::Message(RexMessage::Resize(r)) => {
                    let _ = term.resize(r.cols, r.rows, r.cell_width_px, r.cell_height_px);
                    st.server_size = Some((r.cols, r.rows));
                }
                Segment::Message(RexMessage::Theme(t)) => apply_theme(term, &t, &palette_base),
                Segment::Message(RexMessage::ChildExited { exit_code }) => {
                    st.status = PaneStatus::Exited(exit_code);
                }
                Segment::Message(RexMessage::Unknown(_)) => {}
            });
            if follow && !term.viewport_is_active() {
                let _ = term.scroll(ghostty_vt::Scroll::Bottom);
            }
            true
        };

        if !leftover.is_empty() && !apply(&self, &leftover) {
            return;
        }
        (self.notify)();
        let Some(rx) = rx else { return };
        while let Ok(mut chunk) = rx.recv() {
            // Coalesce whatever else is queued so a burst of output costs one
            // lock and one redraw.
            while let Ok(more) = rx.try_recv() {
                chunk.extend_from_slice(&more);
                if chunk.len() > 1 << 20 {
                    break;
                }
            }
            if !apply(&self, &chunk) {
                return;
            }
            (self.notify)();
        }
    }

    fn fail(&self, generation: u64, msg: String) {
        tracing::warn!(block = %self.block_id, "{msg}");
        if self.current(generation) {
            self.set_status(PaneStatus::Error(msg));
        }
    }
}

/// Ghostty's built-in colors, used where Rex's theme leaves them out.
pub const DEFAULT_FG: Rgb = Rgb::new(0xff, 0xff, 0xff);
pub const DEFAULT_BG: Rgb = Rgb::new(0x28, 0x2c, 0x34);

fn apply_theme(term: &mut Terminal, t: &ThemeMessage, palette_base: &[Rgb; 256]) {
    let color = |s: &Option<String>| {
        s.as_deref()
            .and_then(parse_hex_color)
            .map(|[r, g, b]| Rgb::new(r, g, b))
    };
    let _ = term.set_default_foreground(Some(color(&t.foreground).unwrap_or(DEFAULT_FG)));
    let _ = term.set_default_background(Some(color(&t.background).unwrap_or(DEFAULT_BG)));
    let _ = term.set_default_cursor_color(color(&t.cursor));
    let entries = t.palette_entries();
    if entries.is_empty() {
        let _ = term.set_default_palette(None);
    } else {
        let mut p = *palette_base;
        for (i, [r, g, b]) in entries {
            p[i as usize] = Rgb::new(r, g, b);
        }
        let _ = term.set_default_palette(Some(&p));
    }
}

pub fn short_id(id: &str) -> &str {
    let tail = id.rsplit(['-', ':']).next().unwrap_or(id);
    &tail[tail.len().saturating_sub(8)..]
}

struct ReaderShared {
    rx: Option<Receiver<Vec<u8>>>,
    /// Every byte received, so the bytes after the snapshot can be replayed.
    data: Vec<u8>,
    ended: bool,
}

/// A blocking reader over stream chunks, for the snapshot decoder.
struct ChannelReader {
    shared: Arc<Mutex<ReaderShared>>,
    pos: usize,
    done: Arc<AtomicBool>,
}

impl ChannelReader {
    fn new(rx: Receiver<Vec<u8>>) -> Self {
        ChannelReader {
            shared: Arc::new(Mutex::new(ReaderShared {
                rx: Some(rx),
                data: Vec::new(),
                ended: false,
            })),
            pos: 0,
            done: Arc::default(),
        }
    }
}

impl Read for ChannelReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut s = self.shared.lock().unwrap();
        while self.pos >= s.data.len() {
            let Some(rx) = s.rx.as_ref() else { return Ok(0) };
            match rx.recv() {
                Ok(chunk) => s.data.extend_from_slice(&chunk),
                Err(_) => {
                    s.ended = true;
                    self.done.store(true, Ordering::SeqCst);
                    return Ok(0);
                }
            }
        }
        let n = buf.len().min(s.data.len() - self.pos);
        buf[..n].copy_from_slice(&s.data[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn wait_for(pane: &Pane, what: impl Fn(&mut PaneState) -> bool) {
        let start = Instant::now();
        loop {
            {
                let mut st = pane.lock();
                st.refresh();
                if what(&mut st) {
                    return;
                }
            }
            assert!(start.elapsed() < Duration::from_secs(5), "timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn decodes_snapshot_then_live_output_and_messages() {
        let mut src = Terminal::new(20, 3).unwrap();
        src.write(b"restored\r\n");
        let snapshot = ghostty_vt::encode_snapshot(&src).unwrap();

        let pane = Pane::new("block:test".into(), Arc::new(|| {}));
        let tx = pane.start_stream(42);
        // Split the snapshot and the messages awkwardly across chunks.
        let mut stream = snapshot.clone();
        stream.extend_from_slice(b"\x1b_rex1;42;{\"type\":\"resize\",\"cols\":30,\"rows\":4}\x1b\\live ");
        stream.extend_from_slice(b"\x1b_rex1;42;{\"type\":\"theme\",\"background\":\"#102030\"}\x1b\\output");
        for c in stream.chunks(7) {
            tx.send(c.to_vec()).unwrap();
        }
        wait_for(&pane, |st| st.frame.text().contains("live output"));
        let st = pane.lock();
        assert_eq!(st.frame.row_text(0), "restored");
        assert_eq!(st.frame.row_text(1), "live output");
        assert_eq!((st.frame.cols, st.frame.rows), (30, 4));
        assert_eq!(st.server_size, Some((30, 4)));
        assert_eq!(st.frame.colors.background, Rgb::new(0x10, 0x20, 0x30));
        assert_eq!(st.status, PaneStatus::Live);
    }

    #[test]
    fn decodes_a_real_rex_stream() {
        // Captured from a Rex 1.0.1 server: snapshot + resize message.
        // Embedded, so test binaries built elsewhere (as CI does for
        // Windows) don't need the source tree.
        let bytes = include_bytes!("../tests/data/stream1.bin").to_vec();
        let nonce: u64 = include_str!("../tests/data/stream1.bin.nonce").trim().parse().unwrap();
        let pane = Pane::new("block:real".into(), Arc::new(|| {}));
        let tx = pane.start_stream(nonce);
        tx.send(bytes).unwrap();
        wait_for(&pane, |st| st.server_size.is_some());
        let st = pane.lock();
        assert_eq!(st.server_size, Some((80, 24)));
        assert!(st.frame.text().contains("hello from probe"), "{}", st.frame.text());
    }
}
