//! The system clipboard: arboard on desktops, ClipboardManager (over JNI)
//! on Android.

#[derive(Default)]
pub struct Clipboard {
    #[cfg(not(target_os = "android"))]
    inner: Option<arboard::Clipboard>,
}

impl Clipboard {
    /// The clipboard's text, if it has any.
    pub fn get_text(&mut self) -> Option<String> {
        #[cfg(not(target_os = "android"))]
        let text = {
            if self.inner.is_none() {
                self.inner = arboard::Clipboard::new().ok();
            }
            self.inner.as_mut()?.get_text().ok()
        };
        #[cfg(target_os = "android")]
        let text = crate::android::clipboard_text();
        text.filter(|t| !t.is_empty())
    }

    pub fn set_text(&mut self, text: String) {
        #[cfg(not(target_os = "android"))]
        {
            if self.inner.is_none() {
                self.inner = arboard::Clipboard::new().ok();
            }
            if let Some(cb) = self.inner.as_mut() {
                if let Err(e) = cb.set_text(text) {
                    tracing::warn!("copying to the clipboard: {e}");
                }
            }
        }
        #[cfg(target_os = "android")]
        crate::android::set_clipboard_text(&text);
    }
}
