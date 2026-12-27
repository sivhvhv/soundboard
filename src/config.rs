//! Settings saved in %APPDATA%\Soundboard.

use crate::keys::Combo;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub enum Mode {
    Restart,
    Overlap,
    Toggle,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub enum Choice {
    Auto,
    Off,
    Device { id: String, name: String },
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Routing {
    pub mic: Choice,
    pub main: Choice,
    pub monitor: Choice,
}

impl Default for Routing {
    fn default() -> Self {
        Self { mic: Choice::Auto, main: Choice::Auto, monitor: Choice::Auto }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct SoundCfg {
    pub id: u64,
    pub name: String,
    /// File name inside the sounds folder.
    pub file: String,
    pub key: Option<Combo>,
    pub volume: f32,
    /// Match this sound's loudness to the others.
    pub even: bool,
    pub looped: bool,
    pub mode: Mode,
}

impl Default for SoundCfg {
    fn default() -> Self {
        Self {
            id: 0,
            name: String::new(),
            file: String::new(),
            key: None,
            volume: 1.0,
            even: true,
            looped: false,
            mode: Mode::Restart,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub routing: Routing,
    pub mic_on: bool,
    pub mic_volume: f32,
    /// How strongly noise is kept out of the mic, 0 (off) to 1.
    pub mic_filter: f32,
    pub sounds_volume: f32,
    pub monitor_volume: f32,
    pub stop_key: Option<Combo>,
    pub next_id: u64,
    pub sounds: Vec<SoundCfg>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            routing: Routing::default(),
            mic_on: true,
            mic_volume: 1.0,
            mic_filter: 0.6,
            sounds_volume: 1.0,
            monitor_volume: 0.8,
            stop_key: None,
            next_id: 1,
            sounds: Vec::new(),
        }
    }
}

/// Settings folder. SOUNDBOARD_DIR overrides it, for testing or a portable copy.
pub fn dir() -> PathBuf {
    std::env::var_os("SOUNDBOARD_DIR").map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(std::env::var_os("APPDATA").unwrap_or_else(|| ".".into())).join("Soundboard")
    })
}

pub fn sounds_dir() -> PathBuf {
    dir().join("sounds")
}

impl Config {
    pub fn load() -> Self {
        let path = dir().join("config.json");
        let Ok(text) = std::fs::read_to_string(&path) else { return Self::default() };
        let mut cfg: Config = serde_json::from_str(&text).unwrap_or_else(|_| {
            // Keep the unreadable file so nothing is lost.
            let _ = std::fs::copy(&path, path.with_extension("json.bad"));
            Self::default()
        });
        let highest = cfg.sounds.iter().map(|s| s.id).max().unwrap_or(0);
        cfg.next_id = cfg.next_id.max(highest + 1);
        cfg
    }

    /// Write to a temporary file first, so a crash never leaves half a config.
    pub fn save(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(dir())?;
        let path = dir().join("config.json");
        let temp = path.with_extension("json.tmp");
        std::fs::write(&temp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(temp, path)
    }
}
