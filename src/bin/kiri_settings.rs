#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::cell::RefCell;
use std::process::Command;
use std::ptr::null_mut;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
    CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, Ellipse, EndPaint, FillRect,
    InvalidateRect, RoundRect, SelectObject, SetBkColor, SetBkMode, SetDIBitsToDevice,
    SetTextColor, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, DT_CENTER, DT_LEFT,
    DT_RIGHT, DT_SINGLELINE, DT_VCENTER, FONT_CHARSET, FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION,
    FONT_QUALITY, HBRUSH, HDC, HFONT, PAINTSTRUCT, PS_SOLID, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CreateWindowExW, DefWindowProcW, DispatchMessageW, FindWindowW,
    GetMessageW, GetWindowTextW, LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassExW,
    SendMessageW, SetCursor, SetForegroundWindow, SetTimer, SetWindowTextW, ShowWindow,
    TranslateMessage, ES_AUTOHSCROLL, HCURSOR, HICON, HTCLIENT, IDC_HAND, MSG, SW_RESTORE,
    SW_SHOW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CTLCOLOREDIT, WM_DESTROY, WM_ERASEBKGND,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_SETFONT, WM_SETCURSOR, WM_TIMER, WNDCLASSEXW,
    WNDCLASS_STYLES, WS_BORDER, WS_CAPTION, WS_CHILD, WS_MINIMIZEBOX, WS_OVERLAPPED,
    WS_SYSMENU, WS_VISIBLE,
};

use kiri::animator::{AnimationClip, Animator};
use kiri::cat_fsm::CatFsm;
use kiri::config::{sync_startup_registry, ActionMode, AppConfig, TriggerPreset};
use kiri::hygiene::SingleInstanceGuard;
use kiri::logger;
use kiri::overlay::WM_APP_RELOAD_CONFIG;
use kiri::sprite::{list_custom_skins, SpriteBank, SpritePalette};
use kiri::tray::{open_config_folder, open_skins_folder};

const SETTINGS_CLASS_NAME: PCWSTR = w!("KiriSettingsAppClass");
const CLIENT_W: i32 = 720;
const CLIENT_H: i32 = 560;
const PREVIEW_TIMER_ID: usize = 101;
const DWMWA_USE_IMMERSIVE_DARK_MODE: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(20);

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(((b as u32) << 16) | ((g as u32) << 8) | (r as u32))
}

const COL_BG: COLORREF = rgb(20, 20, 28);
const COL_CARD: COLORREF = rgb(29, 29, 41);
const COL_BORDER: COLORREF = rgb(52, 52, 72);
const COL_BTN: COLORREF = rgb(38, 38, 54);
const COL_BTN_HOVER: COLORREF = rgb(52, 52, 72);
const COL_ACTIVE_BG: COLORREF = rgb(63, 49, 108);
const COL_ACTIVE_EDGE: COLORREF = rgb(157, 124, 244);
const COL_ACCENT: COLORREF = rgb(124, 92, 230);
const COL_ACCENT_HOVER: COLORREF = rgb(142, 112, 246);
const COL_GREEN: COLORREF = rgb(52, 138, 92);
const COL_DANGER: COLORREF = rgb(104, 42, 54);
const COL_TEXT: COLORREF = rgb(244, 242, 250);
const COL_MUTED: COLORREF = rgb(150, 146, 176);
const COL_INPUT_BG: COLORREF = rgb(24, 24, 34);

#[derive(Debug, Clone)]
enum SettingsAction {
    SetPalette(SpritePalette),
    CycleSkin,
    OpenSkinsFolder,
    SetScale(u32),
    ToggleHomeBase,
    ToggleDragDrop,
    TogglePetting,
    ToggleSound,
    ToggleStartWithWindows,
    ToggleDebugLogging,
    SetActionMode(ActionMode),
    SetPreset(TriggerPreset),
    RemoveRule(usize),
    AddRule,
    SummonCat,
    DropFish,
    StartLaser,
    ToggleFocus,
    TogglePause,
    LaunchOrQuitPatrol,
    OpenConfigFolder,
}

#[derive(Debug, Clone)]
struct UiButton {
    rect: RECT,
    label: String,
    action: SettingsAction,
    active: bool,
    primary: bool,
    danger: bool,
    success: bool,
    swatch: Option<COLORREF>,
}

struct AppState {
    hwnd: HWND,
    edit_hwnd: HWND,
    edit_brush: HBRUSH,
    config: AppConfig,
    preview_bank: SpriteBank,
    preview_anim: Animator,
    buttons: Vec<UiButton>,
    hover_idx: Option<usize>,
    kiri_running: bool,
}

thread_local! {
    static APP: RefCell<Option<AppState>> = const { RefCell::new(None) };
}

fn rect_wh(left: i32, top: i32, w: i32, h: i32) -> RECT {
    RECT {
        left,
        top,
        right: left + w,
        bottom: top + h,
    }
}

fn pt_in_rect(r: RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

fn find_kiri_overlay() -> Option<HWND> {
    unsafe {
        FindWindowW(w!("KiriCatOverlayWindowClass"), PCWSTR::null())
            .ok()
            .filter(|h| !h.0.is_null())
    }
}

fn notify_kiri(code: usize) {
    if let Some(hwnd) = find_kiri_overlay() {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_APP_RELOAD_CONFIG, WPARAM(code), LPARAM(0));
        }
    }
}

fn launch_kiri_exe() {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let target = dir.join("kiri.exe");
            if target.exists() {
                let _ = Command::new(target).spawn();
                return;
            }
        }
    }
    let _ = Command::new("kiri.exe").spawn();
}

fn build_buttons(cfg: &AppConfig, kiri_running: bool) -> Vec<UiButton> {
    let mut b = Vec::new();
    let palette = SpritePalette::from_name(&cfg.companion.palette);
    let preset = cfg.active_preset();

    // Left Column (x = 18..248)
    let lx = 26;
    let palettes = [
        (SpritePalette::Void, "Void", rgb(43, 36, 54)),
        (SpritePalette::Tabby, "Tabby", rgb(255, 166, 77)),
        (SpritePalette::Tuxedo, "Tuxedo", rgb(70, 77, 97)),
        (SpritePalette::Calico, "Calico", rgb(255, 246, 232)),
        (SpritePalette::Sakura, "Sakura", rgb(255, 158, 196)),
    ];
    for (i, (pal, name, sw)) in palettes.iter().enumerate() {
        let col = i % 2;
        let row = i / 2;
        let w = if i == 4 { 214 } else { 104 };
        b.push(UiButton {
            rect: rect_wh(lx + (col as i32) * 110, 212 + (row as i32) * 32, w, 26),
            label: (*name).to_string(),
            action: SettingsAction::SetPalette(*pal),
            active: palette == *pal,
            primary: false,
            danger: false,
            success: false,
            swatch: Some(*sw),
        });
    }

    // Skin row
    let skin_count = list_custom_skins().len();
    let skin_text = if cfg.companion.active_skin.eq_ignore_ascii_case("default") {
        if skin_count > 0 {
            format!("Skin: Default ({skin_count})")
        } else {
            "Skin: Default Kitty".to_string()
        }
    } else {
        format!("Skin: {}", cfg.companion.active_skin)
    };
    b.push(UiButton {
        rect: rect_wh(lx, 314, 134, 26),
        label: skin_text,
        action: SettingsAction::CycleSkin,
        active: !cfg.companion.active_skin.eq_ignore_ascii_case("default"),
        primary: false,
        danger: false,
        success: false,
        swatch: None,
    });
    b.push(UiButton {
        rect: rect_wh(lx + 140, 314, 74, 26),
        label: "Skins Dir".to_string(),
        action: SettingsAction::OpenSkinsFolder,
        active: false,
        primary: false,
        danger: false,
        success: false,
        swatch: None,
    });

    // Cat Size (2x, 3x, 4x, 5x)
    let sizes = [
        (2u32, "Small 2x"),
        (3u32, "Med 3x"),
        (4u32, "Large 4x"),
        (5u32, "XL 5x"),
    ];
    for (i, (sc, lbl)) in sizes.iter().enumerate() {
        let col = i % 2;
        let row = i / 2;
        b.push(UiButton {
            rect: rect_wh(lx + (col as i32) * 110, 372 + (row as i32) * 32, 104, 26),
            label: (*lbl).to_string(),
            action: SettingsAction::SetScale(*sc),
            active: cfg.companion.scale.clamp(2, 5) == *sc,
            primary: false,
            danger: false,
            success: false,
            swatch: None,
        });
    }

    // Patrol status / launch button in bottom-left card
    b.push(UiButton {
        rect: rect_wh(lx, 494, 214, 34),
        label: if kiri_running {
            "Kiri Running (Quit)".to_string()
        } else {
            "Launch Kiri Desktop Cat".to_string()
        },
        action: SettingsAction::LaunchOrQuitPatrol,
        active: false,
        primary: !kiri_running,
        danger: kiri_running,
        success: false,
        swatch: None,
    });

    // Right Column (x = 278..686)
    let rx = 278;

    // Behavior Toggles (3x2 grid)
    let toggles = [
        ("Taskbar Home Base", SettingsAction::ToggleHomeBase, cfg.companion.taskbar_home_base),
        ("Allow Drag & Drop", SettingsAction::ToggleDragDrop, cfg.companion.allow_drag_drop),
        ("Allow Petting", SettingsAction::TogglePetting, cfg.companion.allow_petting),
        ("Sound Effects", SettingsAction::ToggleSound, cfg.sound_enabled),
        ("Start w/ Windows", SettingsAction::ToggleStartWithWindows, cfg.start_with_windows),
        ("Debug Logging", SettingsAction::ToggleDebugLogging, cfg.companion.debug_logging),
    ];
    for (i, (lbl, act, active)) in toggles.into_iter().enumerate() {
        let col = i % 3;
        let row = i / 3;
        b.push(UiButton {
            rect: rect_wh(rx + (col as i32) * 136, 48 + (row as i32) * 32, 130, 26),
            label: lbl.to_string(),
            action: act,
            active,
            primary: false,
            danger: false,
            success: false,
            swatch: None,
        });
    }

    // Guardian Action Mode & Sensitivity
    b.push(UiButton {
        rect: rect_wh(rx, 146, 130, 28),
        label: "Swat Tab (Close)".to_string(),
        action: SettingsAction::SetActionMode(ActionMode::Swat),
        active: cfg.action_mode == ActionMode::Swat,
        primary: false,
        danger: false,
        success: false,
        swatch: None,
    });
    b.push(UiButton {
        rect: rect_wh(rx + 136, 146, 130, 28),
        label: "Nudge Only".to_string(),
        action: SettingsAction::SetActionMode(ActionMode::NudgeOnly),
        active: cfg.action_mode == ActionMode::NudgeOnly,
        primary: false,
        danger: false,
        success: false,
        swatch: None,
    });

    b.push(UiButton {
        rect: rect_wh(rx, 182, 86, 26),
        label: "Strict (3)".to_string(),
        action: SettingsAction::SetPreset(TriggerPreset::Strict),
        active: preset == Some(TriggerPreset::Strict),
        primary: false,
        danger: false,
        success: false,
        swatch: None,
    });
    b.push(UiButton {
        rect: rect_wh(rx + 92, 182, 88, 26),
        label: "Normal (5)".to_string(),
        action: SettingsAction::SetPreset(TriggerPreset::Normal),
        active: preset == Some(TriggerPreset::Normal),
        primary: false,
        danger: false,
        success: false,
        swatch: None,
    });
    b.push(UiButton {
        rect: rect_wh(rx + 186, 182, 80, 26),
        label: "Chill (10)".to_string(),
        action: SettingsAction::SetPreset(TriggerPreset::Chill),
        active: preset == Some(TriggerPreset::Chill),
        primary: false,
        danger: false,
        success: false,
        swatch: None,
    });

    // Blocked URL Rule chips (up to 6 visible chips)
    for (idx, rule) in cfg.detector.target_rules.iter().take(6).enumerate() {
        let col = idx % 2;
        let row = idx / 2;
        let short = if rule.len() > 22 {
            format!("{}... x", &rule[..19])
        } else {
            format!("{rule}  ×")
        };
        b.push(UiButton {
            rect: rect_wh(rx + (col as i32) * 204, 248 + (row as i32) * 30, 198, 24),
            label: short,
            action: SettingsAction::RemoveRule(idx),
            active: false,
            primary: false,
            danger: false,
            success: false,
            swatch: None,
        });
    }

    // Add Rule button right beside EDIT input box (EDIT at rx..rx+308, y=344, h=26)
    b.push(UiButton {
        rect: rect_wh(rx + 314, 344, 88, 26),
        label: "Add Rule".to_string(),
        action: SettingsAction::AddRule,
        active: false,
        primary: true,
        danger: false,
        success: false,
        swatch: None,
    });

    // Live Companion Actions (y = 414 & 450)
    b.push(UiButton {
        rect: rect_wh(rx, 414, 130, 30),
        label: "Summon Cat".to_string(),
        action: SettingsAction::SummonCat,
        active: false,
        primary: true,
        danger: false,
        success: false,
        swatch: None,
    });
    b.push(UiButton {
        rect: rect_wh(rx + 136, 414, 130, 30),
        label: "Drop Fish Treat".to_string(),
        action: SettingsAction::DropFish,
        active: false,
        primary: false,
        danger: false,
        success: false,
        swatch: None,
    });
    b.push(UiButton {
        rect: rect_wh(rx + 272, 414, 130, 30),
        label: "Laser Mode (30s)".to_string(),
        action: SettingsAction::StartLaser,
        active: false,
        primary: false,
        danger: false,
        success: false,
        swatch: None,
    });

    b.push(UiButton {
        rect: rect_wh(rx, 452, 130, 28),
        label: "Toggle Focus 25m".to_string(),
        action: SettingsAction::ToggleFocus,
        active: false,
        primary: false,
        danger: false,
        success: false,
        swatch: None,
    });
    b.push(UiButton {
        rect: rect_wh(rx + 136, 452, 130, 28),
        label: "Pause / Resume".to_string(),
        action: SettingsAction::TogglePause,
        active: false,
        primary: false,
        danger: false,
        success: false,
        swatch: None,
    });
    b.push(UiButton {
        rect: rect_wh(rx + 272, 452, 130, 28),
        label: "Config & Logs Dir".to_string(),
        action: SettingsAction::OpenConfigFolder,
        active: false,
        primary: false,
        danger: false,
        success: false,
        swatch: None,
    });

    b
}

fn rebuild_ui(state: &mut AppState) {
    state.kiri_running = find_kiri_overlay().is_some();
    state.buttons = build_buttons(&state.config, state.kiri_running);
}

fn reload_preview(state: &mut AppState) {
    let pal = SpritePalette::from_name(&state.config.companion.palette);
    state.preview_bank = SpriteBank::load(3, pal, &state.config.companion.active_skin);
}

fn main() {
    let _single = match SingleInstanceGuard::acquire_named("Global\\KiriSettingsSingleInstance") {
        Some(g) => g,
        None => {
            if let Ok(existing) = unsafe { FindWindowW(SETTINGS_CLASS_NAME, PCWSTR::null()) } {
                if !existing.0.is_null() {
                    unsafe {
                        let _ = ShowWindow(existing, SW_RESTORE);
                        let _ = SetForegroundWindow(existing);
                    }
                }
            }
            return;
        }
    };

    let config = AppConfig::load_or_create();
    logger::set_debug_enabled(config.companion.debug_logging);
    let pal = SpritePalette::from_name(&config.companion.palette);
    let preview_bank = SpriteBank::load(3, pal, &config.companion.active_skin);
    let mut preview_anim = Animator::new(3.0);
    preview_anim.play(AnimationClip::Walk);
    let kiri_running = find_kiri_overlay().is_some();
    let buttons = build_buttons(&config, kiri_running);

    unsafe {
        let Ok(instance) = GetModuleHandleW(None) else {
            return;
        };

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: WNDCLASS_STYLES(0),
            lpfnWndProc: Some(settings_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance.into(),
            hIcon: HICON(null_mut()),
            hCursor: HCURSOR(null_mut()),
            hbrBackground: HBRUSH(null_mut()),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: SETTINGS_CLASS_NAME,
            hIconSm: HICON(null_mut()),
        };
        let _ = RegisterClassExW(&wc);

        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let ex_style = WINDOW_EX_STYLE(0);
        let mut win_rect = RECT {
            left: 0,
            top: 0,
            right: CLIENT_W,
            bottom: CLIENT_H,
        };
        let _ = AdjustWindowRectEx(&mut win_rect, style, false, ex_style);
        let win_w = win_rect.right - win_rect.left;
        let win_h = win_rect.bottom - win_rect.top;

        let work = CatFsm::query_primary_work_area();
        let x = work.left + ((work.right - work.left - win_w) / 2);
        let y = work.top + ((work.bottom - work.top - win_h) / 2);

        let Ok(hwnd) = CreateWindowExW(
            ex_style,
            SETTINGS_CLASS_NAME,
            w!("Kiri Studio — Customize & Guardian Controls"),
            style,
            x,
            y,
            win_w,
            win_h,
            None,
            None,
            Some(instance.into()),
            None,
        ) else {
            return;
        };

        let dark: u32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const u32 as *const std::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );

        let edit_hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("EDIT"),
            w!(""),
            WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            278,
            344,
            308,
            26,
            Some(hwnd),
            None,
            Some(instance.into()),
            None,
        )
        .unwrap_or(HWND(null_mut()));

        let ui_font = CreateFontW(
            14,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            FONT_CHARSET(1),
            FONT_OUTPUT_PRECISION(0),
            FONT_CLIP_PRECISION(0),
            FONT_QUALITY(5),
            0,
            w!("Segoe UI"),
        );
        if !edit_hwnd.0.is_null() {
            let _ = SendMessageW(edit_hwnd, WM_SETFONT, Some(WPARAM(ui_font.0 as usize)), Some(LPARAM(1)));
        }

        let edit_brush = CreateSolidBrush(COL_INPUT_BG);
        APP.with(|cell| {
            *cell.borrow_mut() = Some(AppState {
                hwnd,
                edit_hwnd,
                edit_brush,
                config,
                preview_bank,
                preview_anim,
                buttons,
                hover_idx: None,
                kiri_running,
            });
        });

        let _ = ShowWindow(hwnd, SW_SHOW);
        SetTimer(Some(hwnd), PREVIEW_TIMER_ID, 33, None);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = DeleteObject(ui_font.into());
        let _ = DeleteObject(edit_brush.into());
    }
}

unsafe fn draw_txt(
    hdc: HDC,
    text: &str,
    mut r: RECT,
    fmt: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
) {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    if !wide.is_empty() {
        let _ = DrawTextW(hdc, &mut wide, &mut r, fmt);
    }
}

unsafe fn draw_card(hdc: HDC, r: RECT) {
    let brush = CreateSolidBrush(COL_CARD);
    let pen = CreatePen(PS_SOLID, 1, COL_BORDER);
    let ob = SelectObject(hdc, brush.into());
    let op = SelectObject(hdc, pen.into());
    let _ = RoundRect(hdc, r.left, r.top, r.right, r.bottom, 10, 10);
    SelectObject(hdc, ob);
    SelectObject(hdc, op);
    let _ = DeleteObject(brush.into());
    let _ = DeleteObject(pen.into());
}

unsafe fn paint_settings(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    if hdc.is_invalid() {
        return;
    }

    let mem = CreateCompatibleDC(Some(hdc));
    let bmp = CreateCompatibleBitmap(hdc, CLIENT_W, CLIENT_H);
    let old_bmp = SelectObject(mem, bmp.into());

    let bg_brush = CreateSolidBrush(COL_BG);
    let _ = FillRect(mem, &rect_wh(0, 0, CLIENT_W, CLIENT_H), bg_brush);
    let _ = DeleteObject(bg_brush.into());

    // Left Card (Preview, Palettes, Skin, Size) & Right Card (Behavior, Rules, Actions)
    draw_card(mem, rect_wh(16, 14, 234, 530));
    draw_card(mem, rect_wh(264, 14, 440, 480));
    draw_card(mem, rect_wh(264, 502, 440, 42));

    let f_title: HFONT = CreateFontW(
        16,
        0,
        0,
        0,
        700,
        0,
        0,
        0,
        FONT_CHARSET(1),
        FONT_OUTPUT_PRECISION(0),
        FONT_CLIP_PRECISION(0),
        FONT_QUALITY(5),
        0,
        w!("Segoe UI"),
    );
    let f_label: HFONT = CreateFontW(
        11,
        0,
        0,
        0,
        700,
        0,
        0,
        0,
        FONT_CHARSET(1),
        FONT_OUTPUT_PRECISION(0),
        FONT_CLIP_PRECISION(0),
        FONT_QUALITY(5),
        0,
        w!("Segoe UI"),
    );
    let f_body: HFONT = CreateFontW(
        13,
        0,
        0,
        0,
        400,
        0,
        0,
        0,
        FONT_CHARSET(1),
        FONT_OUTPUT_PRECISION(0),
        FONT_CLIP_PRECISION(0),
        FONT_QUALITY(5),
        0,
        w!("Segoe UI"),
    );
    let f_bold: HFONT = CreateFontW(
        13,
        0,
        0,
        0,
        600,
        0,
        0,
        0,
        FONT_CHARSET(1),
        FONT_OUTPUT_PRECISION(0),
        FONT_CLIP_PRECISION(0),
        FONT_QUALITY(5),
        0,
        w!("Segoe UI"),
    );
    let _ = SetBkMode(mem, TRANSPARENT);
    let old_font = SelectObject(mem, f_title.into());

    APP.with(|cell| {
        let borrow = cell.borrow();
        let Some(state) = borrow.as_ref() else {
            return;
        };

        // Preview Stage Box
        let stage = rect_wh(26, 26, 214, 144);
        let stage_b = CreateSolidBrush(COL_INPUT_BG);
        let stage_p = CreatePen(PS_SOLID, 1, COL_BORDER);
        let ob = SelectObject(mem, stage_b.into());
        let op = SelectObject(mem, stage_p.into());
        let _ = RoundRect(mem, stage.left, stage.top, stage.right, stage.bottom, 8, 8);
        SelectObject(mem, ob);
        SelectObject(mem, op);
        let _ = DeleteObject(stage_b.into());
        let _ = DeleteObject(stage_p.into());

        // Composite & blit live animated 96x96 preview sprite onto stage
        let pw = state.preview_bank.width();
        let ph = state.preview_bank.height();
        let src_bgra = state
            .preview_bank
            .get_frame(state.preview_anim.frame_index, state.preview_anim.facing);
        let mut opaque_preview = vec![0u8; (pw * ph * 4) as usize];
        for (dst, px) in opaque_preview.chunks_exact_mut(4).zip(src_bgra.chunks_exact(4)) {
            let a = px[3] as u32;
            let inv = 255 - a;
            dst[0] = (px[0] as u32 + (34 * inv) / 255).min(255) as u8;
            dst[1] = (px[1] as u32 + (24 * inv) / 255).min(255) as u8;
            dst[2] = (px[2] as u32 + (24 * inv) / 255).min(255) as u8;
            dst[3] = 255;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: pw,
                biHeight: -ph,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        SetDIBitsToDevice(
            mem,
            85,
            42,
            pw as u32,
            ph as u32,
            0,
            0,
            0,
            ph as u32,
            opaque_preview.as_ptr() as *const std::ffi::c_void,
            &bmi,
            DIB_RGB_COLORS,
        );

        SelectObject(mem, f_body.into());
        SetTextColor(mem, COL_MUTED);
        let pal_name = SpritePalette::from_name(&state.config.companion.palette).display_name();
        draw_txt(
            mem,
            &format!("{pal_name} • {}x Scale", state.config.companion.scale.clamp(2, 5)),
            rect_wh(26, 146, 214, 20),
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );

        // Section headings
        SelectObject(mem, f_label.into());
        SetTextColor(mem, COL_MUTED);
        draw_txt(mem, "COLOR PALETTE & SKINS", rect_wh(26, 190, 210, 16), DT_LEFT | DT_SINGLELINE);
        draw_txt(mem, "CAT SIZE (LIVE RESIZE)", rect_wh(26, 352, 210, 16), DT_LEFT | DT_SINGLELINE);
        draw_txt(mem, "KIRI PATROL PROCESS", rect_wh(26, 474, 210, 16), DT_LEFT | DT_SINGLELINE);

        draw_txt(mem, "COMPANION BEHAVIOR", rect_wh(278, 28, 220, 16), DT_LEFT | DT_SINGLELINE);
        draw_txt(mem, "DOOMSCROLL GUARD & SENSITIVITY", rect_wh(278, 124, 300, 16), DT_LEFT | DT_SINGLELINE);
        draw_txt(
            mem,
            "BLOCKED URL PATTERNS (CLICK TO REMOVE)",
            rect_wh(278, 226, 360, 16),
            DT_LEFT | DT_SINGLELINE,
        );
        draw_txt(mem, "QUICK ACTIONS", rect_wh(278, 392, 220, 16), DT_LEFT | DT_SINGLELINE);

        // Footer telemetry bar
        SelectObject(mem, f_body.into());
        SetTextColor(mem, COL_TEXT);
        let cuts_today = state.config.stats.tabs_cut_today;
        let total_cuts = state.config.stats.total_tabs_cut;
        draw_txt(
            mem,
            &format!("Tabs cut today: {cuts_today} (~{}m saved)  •  Lifetime: {total_cuts}", cuts_today * 4),
            rect_wh(278, 510, 310, 26),
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );
        SetTextColor(mem, if state.kiri_running { rgb(110, 232, 160) } else { COL_MUTED });
        draw_txt(
            mem,
            if state.kiri_running { "● Active" } else { "○ Stopped" },
            rect_wh(590, 510, 100, 26),
            DT_RIGHT | DT_VCENTER | DT_SINGLELINE,
        );

        // Buttons
        for (idx, btn) in state.buttons.iter().enumerate() {
            let hovered = state.hover_idx == Some(idx);
            let fill = if btn.primary {
                if hovered { COL_ACCENT_HOVER } else { COL_ACCENT }
            } else if btn.danger {
                if hovered { rgb(135, 50, 65) } else { COL_DANGER }
            } else if btn.success {
                COL_GREEN
            } else if btn.active {
                COL_ACTIVE_BG
            } else if hovered {
                COL_BTN_HOVER
            } else {
                COL_BTN
            };
            let edge = if btn.active || btn.primary {
                COL_ACTIVE_EDGE
            } else {
                COL_BORDER
            };

            let bb = CreateSolidBrush(fill);
            let bp = CreatePen(PS_SOLID, 1, edge);
            let pob = SelectObject(mem, bb.into());
            let pop = SelectObject(mem, bp.into());
            let _ = RoundRect(mem, btn.rect.left, btn.rect.top, btn.rect.right, btn.rect.bottom, 7, 7);
            SelectObject(mem, pob);
            SelectObject(mem, pop);
            let _ = DeleteObject(bb.into());
            let _ = DeleteObject(bp.into());

            if let Some(sw) = btn.swatch {
                let sb = CreateSolidBrush(sw);
                let sp = CreatePen(PS_SOLID, 1, COL_TEXT);
                let pb = SelectObject(mem, sb.into());
                let pp = SelectObject(mem, sp.into());
                let cy = (btn.rect.top + btn.rect.bottom) / 2;
                let _ = Ellipse(mem, btn.rect.left + 8, cy - 5, btn.rect.left + 18, cy + 5);
                SelectObject(mem, pb);
                SelectObject(mem, pp);
                let _ = DeleteObject(sb.into());
                let _ = DeleteObject(sp.into());
            }

            SelectObject(mem, if btn.active || btn.primary { f_bold.into() } else { f_body.into() });
            SetTextColor(mem, COL_TEXT);
            let tr = if btn.swatch.is_some() {
                RECT {
                    left: btn.rect.left + 20,
                    top: btn.rect.top,
                    right: btn.rect.right - 2,
                    bottom: btn.rect.bottom,
                }
            } else {
                btn.rect
            };
            draw_txt(mem, &btn.label, tr, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        }
    });

    SelectObject(mem, old_font);
    let _ = DeleteObject(f_title.into());
    let _ = DeleteObject(f_label.into());
    let _ = DeleteObject(f_body.into());
    let _ = DeleteObject(f_bold.into());

    let _ = BitBlt(hdc, 0, 0, CLIENT_W, CLIENT_H, Some(mem), 0, 0, SRCCOPY);
    SelectObject(mem, old_bmp);
    let _ = DeleteObject(bmp.into());
    let _ = DeleteDC(mem);
    let _ = EndPaint(hwnd, &ps);
}

fn handle_action(state: &mut AppState, action: SettingsAction) {
    match action {
        SettingsAction::SetPalette(pal) => {
            state.config.companion.palette = pal.as_str().to_string();
            let _ = state.config.save();
            reload_preview(state);
            notify_kiri(0);
        }
        SettingsAction::CycleSkin => {
            let mut skins = vec!["default".to_string()];
            skins.extend(list_custom_skins());
            let pos = skins
                .iter()
                .position(|s| *s == state.config.companion.active_skin)
                .unwrap_or(0);
            state.config.companion.active_skin = skins[(pos + 1) % skins.len()].clone();
            let _ = state.config.save();
            reload_preview(state);
            notify_kiri(0);
        }
        SettingsAction::OpenSkinsFolder => open_skins_folder(state.hwnd),
        SettingsAction::SetScale(sc) => {
            state.config.companion.scale = sc.clamp(2, 5);
            let _ = state.config.save();
            notify_kiri(0);
        }
        SettingsAction::ToggleHomeBase => {
            state.config.companion.taskbar_home_base = !state.config.companion.taskbar_home_base;
            let _ = state.config.save();
            notify_kiri(0);
        }
        SettingsAction::ToggleDragDrop => {
            state.config.companion.allow_drag_drop = !state.config.companion.allow_drag_drop;
            let _ = state.config.save();
            notify_kiri(0);
        }
        SettingsAction::TogglePetting => {
            state.config.companion.allow_petting = !state.config.companion.allow_petting;
            let _ = state.config.save();
            notify_kiri(0);
        }
        SettingsAction::ToggleSound => {
            state.config.sound_enabled = !state.config.sound_enabled;
            let _ = state.config.save();
            notify_kiri(0);
        }
        SettingsAction::ToggleStartWithWindows => {
            let next = !state.config.start_with_windows;
            if sync_startup_registry(next).is_ok() {
                state.config.start_with_windows = next;
                let _ = state.config.save();
                notify_kiri(0);
            }
        }
        SettingsAction::ToggleDebugLogging => {
            state.config.companion.debug_logging = !state.config.companion.debug_logging;
            logger::set_debug_enabled(state.config.companion.debug_logging);
            let _ = state.config.save();
            notify_kiri(0);
        }
        SettingsAction::SetActionMode(mode) => {
            state.config.action_mode = mode;
            let _ = state.config.save();
            notify_kiri(0);
        }
        SettingsAction::SetPreset(preset) => {
            state.config.apply_preset(preset);
            let _ = state.config.save();
            notify_kiri(0);
        }
        SettingsAction::RemoveRule(idx) => {
            if idx < state.config.detector.target_rules.len() {
                state.config.detector.target_rules.remove(idx);
                let _ = state.config.save();
                notify_kiri(0);
            }
        }
        SettingsAction::AddRule => {
            if !state.edit_hwnd.0.is_null() {
                let mut buf = [0u16; 256];
                let n = unsafe { GetWindowTextW(state.edit_hwnd, &mut buf) };
                if n > 0 {
                    let raw = String::from_utf16_lossy(&buf[..n as usize]).trim().to_string();
                    if !raw.is_empty() && !state.config.detector.target_rules.contains(&raw) {
                        state.config.detector.target_rules.push(raw);
                        let _ = state.config.save();
                        notify_kiri(0);
                    }
                    unsafe {
                        let _ = SetWindowTextW(state.edit_hwnd, w!(""));
                    }
                }
            }
        }
        SettingsAction::SummonCat => notify_kiri(1),
        SettingsAction::DropFish => notify_kiri(2),
        SettingsAction::StartLaser => notify_kiri(3),
        SettingsAction::ToggleFocus => notify_kiri(4),
        SettingsAction::TogglePause => notify_kiri(5),
        SettingsAction::LaunchOrQuitPatrol => {
            if find_kiri_overlay().is_some() {
                notify_kiri(6);
            } else {
                launch_kiri_exe();
            }
        }
        SettingsAction::OpenConfigFolder => open_config_folder(state.hwnd),
    }
    rebuild_ui(state);
}

unsafe extern "system" fn settings_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_CTLCOLOREDIT => {
            let hdc = HDC(wparam.0 as *mut _);
            SetTextColor(hdc, COL_TEXT);
            SetBkColor(hdc, COL_INPUT_BG);
            let hbrush = APP.with(|c| {
                c.borrow()
                    .as_ref()
                    .map(|s| s.edit_brush.0 as isize)
                    .unwrap_or(0)
            });
            LRESULT(hbrush)
        }
        WM_PAINT => {
            paint_settings(hwnd);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == PREVIEW_TIMER_ID => {
            APP.with(|cell| {
                if let Some(state) = cell.borrow_mut().as_mut() {
                    state.preview_anim.update(0.033);
                    let now_running = find_kiri_overlay().is_some();
                    if now_running != state.kiri_running {
                        rebuild_ui(state);
                    }
                }
            });
            let _ = InvalidateRect(Some(hwnd), Some(&rect_wh(16, 14, 234, 530)), false);
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let hit = (lparam.0 & 0xFFFF) as i16 as isize;
            if hit == HTCLIENT as isize {
                let over = APP.with(|c| c.borrow().as_ref().and_then(|s| s.hover_idx).is_some());
                if over {
                    if let Ok(hand) = LoadCursorW(None, IDC_HAND) {
                        let _ = SetCursor(Some(hand));
                        return LRESULT(1);
                    }
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let changed = APP.with(|cell| {
                if let Some(state) = cell.borrow_mut().as_mut() {
                    let next = state.buttons.iter().position(|b| pt_in_rect(b.rect, x, y));
                    if next != state.hover_idx {
                        state.hover_idx = next;
                        return true;
                    }
                }
                false
            });
            if changed {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let clicked = APP.with(|cell| {
                if let Some(state) = cell.borrow_mut().as_mut() {
                    if let Some(btn) = state.buttons.iter().find(|b| pt_in_rect(b.rect, x, y)).cloned()
                    {
                        handle_action(state, btn.action);
                        return true;
                    }
                }
                false
            });
            if clicked {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
