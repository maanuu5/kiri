use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use windows::core::w;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    KEY_SET_VALUE, REG_SZ,
};

#[repr(C)]
#[derive(Default)]
struct SystemTime {
    w_year: u16,
    w_month: u16,
    w_day_of_week: u16,
    w_day: u16,
    w_hour: u16,
    w_minute: u16,
    w_second: u16,
    w_milliseconds: u16,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetLocalTime(lpSystemTime: *mut SystemTime);
}

/// Returns today's local calendar date as "YYYY-MM-DD".
pub fn local_date_string() -> String {
    let mut st = SystemTime::default();
    unsafe { GetLocalTime(&mut st) };
    format!("{:04}-{:02}-{:02}", st.w_year, st.w_month, st.w_day)
}

/// Action to execute when Strike 3 is triggered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionMode {
    /// Actively close the target doomscroll tab via UI Automation.
    Swat,
    /// Play full alert and swat animation without closing the tab.
    NudgeOnly,
}

impl Default for ActionMode {
    fn default() -> Self {
        Self::Swat
    }
}

/// Preset trigger sensitivity profiles exposed in the System Tray menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerPreset {
    Strict,
    Normal,
    Chill,
}

/// The three-strike escalation level of doomscrolling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum StrikeLevel {
    None = 0,
    Strike1 = 1,
    Strike2 = 2,
    Strike3 = 3,
}

impl StrikeLevel {
    pub fn as_u8(self) -> u8 {
        self as u8
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "Clear",
            Self::Strike1 => "Strike 1 (Peeking)",
            Self::Strike2 => "Strike 2 (Patrolling)",
            Self::Strike3 => "Strike 3 (Swat Triggered)",
        }
    }
}

/// Thresholds and target URL patterns for doomscroll detection.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DetectorConfig {
    /// Target URL substrings or prefixes to match (e.g., "youtube.com/shorts/", "instagram.com/reels").
    pub target_rules: Vec<String>,
    /// Unique URL slug count needed to trigger Strike 1.
    pub strike_1_swipes: u32,
    /// Continuous dwell time (seconds) needed to trigger Strike 1.
    pub strike_1_secs: f32,
    /// Unique URL slug count needed to trigger Strike 2.
    pub strike_2_swipes: u32,
    /// Continuous dwell time (seconds) needed to trigger Strike 2.
    pub strike_2_secs: f32,
    /// Unique URL slug count needed to trigger Strike 3.
    pub strike_3_swipes: u32,
    /// Continuous dwell time (seconds) needed to trigger Strike 3.
    pub strike_3_secs: f32,
    /// Inactivity grace period in seconds before resetting counters.
    pub cooldown_secs: f32,
    /// Whether to allow closing pinned browser tabs.
    pub allow_close_pinned: bool,
}

impl Default for DetectorConfig {
    fn default() -> Self {
        Self {
            target_rules: vec![
                "youtube.com/shorts/".to_string(),
                "instagram.com/reels".to_string(),
            ],
            strike_1_swipes: 2,
            strike_1_secs: 20.0,
            strike_2_swipes: 4,
            strike_2_secs: 45.0,
            strike_3_swipes: 5,
            strike_3_secs: 75.0,
            cooldown_secs: 120.0,
            allow_close_pinned: false,
        }
    }
}

/// Daily and lifetime cut statistics persisted in config.toml.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct StatsConfig {
    pub date: String,
    pub tabs_cut_today: u32,
    pub total_tabs_cut: u32,
}

impl Default for StatsConfig {
    fn default() -> Self {
        Self {
            date: local_date_string(),
            tabs_cut_today: 0,
            total_tabs_cut: 0,
        }
    }
}

/// Interactive companion & guardian settings stored under `[companion]`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CompanionConfig {
    pub taskbar_home_base: bool,
    pub allow_petting: bool,
    pub allow_drag_drop: bool,
    pub scale: u32,
    pub debug_logging: bool,
    pub mercy_bribe_secs: u64,
    pub mercy_cooldown_secs: u64,
    pub afk_nap_secs: u64,
    pub low_battery_alert_pct: u8,
    pub hydration_nudge_mins: u64,
    pub active_skin: String,
    pub palette: String,
    pub custom_quotes: Vec<String>,
}

impl Default for CompanionConfig {
    fn default() -> Self {
        Self {
            taskbar_home_base: true,
            allow_petting: true,
            allow_drag_drop: true,
            scale: 3,
            debug_logging: cfg!(debug_assertions),
            mercy_bribe_secs: 120,
            mercy_cooldown_secs: 900,
            afk_nap_secs: 300,
            low_battery_alert_pct: 15,
            hydration_nudge_mins: 60,
            active_skin: "default".to_string(),
            palette: "void".to_string(),
            custom_quotes: vec![
                "Back to work.".to_string(),
                "No reels allowed.".to_string(),
                "Drink some water.".to_string(),
            ],
        }
    }
}

/// Root application configuration saved to `%APPDATA%\Kiri\config.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub action_mode: ActionMode,
    pub sound_enabled: bool,
    pub start_with_windows: bool,
    pub detector: DetectorConfig,
    pub companion: CompanionConfig,
    pub stats: StatsConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            action_mode: ActionMode::default(),
            sound_enabled: true,
            start_with_windows: false,
            detector: DetectorConfig::default(),
            companion: CompanionConfig::default(),
            stats: StatsConfig::default(),
        }
    }
}

impl AppConfig {
    pub fn config_path() -> PathBuf {
        crate::logger::app_data_dir().join("config.toml")
    }

    /// Loads config from `%APPDATA%\Kiri\config.toml` or writes defaults on first run.
    pub fn load_or_create() -> Self {
        let path = Self::config_path();
        let mut cfg = if let Ok(contents) = fs::read_to_string(&path) {
            match toml::from_str::<Self>(&contents) {
                Ok(parsed) => parsed,
                Err(e) => {
                    crate::logger::log_warn(&format!(
                        "Failed to parse {}: {e}. Using defaults.",
                        path.display()
                    ));
                    Self::default()
                }
            }
        } else {
            let default_cfg = Self::default();
            let _ = default_cfg.save();
            default_cfg
        };

        if cfg.refresh_daily_stats(&local_date_string()) {
            let _ = cfg.save();
        }
        cfg
    }

    /// Saves current configuration atomically to `%APPDATA%\Kiri\config.toml`.
    pub fn save(&self) -> Result<(), String> {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create_dir_all failed: {e}"))?;
        }
        let body = toml::to_string_pretty(self).map_err(|e| format!("toml serialize failed: {e}"))?;
        fs::write(&path, body).map_err(|e| format!("write failed: {e}"))
    }

    /// Resets `tabs_cut_today` cleanly when local calendar date changes.
    /// Returns true if a rollover occurred.
    pub fn refresh_daily_stats(&mut self, today: &str) -> bool {
        if self.stats.date != today {
            self.stats.date = today.to_string();
            self.stats.tabs_cut_today = 0;
            true
        } else {
            false
        }
    }

    /// Increments daily and total cut counters and persists config.
    pub fn record_tab_cut(&mut self) {
        let today = local_date_string();
        self.refresh_daily_stats(&today);
        self.stats.tabs_cut_today = self.stats.tabs_cut_today.saturating_add(1);
        self.stats.total_tabs_cut = self.stats.total_tabs_cut.saturating_add(1);
        if let Err(e) = self.save() {
            crate::logger::log_warn(&format!("Failed to persist updated tab stats: {e}"));
        }
    }

    /// Applies a trigger limit preset (Strict / Normal / Chill).
    pub fn apply_preset(&mut self, preset: TriggerPreset) {
        match preset {
            TriggerPreset::Strict => {
                self.detector.strike_1_swipes = 1;
                self.detector.strike_1_secs = 12.0;
                self.detector.strike_2_swipes = 2;
                self.detector.strike_2_secs = 28.0;
                self.detector.strike_3_swipes = 3;
                self.detector.strike_3_secs = 45.0;
            }
            TriggerPreset::Normal => {
                self.detector.strike_1_swipes = 2;
                self.detector.strike_1_secs = 20.0;
                self.detector.strike_2_swipes = 4;
                self.detector.strike_2_secs = 45.0;
                self.detector.strike_3_swipes = 5;
                self.detector.strike_3_secs = 75.0;
            }
            TriggerPreset::Chill => {
                self.detector.strike_1_swipes = 4;
                self.detector.strike_1_secs = 35.0;
                self.detector.strike_2_swipes = 7;
                self.detector.strike_2_secs = 75.0;
                self.detector.strike_3_swipes = 10;
                self.detector.strike_3_secs = 120.0;
            }
        }
    }

    /// Detects the active preset if thresholds match one of the built-in profiles.
    pub fn active_preset(&self) -> Option<TriggerPreset> {
        match self.detector.strike_3_swipes {
            3 => Some(TriggerPreset::Strict),
            5 => Some(TriggerPreset::Normal),
            10 => Some(TriggerPreset::Chill),
            _ => None,
        }
    }
}

/// Registers or removes Kiri under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
pub fn sync_startup_registry(enabled: bool) -> Result<(), String> {
    let subkey = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let value_name = w!("Kiri");

    unsafe {
        let mut hkey = HKEY::default();
        let status = RegOpenKeyExW(HKEY_CURRENT_USER, subkey, Some(0), KEY_SET_VALUE, &mut hkey);
        if status != ERROR_SUCCESS {
            return Err(format!("RegOpenKeyExW failed with {:?}", status));
        }

        let res = if enabled {
            let exe_path = std::env::current_exe()
                .map_err(|e| format!("current_exe failed: {e}"))?;
            let quoted = format!("\"{}\"", exe_path.display());
            let wide: Vec<u16> = quoted.encode_utf16().chain(std::iter::once(0)).collect();
            let byte_slice =
                std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
            let st = RegSetValueExW(hkey, value_name, Some(0), REG_SZ, Some(byte_slice));
            if st == ERROR_SUCCESS {
                Ok(())
            } else {
                Err(format!("RegSetValueExW failed with {:?}", st))
            }
        } else {
            let st = RegDeleteValueW(hkey, value_name);
            // ERROR_FILE_NOT_FOUND (2) is fine if already removed
            if st == ERROR_SUCCESS || st.0 == 2 {
                Ok(())
            } else {
                Err(format!("RegDeleteValueW failed with {:?}", st))
            }
        };

        let _ = RegCloseKey(hkey);
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_config_roundtrip_and_presets() {
        let mut cfg = AppConfig::default();
        assert_eq!(cfg.active_preset(), Some(TriggerPreset::Normal));

        cfg.apply_preset(TriggerPreset::Strict);
        assert_eq!(cfg.detector.strike_3_swipes, 3);
        assert_eq!(cfg.active_preset(), Some(TriggerPreset::Strict));

        let serialized = toml::to_string_pretty(&cfg).expect("serialize config");
        let parsed: AppConfig = toml::from_str(&serialized).expect("deserialize config");
        assert_eq!(parsed.detector.strike_3_swipes, 3);
        assert_eq!(parsed.action_mode, ActionMode::Swat);
    }

    #[test]
    fn test_daily_stats_midnight_reset() {
        let mut cfg = AppConfig::default();
        cfg.stats.date = "2026-11-27".to_string();
        cfg.stats.tabs_cut_today = 7;
        cfg.stats.total_tabs_cut = 42;

        // Same day -> no reset
        assert!(!cfg.refresh_daily_stats("2026-11-27"));
        assert_eq!(cfg.stats.tabs_cut_today, 7);

        // Next day -> resets today's count, keeps total
        assert!(cfg.refresh_daily_stats("2026-11-28"));
        assert_eq!(cfg.stats.tabs_cut_today, 0);
        assert_eq!(cfg.stats.total_tabs_cut, 42);
    }
}
