//! Fonts, cell metrics, and a glyph cache.
//!
//! Glyphs are rasterized with fontdue into coverage masks. The primary face
//! is JetBrains Mono (embedded) unless the config names a font file; glyphs
//! it lacks come from system fallback fonts, loaded on first need.

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use fontdue::{Font, FontSettings};

const REGULAR: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf");
const BOLD: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-Bold.ttf");
const ITALIC: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-Italic.ttf");
const BOLD_ITALIC: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-BoldItalic.ttf");

/// A rasterized glyph.
pub struct Glyph {
    pub width: usize,
    pub height: usize,
    /// Offset of the bitmap's left edge from the pen position.
    pub left: i32,
    /// Offset of the bitmap's top edge above the baseline.
    pub top: i32,
    pub coverage: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
}

impl Style {
    pub const REGULAR: Style = Style {
        bold: false,
        italic: false,
    };
    fn index(self) -> usize {
        (self.bold as usize) | ((self.italic as usize) << 1)
    }
}

struct Fallback {
    path: PathBuf,
    index: u32,
    font: Option<Option<Font>>,
}

pub struct Fonts {
    faces: [Font; 4],
    fallbacks: Vec<Fallback>,
    /// Font size in pixels.
    pub px: f32,
    pub cell_w: u32,
    pub cell_h: u32,
    /// Distance from the cell's top to the baseline.
    pub baseline: i32,
    pub underline_y: i32,
    pub stroke: u32,
    cache: HashMap<(char, Style), Option<Rc<Glyph>>>,
    /// Printable ASCII by style, looked up without hashing.
    ascii: Vec<Option<Option<Rc<Glyph>>>>,
}

fn load(bytes: &[u8], index: u32) -> Option<Font> {
    Font::from_bytes(
        bytes,
        FontSettings {
            collection_index: index,
            scale: 40.0,
            ..FontSettings::default()
        },
    )
    .ok()
}

impl Fonts {
    /// Fonts at `px` pixels. `custom` optionally names font files for the
    /// regular and bold faces.
    pub fn new(px: f32, custom: Option<(&std::path::Path, Option<&std::path::Path>)>) -> Fonts {
        let mut faces = [
            load(REGULAR, 0).expect("embedded font"),
            load(BOLD, 0).expect("embedded font"),
            load(ITALIC, 0).expect("embedded font"),
            load(BOLD_ITALIC, 0).expect("embedded font"),
        ];
        if let Some((regular, bold)) = custom {
            match std::fs::read(regular).ok().and_then(|b| load(&b, 0)) {
                Some(f) => {
                    let bold_face = bold
                        .and_then(|p| std::fs::read(p).ok())
                        .and_then(|b| load(&b, 0));
                    faces[2] = f.clone();
                    faces[3] = bold_face.clone().unwrap_or_else(|| f.clone());
                    faces[1] = bold_face.unwrap_or_else(|| f.clone());
                    faces[0] = f;
                }
                None => tracing::warn!("couldn't load font {}", regular.display()),
            }
        }
        let fallbacks = fallback_paths()
            .into_iter()
            .filter(|(p, _)| p.exists())
            .map(|(path, index)| Fallback {
                path,
                index,
                font: None,
            })
            .collect();
        let mut f = Fonts {
            faces,
            fallbacks,
            px,
            cell_w: 0,
            cell_h: 0,
            baseline: 0,
            underline_y: 0,
            stroke: 1,
            cache: HashMap::new(),
            ascii: Vec::new(),
        };
        f.set_px(px);
        f
    }

    pub fn set_px(&mut self, px: f32) {
        let px = px.clamp(6.0, 96.0);
        self.px = px;
        self.cache.clear();
        self.ascii.clear();
        let face = &self.faces[0];
        let m = face.metrics('M', px);
        let lm = face
            .horizontal_line_metrics(px)
            .expect("horizontal font metrics");
        self.cell_w = m.advance_width.round().max(1.0) as u32;
        let ascent = lm.ascent.ceil();
        let descent = (-lm.descent).ceil();
        let gap = lm.line_gap.max(0.0);
        self.cell_h = (ascent + descent + gap).round().max(1.0) as u32;
        self.baseline = (ascent + (gap / 2.0).floor()) as i32;
        self.stroke = (px / 14.0).round().max(1.0) as u32;
        self.underline_y = (self.baseline + (descent as i32 / 2).max(1)).min(self.cell_h as i32 - self.stroke as i32);
    }

    /// The glyph for `c`, from the styled face or a fallback.
    pub fn glyph(&mut self, c: char, style: Style) -> Option<Rc<Glyph>> {
        if c.is_ascii() {
            let i = style.index() * 128 + c as usize;
            if self.ascii.len() != 4 * 128 {
                self.ascii = vec![None; 4 * 128];
            }
            if let Some(g) = &self.ascii[i] {
                return g.clone();
            }
            let g = self.rasterize(c, style).map(Rc::new);
            self.ascii[i] = Some(g.clone());
            return g;
        }
        if let Some(g) = self.cache.get(&(c, style)) {
            return g.clone();
        }
        let g = self.rasterize(c, style).map(Rc::new);
        self.cache.insert((c, style), g.clone());
        g
    }

    fn rasterize(&mut self, c: char, style: Style) -> Option<Glyph> {
        let px = self.px;
        let face = &self.faces[style.index()];
        let font = if face.lookup_glyph_index(c) != 0 {
            face
        } else if self.faces[0].lookup_glyph_index(c) != 0 {
            &self.faces[0]
        } else {
            let mut found = None;
            for (i, fb) in self.fallbacks.iter_mut().enumerate() {
                let font = fb.font.get_or_insert_with(|| {
                    let f = std::fs::read(&fb.path).ok().and_then(|b| load(&b, fb.index));
                    tracing::debug!("loaded fallback font {} ({})", fb.path.display(), f.is_some());
                    f
                });
                if font.as_ref().is_some_and(|f| f.lookup_glyph_index(c) != 0) {
                    found = Some(i);
                    break;
                }
            }
            self.fallbacks[found?].font.as_ref()?.as_ref()?
        };
        let (m, coverage) = font.rasterize(c, px);
        if m.width == 0 || m.height == 0 {
            return None;
        }
        Some(Glyph {
            width: m.width,
            height: m.height,
            left: m.xmin,
            top: m.ymin + m.height as i32,
            coverage,
        })
    }
}

/// System fonts to search for characters the primary font lacks.
fn fallback_paths() -> Vec<(PathBuf, u32)> {
    let mut v: Vec<(PathBuf, u32)> = Vec::new();
    if cfg!(windows) {
        let dir = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
            .join("Fonts");
        for (f, i) in [
            ("CascadiaMono.ttf", 0),
            ("consola.ttf", 0),
            ("seguisym.ttf", 0),
            ("segoeui.ttf", 0),
            ("msyh.ttc", 0),
            ("YuGothR.ttc", 0),
            ("malgun.ttf", 0),
            ("simsun.ttc", 0),
            ("seguiemj.ttf", 0),
        ] {
            v.push((dir.join(f), i));
        }
    } else if cfg!(target_os = "macos") {
        for f in [
            "/System/Library/Fonts/Menlo.ttc",
            "/System/Library/Fonts/Apple Symbols.ttf",
            "/System/Library/Fonts/PingFang.ttc",
        ] {
            v.push((PathBuf::from(f), 0));
        }
    } else {
        for f in [
            "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/noto/NotoSansMono-Regular.ttf",
            "/usr/share/fonts/truetype/noto/NotoSansSymbols2-Regular.ttf",
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
        ] {
            v.push((PathBuf::from(f), 0));
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metrics_are_sane() {
        let mut f = Fonts::new(16.0, None);
        assert!(f.cell_w >= 8 && f.cell_w <= 11, "{}", f.cell_w);
        assert!(f.cell_h >= 16 && f.cell_h <= 24, "{}", f.cell_h);
        assert!(f.baseline > 0 && f.baseline < f.cell_h as i32);
        let g = f.glyph('A', Style::REGULAR).unwrap();
        assert!(g.width > 0 && g.top > 0);
        assert!(f.glyph(' ', Style::REGULAR).is_none());
        // Box drawing is in JetBrains Mono.
        assert!(f.glyph('─', Style::REGULAR).is_some());
    }
}
