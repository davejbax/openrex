//! Settings, stored as JSON in the platform config directory
//! (`%APPDATA%\OpenRex\config.json` on Windows, the app's private files
//! directory on Android).

use std::path::PathBuf;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Servers connected to before, most recent first.
    pub recent_servers: Vec<String>,
    /// Font size in points.
    pub font_size: f32,
    /// A TrueType/OpenType font file to use instead of the built-in font.
    pub font_path: Option<PathBuf>,
    pub font_bold_path: Option<PathBuf>,
    /// The ssh program (default: `ssh`, the OpenSSH client in Windows).
    pub ssh_program: Option<String>,
    /// Extra arguments for ssh, such as `["-i", "C:\\keys\\id_ed25519"]`.
    pub ssh_args: Vec<String>,
    /// The command that runs Rex on remote machines (default: `rex`).
    pub remote_rex: Option<String>,
    /// Ctrl+V pastes, as is usual on Windows (default). Turn it off to send
    /// Ctrl+V to programs (such as Vim's block selection); Ctrl+Shift+V and
    /// Shift+Insert always paste.
    pub ctrl_v_paste: bool,
}

/// The default font size in points. Phones get a smaller one, so a
/// terminal is a usable number of columns wide in portrait.
pub const DEFAULT_FONT_SIZE: f32 = if cfg!(target_os = "android") { 9.0 } else { 11.0 };

/// Where the config lives, when the platform has no usual config directory
/// (Android: set at startup to the app's files directory).
static CONFIG_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Keep the config in `dir` instead of the platform config directory.
pub fn set_config_dir(dir: PathBuf) {
    let _ = CONFIG_DIR.set(dir);
}

impl Default for Config {
    fn default() -> Self {
        Config {
            recent_servers: Vec::new(),
            font_size: DEFAULT_FONT_SIZE,
            font_path: None,
            font_bold_path: None,
            ssh_program: None,
            ssh_args: Vec::new(),
            remote_rex: None,
            ctrl_v_paste: true,
        }
    }
}

impl Config {
    pub fn path() -> Option<PathBuf> {
        if let Some(dir) = CONFIG_DIR.get() {
            return Some(dir.join("config.json"));
        }
        Some(dirs::config_dir()?.join("OpenRex").join("config.json"))
    }

    pub fn load() -> Config {
        let Some(p) = Self::path() else { return Config::default() };
        match std::fs::read_to_string(&p) {
            Ok(s) => serde_json::from_str(&s).unwrap_or_else(|e| {
                tracing::warn!("ignoring {}: {e}", p.display());
                Config::default()
            }),
            Err(_) => Config::default(),
        }
    }

    pub fn save(&self) {
        let Some(p) = Self::path() else { return };
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(s) = serde_json::to_string_pretty(self) {
            if let Err(e) = std::fs::write(&p, s) {
                tracing::warn!("couldn't save {}: {e}", p.display());
            }
        }
    }

    pub fn remember_server(&mut self, server: &str) {
        self.recent_servers.retain(|s| s != server);
        self.recent_servers.insert(0, server.to_string());
        self.recent_servers.truncate(10);
    }

    pub fn ssh_options(&self) -> rex_client::SshOptions {
        let mut o = rex_client::SshOptions::default();
        if let Some(p) = &self.ssh_program {
            o.program = p.clone();
        }
        o.extra_args = self.ssh_args.clone();
        if let Some(r) = &self.remote_rex {
            o.remote_rex = r.clone();
        }
        o
    }
}
