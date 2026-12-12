//! Ayarlar: programın yanındaki ender_kontrol_ayar.json dosyasında tutulur.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Config {
    pub port: String,
    pub baud: u32,
    /// Bağlanırken DTR sinyali ver. Arduino tabanlı kartları yeniden başlatır
    /// (SD baskıyı keser); bazı yerleşik USB'li kartlar ise ister.
    pub dtr: bool,
    pub bed_size: f64,

    // seviye asistanı
    pub knob_xl: f64,
    pub knob_xr: f64,
    pub knob_yf: f64,
    pub knob_yb: f64,
    pub pitch: f64,
    pub tol: f64,
    pub level_bed_temp: u32,
    pub samples: u32,
    pub margin: f64,
    pub probe_ox: f64,
    pub probe_oy: f64,
    pub reference: String,

    // PID
    pub pid_hot_temp: u32,
    pub pid_bed_temp: u32,
    pub pid_cycles: u32,

    // Telegram
    pub tg_token: String,
    pub tg_chat: String,
    pub tg_enabled: bool,

    // timelapse
    pub tl_enabled: bool,
    pub tl_camera: String,
    pub tl_dir: String,
    pub tl_fps: u32,
    pub ffmpeg: String,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            port: String::new(),
            baud: 115200,
            dtr: false,
            bed_size: 220.0,
            knob_xl: 25.0,
            knob_xr: 195.0,
            knob_yf: 25.0,
            knob_yb: 195.0,
            pitch: 0.7,
            tol: 0.05,
            level_bed_temp: 60,
            samples: 2,
            margin: 25.0,
            probe_ox: -31.8,
            probe_oy: -40.5,
            reference: "Ortalama".into(),
            pid_hot_temp: 210,
            pid_bed_temp: 60,
            pid_cycles: 8,
            tg_token: String::new(),
            tg_chat: String::new(),
            tg_enabled: false,
            tl_enabled: false,
            tl_camera: String::new(),
            tl_dir: String::new(),
            tl_fps: 30,
            ffmpeg: "ffmpeg".into(),
        }
    }
}

pub fn app_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn path() -> PathBuf {
    app_dir().join("ender_kontrol_ayar.json")
}

impl Config {
    pub fn load() -> Config {
        std::fs::read_to_string(path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        if let Ok(s) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(path(), s);
        }
    }

    pub fn timelapse_dir(&self) -> PathBuf {
        if self.tl_dir.trim().is_empty() {
            app_dir().join("timelapse")
        } else {
            PathBuf::from(self.tl_dir.trim())
        }
    }
}
