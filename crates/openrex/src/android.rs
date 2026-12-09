//! Android: the entry point and the few things only the platform can do
//! (the soft keyboard, the visible part of the window, the clipboard,
//! logging to logcat).
//!
//! The app is a NativeActivity: no Java of its own. Android loads
//! `libopenrex_android.so`, android-activity calls `android_main` on a new
//! thread, and winit runs the same event loop as on desktops.

use std::ffi::{CString, c_char, c_int};
use std::io::Write;
use std::sync::OnceLock;
use std::time::Duration;

use android_activity::AndroidApp;
use jni::objects::{JObject, JString};
use jni::{JValue, jni_sig, jni_str};
use winit::event_loop::EventLoop;
use winit::platform::android::EventLoopBuilderExtAndroid;

use crate::controller::UiEvent;
use crate::draw::Rect;

static APP: OnceLock<AndroidApp> = OnceLock::new();

/// Run OpenRex. Returns when the activity finishes.
pub fn main(app: AndroidApp) {
    init_logging();
    std::panic::set_hook(Box::new(|info| {
        tracing::error!("panic: {info}");
    }));
    if let Some(dir) = app.internal_data_path() {
        crate::config::set_config_dir(dir);
    }
    // TLS checks certificates against the bundled roots plus whatever
    // rustls-native-certs finds; point it at Android's system store. (Set
    // before any other thread starts.)
    if std::env::var_os("SSL_CERT_DIR").is_none() {
        // SAFETY: no other threads exist yet.
        unsafe { std::env::set_var("SSL_CERT_DIR", "/system/etc/security/cacerts") };
    }
    let _ = APP.set(app.clone());

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .thread_name("openrex-net")
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            tracing::error!("couldn't start the network runtime: {e}");
            return;
        }
    };
    let event_loop = match EventLoop::<UiEvent>::with_user_event().with_android_app(app).build() {
        Ok(l) => l,
        Err(e) => {
            tracing::error!("couldn't start the event loop: {e}");
            return;
        }
    };
    if let Err(e) = crate::window::run_loop(event_loop, rt.handle().clone(), Default::default()) {
        tracing::error!("{e}");
    }
    rt.shutdown_timeout(Duration::from_millis(500));
}

/// Show or hide the on-screen keyboard.
pub fn show_keyboard(show: bool) {
    let Some(app) = APP.get() else { return };
    if show {
        // Not "implicit": that's ignored unless the user just touched an
        // editor, which a NativeActivity never has.
        app.show_soft_input(false);
    } else {
        app.hide_soft_input(false);
    }
}

/// The part of the window that isn't under the system bars or keyboard.
pub fn content_rect() -> Option<Rect> {
    let r = APP.get()?.content_rect();
    let rect = Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top);
    (rect.w > 0 && rect.h > 0).then_some(rect)
}

// ---- clipboard ----------------------------------------------------------------

/// Run `f` with JNI and the activity (as a `Context`).
fn with_activity<T>(f: impl FnOnce(&mut jni::Env, &JObject) -> jni::errors::Result<T>) -> Option<T> {
    let app = APP.get()?;
    // SAFETY: android-activity gives us the process's JavaVM and a global
    // reference to the activity, both valid while the app runs.
    let vm = unsafe { jni::JavaVM::from_raw(app.vm_as_ptr() as *mut jni::sys::JavaVM) };
    let r = vm.attach_current_thread(|env| -> jni::errors::Result<T> {
        let activity = unsafe { JObject::from_raw(env, app.activity_as_ptr() as jni::sys::jobject) };
        f(env, &activity)
    });
    match r {
        Ok(v) => Some(v),
        Err(e) => {
            tracing::warn!("clipboard: {e}");
            None
        }
    }
}

fn clipboard_manager<'local>(env: &mut jni::Env<'local>, activity: &JObject) -> jni::errors::Result<JObject<'local>> {
    let name = JString::new(env, "clipboard")?;
    env.call_method(
        activity,
        jni_str!("getSystemService"),
        jni_sig!("(Ljava/lang/String;)Ljava/lang/Object;"),
        &[JValue::Object(&name)],
    )?
    .l()
}

pub fn clipboard_text() -> Option<String> {
    with_activity(|env, activity| {
        let cm = clipboard_manager(env, activity)?;
        if cm.is_null() {
            return Ok(None);
        }
        let clip = env
            .call_method(&cm, jni_str!("getPrimaryClip"), jni_sig!("()Landroid/content/ClipData;"), &[])?
            .l()?;
        if clip.is_null() {
            return Ok(None);
        }
        let n = env.call_method(&clip, jni_str!("getItemCount"), jni_sig!("()I"), &[])?.i()?;
        if n < 1 {
            return Ok(None);
        }
        let item = env
            .call_method(&clip, jni_str!("getItemAt"), jni_sig!("(I)Landroid/content/ClipData$Item;"), &[JValue::Int(0)])?
            .l()?;
        let text = env
            .call_method(
                &item,
                jni_str!("coerceToText"),
                jni_sig!("(Landroid/content/Context;)Ljava/lang/CharSequence;"),
                &[JValue::Object(activity)],
            )?
            .l()?;
        if text.is_null() {
            return Ok(None);
        }
        let s = env.call_method(&text, jni_str!("toString"), jni_sig!("()Ljava/lang/String;"), &[])?.l()?;
        let s = env.cast_local::<JString>(s)?;
        Ok(Some(s.try_to_string(env)?))
    })
    .flatten()
}

pub fn set_clipboard_text(text: &str) {
    with_activity(|env, activity| {
        let cm = clipboard_manager(env, activity)?;
        if cm.is_null() {
            return Ok(());
        }
        let label = JString::new(env, "OpenRex")?;
        let text = JString::new(env, text)?;
        let clip = env
            .call_static_method(
                jni_str!("android/content/ClipData"),
                jni_str!("newPlainText"),
                jni_sig!("(Ljava/lang/CharSequence;Ljava/lang/CharSequence;)Landroid/content/ClipData;"),
                &[JValue::Object(&label), JValue::Object(&text)],
            )?
            .l()?;
        env.call_method(
            &cm,
            jni_str!("setPrimaryClip"),
            jni_sig!("(Landroid/content/ClipData;)V"),
            &[JValue::Object(&clip)],
        )?;
        Ok(())
    });
}

// ---- logging --------------------------------------------------------------------

unsafe extern "C" {
    // From liblog, which every Android process has.
    fn __android_log_write(prio: c_int, tag: *const c_char, text: *const c_char) -> c_int;
}

/// One log line, written to logcat when it's dropped.
struct Logcat(Vec<u8>);

impl Write for Logcat {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for Logcat {
    fn drop(&mut self) {
        let text = String::from_utf8_lossy(&self.0);
        let text = text.trim_end();
        if text.is_empty() {
            return;
        }
        // ANDROID_LOG_INFO; the level is in the text.
        const INFO: c_int = 4;
        let tag = c"OpenRex";
        if let Ok(text) = CString::new(text.replace('\0', " ")) {
            // SAFETY: both are valid NUL-terminated strings.
            unsafe { __android_log_write(INFO, tag.as_ptr(), text.as_ptr()) };
        }
    }
}

/// Log to logcat (`adb logcat -s OpenRex`). `RUST_LOG` can't be set for an
/// app, so the level is fixed: info for OpenRex, warnings for the rest.
fn init_logging() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::new("warn,openrex=info,rex_client=info");
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .without_time()
        .with_writer(|| Logcat(Vec::new()))
        .try_init();
}
