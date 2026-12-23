//! The system clipboard: arboard on Windows, macOS, and X11; the window's
//! own Wayland connection on Wayland; ClipboardManager (over JNI) on
//! Android.
//!
//! On Wayland only a client with keyboard focus can use the clipboard, and
//! X11 clients (arboard) get it through XWayland only while an X11 window
//! has focus, which a native Wayland window never is. So on Wayland the
//! clipboard goes over the window's own connection, as other Wayland
//! terminals do.
//!
//! On Linux and the BSDs there's also the primary selection: the text last
//! selected, pasted with the middle button.

/// Which clipboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The clipboard (Ctrl+C / Ctrl+V).
    Clipboard,
    /// The primary selection (select, then middle-click). Only on Linux and
    /// the BSDs; elsewhere it's ignored.
    Primary,
}

#[derive(Default)]
pub struct Clipboard {
    #[cfg(not(target_os = "android"))]
    inner: Option<arboard::Clipboard>,
    #[cfg(all(unix, not(any(target_os = "android", target_os = "macos", target_os = "ios"))))]
    wayland: Option<smithay_clipboard::Clipboard>,
}

impl Clipboard {
    /// Whether this platform has a primary selection.
    pub const HAS_PRIMARY: bool =
        cfg!(all(unix, not(any(target_os = "android", target_os = "macos", target_os = "ios"))));

    /// The clipboard's text, if it has any.
    pub fn get_text(&mut self) -> Option<String> {
        self.get(Kind::Clipboard)
    }

    pub fn set_text(&mut self, text: String) {
        self.set(Kind::Clipboard, text)
    }

    pub fn get(&mut self, kind: Kind) -> Option<String> {
        if kind == Kind::Primary && !Self::HAS_PRIMARY {
            return None;
        }
        #[cfg(all(unix, not(any(target_os = "android", target_os = "macos", target_os = "ios"))))]
        if let Some(w) = &self.wayland {
            let r = match kind {
                Kind::Clipboard => w.load(),
                Kind::Primary => w.load_primary(),
            };
            return r
                .inspect_err(|e| tracing::debug!("reading the clipboard: {e}"))
                .ok()
                .filter(|t| !t.is_empty());
        }
        #[cfg(not(target_os = "android"))]
        let text = {
            let cb = self.arboard()?;
            let r = match kind {
                Kind::Clipboard => cb.get_text(),
                #[cfg(all(unix, not(any(target_os = "android", target_os = "macos", target_os = "ios"))))]
                Kind::Primary => {
                    use arboard::{GetExtLinux, LinuxClipboardKind};
                    cb.get().clipboard(LinuxClipboardKind::Primary).text()
                }
                #[cfg(not(all(unix, not(any(target_os = "android", target_os = "macos", target_os = "ios")))))]
                Kind::Primary => return None,
            };
            r.inspect_err(|e| tracing::debug!("reading the clipboard: {e}")).ok()
        };
        #[cfg(target_os = "android")]
        let text = match kind {
            Kind::Clipboard => crate::android::clipboard_text(),
            Kind::Primary => None,
        };
        text.filter(|t| !t.is_empty())
    }

    pub fn set(&mut self, kind: Kind, text: String) {
        if kind == Kind::Primary && !Self::HAS_PRIMARY {
            return;
        }
        #[cfg(all(unix, not(any(target_os = "android", target_os = "macos", target_os = "ios"))))]
        if let Some(w) = &self.wayland {
            match kind {
                Kind::Clipboard => w.store(text),
                Kind::Primary => w.store_primary(text),
            }
            return;
        }
        #[cfg(not(target_os = "android"))]
        {
            let Some(cb) = self.arboard() else { return };
            let r = match kind {
                Kind::Clipboard => cb.set_text(text),
                #[cfg(all(unix, not(any(target_os = "android", target_os = "macos", target_os = "ios"))))]
                Kind::Primary => {
                    use arboard::{LinuxClipboardKind, SetExtLinux};
                    cb.set().clipboard(LinuxClipboardKind::Primary).text(text)
                }
                #[cfg(not(all(unix, not(any(target_os = "android", target_os = "macos", target_os = "ios")))))]
                Kind::Primary => return,
            };
            if let Err(e) = r {
                tracing::warn!("copying to the clipboard: {e}");
            }
        }
        #[cfg(target_os = "android")]
        if kind == Kind::Clipboard {
            crate::android::set_clipboard_text(&text);
        }
    }

    #[cfg(not(target_os = "android"))]
    fn arboard(&mut self) -> Option<&mut arboard::Clipboard> {
        if self.inner.is_none() {
            match arboard::Clipboard::new() {
                Ok(cb) => self.inner = Some(cb),
                Err(e) => tracing::warn!("no clipboard: {e}"),
            }
        }
        self.inner.as_mut()
    }
}

#[cfg(all(unix, not(any(target_os = "android", target_os = "macos", target_os = "ios"))))]
impl Clipboard {
    /// Use a Wayland connection for the clipboard. Do this before making
    /// the window: a clipboard set up after the window has keyboard focus
    /// doesn't work until the window loses and regains it.
    ///
    /// # Safety
    ///
    /// `display` must be a live `wl_display`, and must outlive this
    /// clipboard.
    pub unsafe fn use_wayland(&mut self, display: *mut std::ffi::c_void) {
        // SAFETY: as the caller promises.
        self.wayland = Some(unsafe { smithay_clipboard::Clipboard::new(display) });
    }
}
