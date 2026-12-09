//! Software drawing into a 0RGB pixel buffer: rectangles, text, and
//! terminal frames.

use ghostty_vt::{CursorStyle, Frame, Rgb, Wide, flags};

use crate::font::{Fonts, Style};

/// A rectangle in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }
    pub fn contains(&self, px: f64, py: f64) -> bool {
        px >= self.x as f64 && py >= self.y as f64 && px < (self.x + self.w) as f64 && py < (self.y + self.h) as f64
    }
    pub fn inset(&self, d: i32) -> Rect {
        Rect::new(self.x + d, self.y + d, (self.w - 2 * d).max(0), (self.h - 2 * d).max(0))
    }
}

pub fn pack(c: Rgb) -> u32 {
    (c.r as u32) << 16 | (c.g as u32) << 8 | c.b as u32
}

pub fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Rgb::new(l(a.r, b.r), l(a.g, b.g), l(a.b, b.b))
}

/// A frame buffer being drawn.
pub struct Canvas<'a> {
    pub buf: &'a mut [u32],
    pub width: i32,
    pub height: i32,
    clip: Rect,
}

impl<'a> Canvas<'a> {
    pub fn new(buf: &'a mut [u32], width: u32, height: u32) -> Canvas<'a> {
        assert!(buf.len() >= (width * height) as usize);
        Canvas {
            buf,
            width: width as i32,
            height: height as i32,
            clip: Rect::new(0, 0, width as i32, height as i32),
        }
    }

    /// Limit drawing to `r` (within the canvas) until the next call.
    pub fn set_clip(&mut self, r: Option<Rect>) {
        let full = Rect::new(0, 0, self.width, self.height);
        self.clip = match r {
            None => full,
            Some(r) => {
                let x0 = r.x.max(0);
                let y0 = r.y.max(0);
                let x1 = (r.x + r.w).min(self.width);
                let y1 = (r.y + r.h).min(self.height);
                Rect::new(x0, y0, (x1 - x0).max(0), (y1 - y0).max(0))
            }
        };
    }

    pub fn fill(&mut self, r: Rect, c: Rgb) {
        let c = pack(c);
        let x0 = r.x.max(self.clip.x);
        let y0 = r.y.max(self.clip.y);
        let x1 = (r.x + r.w).min(self.clip.x + self.clip.w);
        let y1 = (r.y + r.h).min(self.clip.y + self.clip.h);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        for y in y0..y1 {
            let row = (y * self.width) as usize;
            self.buf[row + x0 as usize..row + x1 as usize].fill(c);
        }
    }

    pub fn outline(&mut self, r: Rect, c: Rgb, t: i32) {
        self.fill(Rect::new(r.x, r.y, r.w, t), c);
        self.fill(Rect::new(r.x, r.y + r.h - t, r.w, t), c);
        self.fill(Rect::new(r.x, r.y, t, r.h), c);
        self.fill(Rect::new(r.x + r.w - t, r.y, t, r.h), c);
    }

    /// Blend a glyph's coverage in color `fg` with its pen at (x, baseline).
    pub fn glyph(&mut self, g: &crate::font::Glyph, x: i32, baseline: i32, fg: Rgb) {
        let gx = x + g.left;
        let gy = baseline - g.top;
        // Clip the glyph's box once instead of testing every pixel.
        let c0 = (self.clip.x - gx).max(0);
        let c1 = (self.clip.x + self.clip.w - gx).min(g.width as i32);
        let r0 = (self.clip.y - gy).max(0);
        let r1 = (self.clip.y + self.clip.h - gy).min(g.height as i32);
        if c0 >= c1 || r0 >= r1 {
            return;
        }
        let (fr, fg_, fb) = (fg.r as u32, fg.g as u32, fg.b as u32);
        let solid = fr << 16 | fg_ << 8 | fb;
        let (c0, c1) = (c0 as usize, c1 as usize);
        for row in r0..r1 {
            let src = &g.coverage[row as usize * g.width..][c0..c1];
            let start = ((gy + row) * self.width + gx) as usize + c0;
            let dst = &mut self.buf[start..start + (c1 - c0)];
            for (d, &a) in dst.iter_mut().zip(src) {
                match a {
                    0 => {}
                    255 => *d = solid,
                    a => {
                        let a = a as u32;
                        let na = 255 - a;
                        let dv = *d;
                        let r = (fr * a + ((dv >> 16) & 0xff) * na) / 255;
                        let gg = (fg_ * a + ((dv >> 8) & 0xff) * na) / 255;
                        let b = (fb * a + (dv & 0xff) * na) / 255;
                        *d = r << 16 | gg << 8 | b;
                    }
                }
            }
        }
    }

    /// Draw a line of UI text on the cell grid. Returns the x after it.
    pub fn text(&mut self, fonts: &mut Fonts, s: &str, x: i32, top: i32, fg: Rgb, style: Style) -> i32 {
        let mut pen = x;
        let baseline = top + fonts.baseline;
        for c in s.chars() {
            if let Some(g) = fonts.glyph(c, style) {
                self.glyph(&g, pen, baseline, fg);
            }
            pen += fonts.cell_w as i32;
        }
        pen
    }
}

/// How to draw a terminal.
pub struct TerminalLook {
    pub focused: bool,
    pub cursor_blink_on: bool,
    pub selection_bg: Rgb,
}

/// Draw a terminal frame into `rect`. Cells beyond the frame's grid (when
/// the pane is bigger than the terminal) get the default background.
/// A terminal's rendered rows, kept between frames so that only rows that
/// changed are drawn again. The cursor is drawn on top afterwards, so moving
/// it never costs a row.
#[derive(Default)]
pub struct RowCache {
    buf: Vec<u32>,
    w: i32,
    h: i32,
    key: Option<CacheKey>,
    valid: Vec<bool>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct CacheKey {
    size: (u16, u16, i32, i32),
    cell: (u32, u32, i32, u32),
    background: Rgb,
    selection_bg: Rgb,
}

impl RowCache {
    /// Forget everything, so the next draw renders every row.
    pub fn invalidate(&mut self) {
        self.valid.clear();
    }
}

/// Draw `frame` into `rect`, re-rendering only rows that `dirty` marks (or
/// that the cache doesn't have yet).
pub fn terminal(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    rect: Rect,
    frame: &Frame,
    dirty: &[bool],
    cache: &mut RowCache,
    look: &TerminalLook,
) {
    let colors = &frame.colors;
    let cw = fonts.cell_w as i32;
    let ch = fonts.cell_h as i32;
    let (w, h) = (rect.w.max(0), rect.h.max(0));
    if w == 0 || h == 0 {
        return;
    }
    let key = CacheKey {
        size: (frame.cols, frame.rows, w, h),
        cell: (fonts.cell_w, fonts.cell_h, fonts.baseline, fonts.px.to_bits()),
        background: colors.background,
        selection_bg: look.selection_bg,
    };
    if cache.key != Some(key) || cache.valid.len() != frame.cells.len() {
        cache.key = Some(key);
        cache.w = w;
        cache.h = h;
        cache.buf.clear();
        cache.buf.resize((w * h) as usize, pack(colors.background));
        cache.valid = vec![false; frame.cells.len()];
    }

    {
        let mut c = Canvas::new(&mut cache.buf, w as u32, h as u32);
        for (y, row) in frame.cells.iter().enumerate() {
            if cache.valid[y] && !dirty.get(y).copied().unwrap_or(false) {
                continue;
            }
            cache.valid[y] = true;
            let top = y as i32 * ch;
            if top >= h {
                continue;
            }
            // Each row draws only inside its own band, so redrawing one row
            // can't leave pieces of another behind.
            let band = Rect::new(0, top, w, ch);
            c.set_clip(Some(band));
            c.fill(band, colors.background);
            // Backgrounds first, so wide glyphs aren't covered by the next
            // cell's background.
            for (x, cell) in row.iter().enumerate() {
                let left = x as i32 * cw;
                if left >= w {
                    break;
                }
                let (_, bg) = cell_colors(cell, colors, look);
                if bg != colors.background {
                    let cells = if cell.wide == Wide::Wide { 2 } else { 1 };
                    c.fill(Rect::new(left, top, cells * cw, ch), bg);
                }
            }
            for (x, cell) in row.iter().enumerate() {
                let left = x as i32 * cw;
                if left >= w {
                    break;
                }
                // Skip wide-character spacers, and blank cells with nothing
                // (such as an underline) to draw.
                if matches!(cell.wide, Wide::SpacerTail | Wide::SpacerHead)
                    || (cell.flags == 0 && (cell.text.is_empty() || cell.text == " "))
                {
                    continue;
                }
                let (fg, _) = cell_colors(cell, colors, look);
                draw_cell_text(&mut c, fonts, cell, left, top, fg);
            }
        }
    }

    // Copy the cached rows into place.
    let x0 = rect.x.max(0).max(canvas.clip.x);
    let x1 = (rect.x + w).min(canvas.width).min(canvas.clip.x + canvas.clip.w);
    let y0 = rect.y.max(0).max(canvas.clip.y);
    let y1 = (rect.y + h).min(canvas.height).min(canvas.clip.y + canvas.clip.h);
    if x0 < x1 {
        for y in y0..y1 {
            let src = ((y - rect.y) * w + (x0 - rect.x)) as usize;
            let dst = (y * canvas.width + x0) as usize;
            let n = (x1 - x0) as usize;
            canvas.buf[dst..dst + n].copy_from_slice(&cache.buf[src..src + n]);
        }
    }

    // The cursor goes on top.
    canvas.set_clip(Some(rect));
    if let Some((cx, cy)) = frame.cursor.position {
        if frame.cursor.visible && (look.cursor_blink_on || !look.focused || !frame.cursor.blinking) {
            let left = rect.x + cx as i32 * cw;
            let top = rect.y + cy as i32 * ch;
            let cell = frame.cells.get(cy as usize).and_then(|r| r.get(cx as usize));
            let wide = cell.is_some_and(|c| c.wide == Wide::Wide);
            let w = if wide { 2 * cw } else { cw };
            let color = colors.cursor.unwrap_or(colors.foreground);
            let s = fonts.stroke as i32;
            let style = if look.focused { frame.cursor.style } else { CursorStyle::BlockHollow };
            match style {
                CursorStyle::Block => {
                    canvas.fill(Rect::new(left, top, w, ch), color);
                    if let Some(cell) = cell {
                        let (_, bg) = cell_colors(cell, colors, look);
                        draw_cell_text(canvas, fonts, cell, left, top, bg);
                    }
                }
                CursorStyle::BlockHollow => canvas.outline(Rect::new(left, top, w, ch), color, s.max(1)),
                CursorStyle::Bar => canvas.fill(Rect::new(left, top, (2 * s).max(2), ch), color),
                CursorStyle::Underline => canvas.fill(Rect::new(left, top + ch - 2 * s, w, 2 * s), color),
            }
        }
    }
    canvas.set_clip(None);
}

fn cell_colors(cell: &ghostty_vt::Cell, colors: &ghostty_vt::Colors, look: &TerminalLook) -> (Rgb, Rgb) {
    let mut fg = cell.fg.unwrap_or(colors.foreground);
    let mut bg = cell.bg.unwrap_or(colors.background);
    if cell.flags & flags::INVERSE != 0 {
        std::mem::swap(&mut fg, &mut bg);
    }
    if cell.selected {
        bg = look.selection_bg;
    }
    if cell.flags & flags::FAINT != 0 {
        fg = mix(fg, bg, 0.5);
    }
    if cell.flags & flags::INVISIBLE != 0 {
        fg = bg;
    }
    (fg, bg)
}

fn draw_cell_text(canvas: &mut Canvas, fonts: &mut Fonts, cell: &ghostty_vt::Cell, left: i32, top: i32, fg: Rgb) {
    let cw = fonts.cell_w as i32;
    let style = Style {
        bold: cell.flags & flags::BOLD != 0,
        italic: cell.flags & flags::ITALIC != 0,
    };
    if let Some(c) = cell.text.chars().next() {
        if c != ' ' {
            if let Some(g) = fonts.glyph(c, style) {
                // Center glyphs that are narrower or wider than their cells
                // (fallback fonts), so they don't drift.
                let cells = if cell.wide == Wide::Wide { 2 } else { 1 };
                let room = cells * cw;
                let mut x = left;
                if g.width as i32 > room || (cells == 2 && (g.width as i32) < room) {
                    x = left + (room - g.width as i32) / 2 - g.left;
                }
                canvas.glyph(&g, x, top + fonts.baseline, fg);
            }
        }
    }
    let s = fonts.stroke as i32;
    let w = if cell.wide == Wide::Wide { 2 * cw } else { cw };
    match cell.underline() {
        0 => {}
        2 => {
            canvas.fill(Rect::new(left, top + fonts.underline_y - s, w, s), fg);
            canvas.fill(Rect::new(left, top + fonts.underline_y + s, w, s), fg);
        }
        _ => canvas.fill(Rect::new(left, top + fonts.underline_y, w, s), fg),
    }
    if cell.flags & flags::STRIKETHROUGH != 0 {
        canvas.fill(Rect::new(left, top + fonts.baseline * 2 / 3, w, s), fg);
    }
    if cell.flags & flags::OVERLINE != 0 {
        canvas.fill(Rect::new(left, top, w, s), fg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Drawing only the dirty rows over the cache must match a full redraw,
    /// including the cursor moving without any dirty rows.
    #[test]
    fn row_cache_matches_full_redraw() {
        let mut term = ghostty_vt::Terminal::new(30, 6).unwrap();
        term.write(b"\x1b[1;31mred bold\x1b[0m line one\r\n\x1b[4munder\x1b[0m two\r\n$ ");
        let mut rs = ghostty_vt::RenderState::new().unwrap();
        let mut frame = Frame::default();
        let mut fonts = Fonts::new(14.0, None);
        let (w, h) = (30 * fonts.cell_w + 4, 6 * fonts.cell_h + 4);
        let rect = Rect::new(2, 2, w as i32 - 4, h as i32 - 4);
        let look = TerminalLook { focused: true, cursor_blink_on: true, selection_bg: Rgb::new(0, 0, 80) };
        let mut cache = RowCache::default();
        let mut cached = vec![0u32; (w * h) as usize];

        let mut step = |term: &ghostty_vt::Terminal, cache: &mut RowCache, cached: &mut Vec<u32>| {
            rs.update(term, &mut frame).unwrap();
            let dirty = frame.dirty_rows.clone();
            terminal(&mut Canvas::new(cached, w, h), &mut fonts, rect, &frame, &dirty, cache, &look);
            let mut full = vec![0u32; (w * h) as usize];
            let all = vec![true; frame.rows as usize];
            terminal(&mut Canvas::new(&mut full, w, h), &mut fonts, rect, &frame, &all, &mut RowCache::default(), &look);
            assert!(*cached == full, "cached drawing differs from a full redraw");
        };
        step(&term, &mut cache, &mut cached);
        term.write(b"ls -l"); // one row changes
        step(&term, &mut cache, &mut cached);
        term.write(b"\x08\x08 "); // only the cursor moves
        step(&term, &mut cache, &mut cached);
        term.write(b"\r\nout\r\nmore\r\nscroll\r\nscroll2\r\n$ "); // scrolls
        step(&term, &mut cache, &mut cached);
    }

    /// Time a full redraw of a busy screen:
    /// `cargo test -p openrex --release -- --ignored --nocapture bench_draw`
    #[test]
    #[ignore]
    fn bench_draw() {
        let (cols, rows) = (180u16, 50u16);
        let mut term = ghostty_vt::Terminal::new(cols, rows).unwrap();
        for i in 0..rows as usize {
            let line: String = (0..cols as usize).map(|x| (b'!' + ((x + i) % 90) as u8) as char).collect();
            term.write(format!("\x1b[3{}m{line}", i % 8).as_bytes());
        }
        let mut rs = ghostty_vt::RenderState::new().unwrap();
        let mut frame = Frame::default();
        rs.update(&term, &mut frame).unwrap();
        let mut fonts = Fonts::new(15.0, None);
        let (w, h) = (cols as u32 * fonts.cell_w + 4, rows as u32 * fonts.cell_h + 4);
        let mut buf = vec![0u32; (w * h) as usize];
        let look = TerminalLook { focused: true, cursor_blink_on: true, selection_bg: Rgb::new(0, 0, 80) };
        let rect = Rect::new(2, 2, w as i32 - 4, h as i32 - 4);
        let all = vec![true; rows as usize];
        let mut none = vec![false; rows as usize];
        let n = 50;
        let mut cache = RowCache::default();
        let start = std::time::Instant::now();
        for _ in 0..n {
            let mut c = Canvas::new(&mut buf, w, h);
            terminal(&mut c, &mut fonts, rect, &frame, &all, &mut cache, &look);
        }
        let full = start.elapsed() / n;
        none[rows as usize - 1] = true; // typical typing: one row changed
        let start = std::time::Instant::now();
        for _ in 0..n {
            let mut c = Canvas::new(&mut buf, w, h);
            terminal(&mut c, &mut fonts, rect, &frame, &none, &mut cache, &look);
        }
        let one = start.elapsed() / n;
        let zero = vec![false; rows as usize];
        let start = std::time::Instant::now();
        for _ in 0..n {
            let mut c = Canvas::new(&mut buf, w, h);
            terminal(&mut c, &mut fonts, rect, &frame, &zero, &mut cache, &look);
        }
        let blit = start.elapsed() / n;
        let src = vec![1u32; buf.len()];
        let start = std::time::Instant::now();
        for _ in 0..n {
            buf.copy_from_slice(&src);
            std::hint::black_box(&buf);
        }
        let memcpy = start.elapsed() / n;
        eprintln!(
            "{w}x{h}, {cols}x{rows} cells: full redraw {full:?}, one row changed {one:?}, \
             nothing changed {blit:?}, plain memcpy of the window {memcpy:?}"
        );
    }
}
