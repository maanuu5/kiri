use std::path::Path;
use windows::Win32::Foundation::{CloseHandle, HWND, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Shell::{
    SHQueryUserNotificationState, QUNS_APP, QUNS_BUSY, QUNS_PRESENTATION_MODE,
    QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, IsIconic,
    IsWindow, IsWindowVisible, IsZoomed,
};

/// Supported Chromium-based browser process names.
pub const SUPPORTED_BROWSERS: &[&str] = &[
    "chrome.exe",
    "msedge.exe",
    "brave.exe",
    "vivaldi.exe",
];


/// Screen-space rectangle representation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WindowRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl WindowRect {
    pub fn from_win32(r: RECT) -> Self {
        Self {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        }
    }

    pub fn width(&self) -> i32 {
        self.right - self.left
    }

    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
}

/// Window-relative coordinates (offset from parent browser window top-left).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RelativeRect {
    pub rel_x: i32,
    pub rel_y: i32,
    pub width: i32,
    pub height: i32,
}

impl RelativeRect {
    pub fn from_screen(screen_rect: WindowRect, window_rect: WindowRect) -> Self {
        Self {
            rel_x: screen_rect.left - window_rect.left,
            rel_y: screen_rect.top - window_rect.top,
            width: screen_rect.width(),
            height: screen_rect.height(),
        }
    }
}

/// Real-time metadata for a detected foreground browser window.
#[derive(Debug, Clone)]
pub struct BrowserWindowInfo {
    pub hwnd: HWND,
    pub process_name: String,
    pub window_rect: WindowRect,
    pub is_maximized: bool,
    pub is_fullscreen: bool,
}

/// Inspects the current foreground window.
/// If it matches a supported Chromium browser and is not minimized, returns its details.
pub fn get_foreground_browser_info() -> Option<BrowserWindowInfo> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() || IsIconic(hwnd).as_bool() {
            return None;
        }

        let mut process_id: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut process_id));
        if process_id == 0 {
            return None;
        }

        let proc_handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id).ok()?;
        let mut buffer = [0u16; 1024];
        let mut size = buffer.len() as u32;

        let query_res = QueryFullProcessImageNameW(
            proc_handle,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buffer.as_mut_ptr()),
            &mut size,
        );
        let _ = CloseHandle(proc_handle);

        if query_res.is_err() || size == 0 {
            return None;
        }

        let full_path = String::from_utf16_lossy(&buffer[..size as usize]);
        let exe_name = Path::new(&full_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        if !SUPPORTED_BROWSERS.contains(&exe_name.as_str()) {
            return None;
        }

        let Some(win_rect) = get_valid_window_rect(hwnd) else {
            return None;
        };
        let window_rect = WindowRect::from_win32(win_rect);
        let is_maximized = IsZoomed(hwnd).as_bool();

        // Check if window covers the entire monitor (true fullscreen video/mode)
        let is_fullscreen = is_fullscreen_window(hwnd, &win_rect);

        Some(BrowserWindowInfo {
            hwnd,
            process_name: exe_name,
            window_rect,
            is_maximized,
            is_fullscreen,
        })
    }
}

/// Validates that `hwnd` exists, is visible, not minimized, not DWM-cloaked, and
/// has sane on-screen dimensions (rejecting Windows `-32000` minimized sentinels).
pub fn get_valid_window_rect(hwnd: HWND) -> Option<RECT> {
    if hwnd.0.is_null() {
        return None;
    }
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool()
            || !IsWindowVisible(hwnd).as_bool()
            || IsIconic(hwnd).as_bool()
        {
            return None;
        }

        let mut cloaked: u32 = 0;
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut std::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
        {
            return None;
        }

        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() {
            return None;
        }
        let w = rect.right - rect.left;
        let h = rect.bottom - rect.top;
        if w <= 16 || h <= 16 || rect.left <= -25000 || rect.top <= -25000 {
            return None;
        }
        Some(rect)
    }
}

/// Uses `SHQueryUserNotificationState` to detect fullscreen videos, D3D games, or presentation mode.
pub fn is_system_fullscreen_or_game() -> bool {
    unsafe {
        match SHQueryUserNotificationState() {
            Ok(state) => {
                state == QUNS_BUSY
                    || state == QUNS_RUNNING_D3D_FULL_SCREEN
                    || state == QUNS_PRESENTATION_MODE
                    || state == QUNS_APP
            }
            Err(_) => false,
        }
    }
}

/// Determines if a window RECT matches or exceeds monitor bounds.
unsafe fn is_fullscreen_window(hwnd: HWND, win_rect: &RECT) -> bool {
    let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    if monitor.0.is_null() {
        return false;
    }

    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };

    if GetMonitorInfoW(monitor, &mut mi).as_bool() {
        win_rect.left <= mi.rcMonitor.left
            && win_rect.top <= mi.rcMonitor.top
            && win_rect.right >= mi.rcMonitor.right
            && win_rect.bottom >= mi.rcMonitor.bottom
    } else {
        false
    }
}

/// Returns true when the foreground window belongs to Kiri itself (e.g. tray menu)
/// or the Windows taskbar/tray shell, so opening tray settings never hides the cat.
pub fn is_tray_or_shell_foreground(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    unsafe {
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == std::process::id() {
            return true;
        }

        let mut class_buf = [0u16; 128];
        let len = GetClassNameW(hwnd, &mut class_buf);
        if len > 0 {
            let class_name = String::from_utf16_lossy(&class_buf[..len as usize]);
            return matches!(
                class_name.as_str(),
                "Shell_TrayWnd"
                    | "Shell_SecondaryTrayWnd"
                    | "NotifyIconOverflowWindow"
                    | "TopLevelWindowForOverflowXamlIsland"
                    | "Windows.UI.Core.CoreWindow"
                    | "#32768"
            );
        }
        false
    }
}
