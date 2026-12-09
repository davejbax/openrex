//! The library Android loads for OpenRex (`libopenrex_android.so`). NativeActivity
//! starts it through android-activity, which calls `android_main` on its
//! own thread. Everything else lives in the `openrex` crate.
//!
//! On other platforms this crate is empty, so `cargo build --workspace`
//! still works there.

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: android_activity::AndroidApp) {
    openrex::android::main(app);
}
