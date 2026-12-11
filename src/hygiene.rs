use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT,
};

pub const SNOOZE_HOTKEY_ID: i32 = 1;
const DEFAULT_SNOOZE_DURATION: Duration = Duration::from_secs(15 * 60);

/// Holds the Win32 named mutex (`Local\Kiri_SingleInstance_Mutex`) so only
/// a single instance runs at any time.
pub struct SingleInstanceGuard {
    handle: HANDLE,
}

impl SingleInstanceGuard {
    /// Attempts to acquire the main Kiri named mutex.
    pub fn acquire() -> Option<Self> {
        Self::acquire_named("Local\\Kiri_SingleInstance_Mutex")
    }

    /// Attempts to acquire a caller-specified named mutex.
    pub fn acquire_named(mutex_name: &str) -> Option<Self> {
        let wide: Vec<u16> = mutex_name.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            match CreateMutexW(None, true, PCWSTR(wide.as_ptr())) {
                Ok(handle) => {
                    if GetLastError() == ERROR_ALREADY_EXISTS {
                        let _ = CloseHandle(handle);
                        None
                    } else {
                        Some(Self { handle })
                    }
                }
                Err(_) => None,
            }
        }
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

/// Registers the global mercy hotkey (`Ctrl+Shift+Alt+K`) to toggle 15-minute snooze.
pub fn register_snooze_hotkey(hwnd: HWND) -> bool {
    let modifiers = MOD_CONTROL | MOD_SHIFT | MOD_ALT | MOD_NOREPEAT;
    let vk_k = 0x4Bu32;
    unsafe { RegisterHotKey(Some(hwnd), SNOOZE_HOTKEY_ID, modifiers, vk_k).is_ok() }
}

pub fn unregister_snooze_hotkey(hwnd: HWND) {
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), SNOOZE_HOTKEY_ID);
    }
}

/// Tracks 15-minute snooze state cleanly.
#[derive(Debug, Default)]
pub struct SnoozeTimer {
    until: Option<Instant>,
}

impl SnoozeTimer {
    pub fn toggle(&mut self) -> bool {
        if self.is_active() {
            self.until = None;
            false
        } else {
            self.until = Some(Instant::now() + DEFAULT_SNOOZE_DURATION);
            true
        }
    }

    /// Returns true if currently snoozed, clearing automatically if expired.
    pub fn is_active(&mut self) -> bool {
        if let Some(deadline) = self.until {
            if Instant::now() < deadline {
                return true;
            }
            self.until = None;
        }
        false
    }

    pub fn remaining_mins(&mut self) -> Option<u64> {
        if self.is_active() {
            self.until
                .map(|d| (d.saturating_duration_since(Instant::now()).as_secs() + 59) / 60)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_snooze_timer_toggle() {
        let mut timer = SnoozeTimer::default();
        assert!(!timer.is_active());
        assert!(timer.toggle());
        assert!(timer.is_active());
        assert_eq!(timer.remaining_mins(), Some(15));
        assert!(!timer.toggle());
        assert!(!timer.is_active());
    }
}
