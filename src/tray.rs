use std::cell::Cell;
use std::ptr::null_mut;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    GetCursorPos, LoadIconW, PostMessageW, RegisterClassExW, SetForegroundWindow, TrackPopupMenu,
    HCURSOR, HICON, HMENU, IDI_APPLICATION, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR,
    MF_STRING, MF_UNCHECKED, SW_SHOWNORMAL, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSEXW, WNDCLASS_STYLES,
    WS_EX_TOOLWINDOW, WS_POPUP,
};

use crate::config::{ActionMode, AppConfig, TriggerPreset};
use crate::logger::app_data_dir;
use crate::overlay::WM_APP_TRAY;
use crate::sprite::{list_custom_skins, skins_dir, SpritePalette};

const TRAY_ICON_ID: u32 = 1;
const TRAY_CLASS_NAME: PCWSTR = w!("KiriTrayHelperWindowClass");

thread_local! {
    static TRAY_CLICK_PENDING: Cell<bool> = const { Cell::new(false) };
}

const IDM_PAUSE_15M: u32 = 1001;
const IDM_MODE_SWAT: u32 = 1002;
const IDM_MODE_NUDGE: u32 = 1003;
const IDM_LIMIT_STRICT: u32 = 1004;
const IDM_LIMIT_NORMAL: u32 = 1005;
const IDM_LIMIT_CHILL: u32 = 1006;
const IDM_TOGGLE_SOUND: u32 = 1007;
const IDM_TOGGLE_STARTUP: u32 = 1008;
const IDM_OPEN_FOLDER: u32 = 1009;
const IDM_QUIT: u32 = 1010;
const IDM_HOME_BASE: u32 = 1011;
const IDM_LASER_MODE: u32 = 1012;
const IDM_DROP_FISH: u32 = 1013;
const IDM_FOCUS_25M: u32 = 1014;
const IDM_FOCUS_50M: u32 = 1015;
const IDM_FOCUS_STOP: u32 = 1016;
const IDM_PALETTE_VOID: u32 = 1020;
const IDM_PALETTE_TABBY: u32 = 1021;
const IDM_PALETTE_TUXEDO: u32 = 1022;
const IDM_PALETTE_CALICO: u32 = 1023;
const IDM_PALETTE_SAKURA: u32 = 1024;
const IDM_SKIN_DEFAULT: u32 = 1030;
const IDM_SKIN_OPEN_DIR: u32 = 1031;
const IDM_SKIN_CUSTOM_BASE: u32 = 1100;

/// User action chosen from the system tray popup menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayAction {
    ToggleSnooze,
    ToggleHomeBase,
    StartLaserMode,
    DropFishTreat,
    StartFocus25m,
    StartDeepWork50m,
    StopFocusGuard,
    SetPalette(SpritePalette),
    SetSkin(String),
    OpenSkinsFolder,
    SetActionMode(ActionMode),
    SetTriggerPreset(TriggerPreset),
    ToggleSound,
    ToggleStartWithWindows,
    OpenConfigFolder,
    Quit,
}

/// Manages the native Win32 system tray icon and dynamic context menu.
/// Cleanly deletes the tray icon on `Drop` so no ghost icon lingers.
pub struct TrayManager {
    hwnd: HWND,
    nid: NOTIFYICONDATAW,
    added: bool,
}

impl TrayManager {
    pub fn new() -> Self {
        let hwnd = create_tray_helper_window();
        let hicon = load_tray_icon();
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_ID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_APP_TRAY,
            hIcon: hicon,
            ..Default::default()
        };

        let tip: Vec<u16> = "Kiri — Pixel Cat Doomscroll Patrol"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let copy_len = tip.len().min(nid.szTip.len());
        nid.szTip[..copy_len].copy_from_slice(&tip[..copy_len]);
        if copy_len == nid.szTip.len() {
            nid.szTip[nid.szTip.len() - 1] = 0;
        }

        let added = if !hwnd.0.is_null() {
            unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() }
        } else {
            false
        };
        if !added {
            crate::logger::log_warn("Shell_NotifyIconW(NIM_ADD) returned false");
        }

        Self { hwnd, nid, added }
    }

    pub fn take_tray_click() -> bool {
        TRAY_CLICK_PENDING.with(|f| f.replace(false))
    }

    /// Displays the context menu at the cursor position and returns the chosen action.
    pub fn show_context_menu(
        &self,
        config: &AppConfig,
        snooze_remaining_mins: Option<u64>,
        focus_status: Option<&str>,
    ) -> Option<TrayAction> {
        unsafe {
            let Ok(hmenu) = CreatePopupMenu() else {
                return None;
            };

            let tabs_today = config.stats.tabs_cut_today;
            let mins_saved = tabs_today * 4;
            let header_text = format!("Tabs Cut Today: {tabs_today} (~{mins_saved}m saved)");
            append_item(hmenu, 0, &header_text, MF_GRAYED);
            if let Some(focus) = focus_status {
                append_item(hmenu, 0, focus, MF_GRAYED);
            }
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());

            let pause_label = match snooze_remaining_mins {
                Some(m) => format!("Paused ({m}m left) — Resume"),
                None => "Pause for 15 Minutes".to_string(),
            };
            let pause_flag = if snooze_remaining_mins.is_some() {
                MF_CHECKED
            } else {
                MF_UNCHECKED
            };
            append_item(hmenu, IDM_PAUSE_15M as usize, &pause_label, MF_STRING | pause_flag);

            // Companion interactive controls
            append_item(
                hmenu,
                IDM_HOME_BASE as usize,
                "Home Base on Taskbar",
                MF_STRING
                    | if config.companion.taskbar_home_base {
                        MF_CHECKED
                    } else {
                        MF_UNCHECKED
                    },
            );
            append_item(hmenu, IDM_LASER_MODE as usize, "Laser Mode (30s)", MF_STRING);
            append_item(hmenu, IDM_DROP_FISH as usize, "Drop Fish Treat", MF_STRING);

            // Focus Guard (Pomodoro) submenu
            if let Ok(focus_sub) = CreatePopupMenu() {
                append_item(focus_sub, IDM_FOCUS_25M as usize, "Start 25m Focus", MF_STRING);
                append_item(focus_sub, IDM_FOCUS_50M as usize, "Start 50m Deep Work", MF_STRING);
                let stop_flags = if focus_status.is_some() {
                    MF_STRING
                } else {
                    MF_GRAYED
                };
                append_item(focus_sub, IDM_FOCUS_STOP as usize, "Stop Focus", stop_flags);
                append_submenu(hmenu, focus_sub, "Focus Guard");
            }

            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());

            // Mode submenu
            if let Ok(mode_sub) = CreatePopupMenu() {
                append_item(
                    mode_sub,
                    IDM_MODE_SWAT as usize,
                    "Swat Tab",
                    MF_STRING
                        | if config.action_mode == ActionMode::Swat {
                            MF_CHECKED
                        } else {
                            MF_UNCHECKED
                        },
                );
                append_item(
                    mode_sub,
                    IDM_MODE_NUDGE as usize,
                    "Nudge Only",
                    MF_STRING
                        | if config.action_mode == ActionMode::NudgeOnly {
                            MF_CHECKED
                        } else {
                            MF_UNCHECKED
                        },
                );
                append_submenu(hmenu, mode_sub, "Mode");
            }

            // Trigger Limit submenu
            if let Ok(limit_sub) = CreatePopupMenu() {
                let preset = config.active_preset();
                append_item(
                    limit_sub,
                    IDM_LIMIT_STRICT as usize,
                    "Strict (3 Swipes / 45s)",
                    MF_STRING
                        | if preset == Some(TriggerPreset::Strict) {
                            MF_CHECKED
                        } else {
                            MF_UNCHECKED
                        },
                );
                append_item(
                    limit_sub,
                    IDM_LIMIT_NORMAL as usize,
                    "Normal (5 Swipes / 75s)",
                    MF_STRING
                        | if preset == Some(TriggerPreset::Normal) {
                            MF_CHECKED
                        } else {
                            MF_UNCHECKED
                        },
                );
                append_item(
                    limit_sub,
                    IDM_LIMIT_CHILL as usize,
                    "Chill (10 Swipes / 120s)",
                    MF_STRING
                        | if preset == Some(TriggerPreset::Chill) {
                            MF_CHECKED
                        } else {
                            MF_UNCHECKED
                        },
                );
                append_submenu(hmenu, limit_sub, "Trigger Limit");
            }

            // Palettes submenu
            let current_palette = SpritePalette::from_name(&config.companion.palette);
            if let Ok(pal_sub) = CreatePopupMenu() {
                let palettes = [
                    (IDM_PALETTE_VOID, SpritePalette::Void),
                    (IDM_PALETTE_TABBY, SpritePalette::Tabby),
                    (IDM_PALETTE_TUXEDO, SpritePalette::Tuxedo),
                    (IDM_PALETTE_CALICO, SpritePalette::Calico),
                    (IDM_PALETTE_SAKURA, SpritePalette::Sakura),
                ];
                for (id, pal) in palettes {
                    append_item(
                        pal_sub,
                        id as usize,
                        pal.display_name(),
                        MF_STRING
                            | if current_palette == pal {
                                MF_CHECKED
                            } else {
                                MF_UNCHECKED
                            },
                    );
                }
                append_submenu(hmenu, pal_sub, "Palettes");
            }

            // Custom Skins submenu
            let custom_skins = list_custom_skins();
            if let Ok(skin_sub) = CreatePopupMenu() {
                let is_default = config.companion.active_skin.eq_ignore_ascii_case("default");
                append_item(
                    skin_sub,
                    IDM_SKIN_DEFAULT as usize,
                    "Default Kitty",
                    MF_STRING | if is_default { MF_CHECKED } else { MF_UNCHECKED },
                );
                for (idx, skin_name) in custom_skins.iter().enumerate() {
                    let checked = config.companion.active_skin == *skin_name;
                    append_item(
                        skin_sub,
                        (IDM_SKIN_CUSTOM_BASE as usize) + idx,
                        skin_name,
                        MF_STRING | if checked { MF_CHECKED } else { MF_UNCHECKED },
                    );
                }
                let _ = AppendMenuW(skin_sub, MF_SEPARATOR, 0, PCWSTR::null());
                append_item(skin_sub, IDM_SKIN_OPEN_DIR as usize, "Open Skins Folder", MF_STRING);
                append_submenu(hmenu, skin_sub, "Skins");
            }

            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());

            append_item(
                hmenu,
                IDM_TOGGLE_SOUND as usize,
                "Sound Effects",
                MF_STRING
                    | if config.sound_enabled {
                        MF_CHECKED
                    } else {
                        MF_UNCHECKED
                    },
            );
            append_item(
                hmenu,
                IDM_TOGGLE_STARTUP as usize,
                "Start with Windows",
                MF_STRING
                    | if config.start_with_windows {
                        MF_CHECKED
                    } else {
                        MF_UNCHECKED
                    },
            );

            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
            append_item(hmenu, IDM_OPEN_FOLDER as usize, "Open Config & Logs Folder", MF_STRING);
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
            append_item(hmenu, IDM_QUIT as usize, "Quit", MF_STRING);

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(self.hwnd);

            let cmd = TrackPopupMenu(
                hmenu,
                TPM_RETURNCMD | TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON,
                pt.x,
                pt.y,
                None,
                self.hwnd,
                None,
            );

            // KB135788: flush message queue so clicking outside closes cleanly
            let _ = PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(hmenu);

            map_command_id(cmd.0 as u32, &custom_skins)
        }
    }
}

impl Drop for TrayManager {
    fn drop(&mut self) {
        if self.added {
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &self.nid);
            }
            self.added = false;
        }
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

fn create_tray_helper_window() -> HWND {
    unsafe {
        let Ok(instance) = GetModuleHandleW(None) else {
            return HWND(null_mut());
        };
        let wnd_class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: WNDCLASS_STYLES(0),
            lpfnWndProc: Some(tray_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance.into(),
            hIcon: HICON(null_mut()),
            hCursor: HCURSOR(null_mut()),
            hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(null_mut()),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: TRAY_CLASS_NAME,
            hIconSm: HICON(null_mut()),
        };
        let _ = RegisterClassExW(&wnd_class);

        // Normal activatable hidden helper window (NO WS_EX_NOACTIVATE / WS_EX_TRANSPARENT)
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            TRAY_CLASS_NAME,
            w!("Kiri Tray"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        )
        .unwrap_or(HWND(null_mut()))
    }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_APP_TRAY {
        let sub = lparam.0 as u32;
        if sub == WM_RBUTTONUP || sub == WM_LBUTTONUP {
            TRAY_CLICK_PENDING.with(|f| f.set(true));
        }
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

pub fn open_config_folder(hwnd: HWND) {
    let dir = app_data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let wide: Vec<u16> = dir
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        ShellExecuteW(
            Some(hwnd),
            w!("open"),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

pub fn open_skins_folder(hwnd: HWND) {
    let dir = skins_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path_str = dir.to_string_lossy();
    let wide: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        ShellExecuteW(
            Some(hwnd),
            w!("open"),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

fn load_tray_icon() -> HICON {
    unsafe {
        if let Ok(inst) = GetModuleHandleW(None) {
            if let Ok(icon) = LoadIconW(Some(inst.into()), w!("1")) {
                return icon;
            }
            if let Ok(icon) = LoadIconW(Some(inst.into()), PCWSTR(1usize as *const u16)) {
                return icon;
            }
        }
        LoadIconW(None, IDI_APPLICATION).unwrap_or(HICON(null_mut()))
    }
}

fn append_item(
    menu: HMENU,
    id: usize,
    label: &str,
    flags: windows::Win32::UI::WindowsAndMessaging::MENU_ITEM_FLAGS,
) {
    let wide: Vec<u16> = label.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = AppendMenuW(menu, flags, id, PCWSTR(wide.as_ptr()));
    }
}

fn append_submenu(parent: HMENU, sub: HMENU, label: &str) {
    let wide: Vec<u16> = label.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = AppendMenuW(parent, MF_POPUP | MF_STRING, sub.0 as usize, PCWSTR(wide.as_ptr()));
    }
}

fn map_command_id(id: u32, custom_skins: &[String]) -> Option<TrayAction> {
    if id >= IDM_SKIN_CUSTOM_BASE {
        let idx = (id - IDM_SKIN_CUSTOM_BASE) as usize;
        if let Some(name) = custom_skins.get(idx) {
            return Some(TrayAction::SetSkin(name.clone()));
        }
    }
    match id {
        IDM_PAUSE_15M => Some(TrayAction::ToggleSnooze),
        IDM_HOME_BASE => Some(TrayAction::ToggleHomeBase),
        IDM_LASER_MODE => Some(TrayAction::StartLaserMode),
        IDM_DROP_FISH => Some(TrayAction::DropFishTreat),
        IDM_FOCUS_25M => Some(TrayAction::StartFocus25m),
        IDM_FOCUS_50M => Some(TrayAction::StartDeepWork50m),
        IDM_FOCUS_STOP => Some(TrayAction::StopFocusGuard),
        IDM_PALETTE_VOID => Some(TrayAction::SetPalette(SpritePalette::Void)),
        IDM_PALETTE_TABBY => Some(TrayAction::SetPalette(SpritePalette::Tabby)),
        IDM_PALETTE_TUXEDO => Some(TrayAction::SetPalette(SpritePalette::Tuxedo)),
        IDM_PALETTE_CALICO => Some(TrayAction::SetPalette(SpritePalette::Calico)),
        IDM_PALETTE_SAKURA => Some(TrayAction::SetPalette(SpritePalette::Sakura)),
        IDM_SKIN_DEFAULT => Some(TrayAction::SetSkin("default".to_string())),
        IDM_SKIN_OPEN_DIR => Some(TrayAction::OpenSkinsFolder),
        IDM_MODE_SWAT => Some(TrayAction::SetActionMode(ActionMode::Swat)),
        IDM_MODE_NUDGE => Some(TrayAction::SetActionMode(ActionMode::NudgeOnly)),
        IDM_LIMIT_STRICT => Some(TrayAction::SetTriggerPreset(TriggerPreset::Strict)),
        IDM_LIMIT_NORMAL => Some(TrayAction::SetTriggerPreset(TriggerPreset::Normal)),
        IDM_LIMIT_CHILL => Some(TrayAction::SetTriggerPreset(TriggerPreset::Chill)),
        IDM_TOGGLE_SOUND => Some(TrayAction::ToggleSound),
        IDM_TOGGLE_STARTUP => Some(TrayAction::ToggleStartWithWindows),
        IDM_OPEN_FOLDER => Some(TrayAction::OpenConfigFolder),
        IDM_QUIT => Some(TrayAction::Quit),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_tray_command_mapping() {
        let skins = vec!["mochi.png".to_string(), "calico.png".to_string()];
        assert_eq!(map_command_id(IDM_PAUSE_15M, &skins), Some(TrayAction::ToggleSnooze));
        assert_eq!(map_command_id(IDM_HOME_BASE, &skins), Some(TrayAction::ToggleHomeBase));
        assert_eq!(
            map_command_id(IDM_PALETTE_SAKURA, &skins),
            Some(TrayAction::SetPalette(SpritePalette::Sakura))
        );
        assert_eq!(
            map_command_id(IDM_SKIN_CUSTOM_BASE + 1, &skins),
            Some(TrayAction::SetSkin("calico.png".to_string()))
        );
        assert_eq!(
            map_command_id(IDM_MODE_NUDGE, &skins),
            Some(TrayAction::SetActionMode(ActionMode::NudgeOnly))
        );
        assert_eq!(
            map_command_id(IDM_LIMIT_CHILL, &skins),
            Some(TrayAction::SetTriggerPreset(TriggerPreset::Chill))
        );
        assert_eq!(map_command_id(IDM_QUIT, &skins), Some(TrayAction::Quit));
        assert_eq!(map_command_id(0, &skins), None);
    }
}
