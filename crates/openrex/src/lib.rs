//! OpenRex: an open source Rex client.
//!
//! The desktop binary (`src/main.rs`) and the Android library
//! (`crates/openrex-android`) are thin wrappers over this crate.

pub mod clipboard;
pub mod config;
mod controller;
mod draw;
mod font;
pub mod headless;
mod input;
mod pane;
mod touch;
mod ui;
pub mod window;

#[cfg(target_os = "android")]
pub mod android;

/// Log to stderr, or to a file when `OPENREX_LOG_FILE` is set (a Windows GUI
/// app has no console). `RUST_LOG` picks the level (default: warnings).
pub fn init_logging() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    let builder = tracing_subscriber::fmt().with_env_filter(filter);
    if let Some(path) = std::env::var_os("OPENREX_LOG_FILE") {
        if let Ok(f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            builder.with_ansi(false).with_writer(std::sync::Mutex::new(f)).init();
            return;
        }
    }
    builder.with_writer(std::io::stderr).init();
}
