use std::time::{Duration, Instant};

use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

use crate::config::CompanionConfig;

const POLL_INTERVAL: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemAlert {
    EnterNap,
    WakeStretch,
    LowBattery(u8),
    HydrationNudge,
}

/// Polls Windows idle time, battery status, and continuous active streaks every 10s.
pub struct SystemMonitor {
    last_poll: Option<Instant>,
    pub is_afk: bool,
    battery_alert_sent: bool,
    pub active_streak_secs: f32,
}

impl SystemMonitor {
    pub fn new() -> Self {
        Self {
            last_poll: None,
            is_afk: false,
            battery_alert_sent: false,
            active_streak_secs: 0.0,
        }
    }

    /// Queries Windows input idle state frequently when napping (so waking feels instant)
    /// and otherwise runs full battery/AFK/hydration checks once every 10 seconds.
    pub fn poll(&mut self, now: Instant, cfg: &CompanionConfig) -> Vec<SystemAlert> {
        if self.is_afk {
            let idle_secs = query_idle_secs();
            if idle_secs < cfg.afk_nap_secs {
                self.is_afk = false;
                self.active_streak_secs = 0.0;
                self.last_poll = Some(now);
                return vec![SystemAlert::WakeStretch];
            }
        }

        let dt_secs = match self.last_poll {
            Some(prev) => {
                let elapsed = now.duration_since(prev);
                if elapsed < POLL_INTERVAL {
                    return Vec::new();
                }
                elapsed.as_secs_f32()
            }
            None => 0.0,
        };
        self.last_poll = Some(now);

        let idle_secs = query_idle_secs();
        let (on_battery, battery_pct) = query_battery_status();
        self.evaluate_sample(idle_secs, on_battery, battery_pct, dt_secs, cfg)
    }

    pub fn evaluate_sample(
        &mut self,
        idle_secs: u64,
        on_battery: bool,
        battery_pct: u8,
        dt_secs: f32,
        cfg: &CompanionConfig,
    ) -> Vec<SystemAlert> {
        let mut alerts = Vec::new();

        // 1. AFK Nap / Wake Stretch
        if cfg.afk_nap_secs > 0 && idle_secs >= cfg.afk_nap_secs {
            if !self.is_afk {
                self.is_afk = true;
                self.active_streak_secs = 0.0;
                alerts.push(SystemAlert::EnterNap);
            }
        } else {
            if self.is_afk {
                self.is_afk = false;
                self.active_streak_secs = 0.0;
                alerts.push(SystemAlert::WakeStretch);
            }

            // 2. Hydration / Break Nudge after continuous non-AFK usage
            if cfg.hydration_nudge_mins > 0 {
                self.active_streak_secs += dt_secs.max(0.0);
                let threshold_secs = (cfg.hydration_nudge_mins as f32) * 60.0;
                if self.active_streak_secs >= threshold_secs {
                    self.active_streak_secs = 0.0;
                    alerts.push(SystemAlert::HydrationNudge);
                }
            }
        }

        // 3. Low Battery Alert (once per discharge cycle)
        if cfg.low_battery_alert_pct > 0 && on_battery && battery_pct <= cfg.low_battery_alert_pct {
            if !self.battery_alert_sent {
                self.battery_alert_sent = true;
                alerts.push(SystemAlert::LowBattery(battery_pct));
            }
        } else if !on_battery || battery_pct > cfg.low_battery_alert_pct.saturating_add(5) {
            self.battery_alert_sent = false;
        }

        alerts
    }
}

fn query_idle_secs() -> u64 {
    unsafe {
        let mut lii = LASTINPUTINFO {
            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        if GetLastInputInfo(&mut lii).as_bool() {
            let now_ticks = GetTickCount();
            let idle_ms = now_ticks.wrapping_sub(lii.dwTime);
            (idle_ms / 1000) as u64
        } else {
            0
        }
    }
}

fn query_battery_status() -> (bool, u8) {
    unsafe {
        let mut status = SYSTEM_POWER_STATUS::default();
        if GetSystemPowerStatus(&mut status).is_ok() {
            // ACLineStatus == 0 -> Offline (battery), BatteryFlag 128 -> No system battery
            let has_battery = status.BatteryFlag != 128 && status.BatteryLifePercent <= 100;
            let on_battery = has_battery && status.ACLineStatus == 0;
            (on_battery, status.BatteryLifePercent)
        } else {
            (false, 255)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_afk_nap_and_wake_stretch() {
        let mut monitor = SystemMonitor::new();
        let cfg = CompanionConfig::default();

        let a1 = monitor.evaluate_sample(305, false, 100, 10.0, &cfg);
        assert_eq!(a1, vec![SystemAlert::EnterNap]);
        assert!(monitor.is_afk);

        // Staying AFK does not repeat EnterNap
        let a2 = monitor.evaluate_sample(315, false, 100, 10.0, &cfg);
        assert!(a2.is_empty());

        // Returning from AFK triggers WakeStretch
        let a3 = monitor.evaluate_sample(0, false, 100, 10.0, &cfg);
        assert_eq!(a3, vec![SystemAlert::WakeStretch]);
        assert!(!monitor.is_afk);
    }

    #[test]
    fn test_low_battery_once_per_cycle_and_hydration() {
        let mut monitor = SystemMonitor::new();
        let mut cfg = CompanionConfig::default();
        cfg.hydration_nudge_mins = 1; // 60s for test

        let a1 = monitor.evaluate_sample(1, true, 14, 30.0, &cfg);
        assert_eq!(a1, vec![SystemAlert::LowBattery(14)]);

        // Does not spam LowBattery while still discharging
        let a2 = monitor.evaluate_sample(1, true, 12, 35.0, &cfg);
        assert_eq!(a2, vec![SystemAlert::HydrationNudge]);

        // Plugging charger resets discharge cycle lock
        let _ = monitor.evaluate_sample(1, false, 12, 10.0, &cfg);
        let a3 = monitor.evaluate_sample(1, true, 10, 10.0, &cfg);
        assert_eq!(a3, vec![SystemAlert::LowBattery(10)]);
    }
}
