use std::cell::RefCell;
use std::ptr::null_mut;
use std::time::Instant;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
    CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, Ellipse, EndPaint, FillRect,
    InvalidateRect, RoundRect, SelectObject, SetBkMode, SetTextColor, DT_CENTER, DT_LEFT,
    DT_RIGHT, DT_SINGLELINE, DT_VCENTER, FONT_CHARSET, FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION,
    FONT_QUALITY, HBRUSH, HFONT, HPEN, PAINTSTRUCT, PS_SOLID, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, LoadCursorW, PostMessageW,
    RegisterClassExW, SetCursor, SetForegroundWindow, SetWindowPos, ShowWindow, HCURSOR, HICON,
    HTCLIENT, HWND_TOPMOST, IDC_HAND, SWP_NOACTIVATE, SW_HIDE, SW_SHOW, WA_INACTIVE, WM_ACTIVATE,
    WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_SETCURSOR, WNDCLASSEXW,
    WNDCLASS_STYLES, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::cat_fsm::CatFsm;
use crate::config::{ActionMode, AppConfig};
use crate::overlay::WM_APP_POPOVER_CMD;
use crate::sprite::{list_custom_skins, SpritePalette};

const POPOVER_CLASS_NAME: PCWSTR = w!("KiriQuickPopoverClass");
pub const POPOVER_WIDTH: i32 = 336;
pub const POPOVER_HEIGHT: i32 = 380;

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(((b as u32) << 16) | ((g as u32) << 8) | (r as u32))
}

const COL_BG: COLORREF = rgb(22, 22, 30);
const COL_BORDER: COLORREF = rgb(58, 56, 78);
const COL_SURFACE: COLORREF = rgb(33, 33, 45);
const COL_SURFACE_HOVER: COLORREF = rgb(45, 45, 62);
const COL_ACTIVE_FILL: COLORREF = rgb(62, 50, 102);
const COL_ACTIVE_BORDER: COLORREF = rgb(157, 124, 244);
const COL_ACCENT: COLORREF = rgb(124, 92, 230);
const COL_ACCENT_HOVER: COLORREF = rgb(142, 112, 244);
const COL_DANGER: COLORREF = rgb(95, 36, 48);
const COL_DANGER_HOVER: COLORREF = rgb(125, 46, 62);
const COL_TEXT: COLORREF = rgb(244, 242, 250);
const COL_MUTED: COLORREF = rgb(148, 144, 174);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PopoverCommand {
    SetPalette(SpritePalette),
    CycleSkin,
    OpenSkinsFolder,
    SetScale(u32),
    ToggleActionMode,
    ToggleFocus25m,
    ToggleSnooze,
    ToggleSound,
    ToggleHomeBase,
    StartLaserMode,
    DropFishTreat,
    SummonCat,
    Quit,
}

#[derive(Debug, Clone)]
pub struct PopoverSnapshot {
    pub palette: SpritePalette,
    pub active_skin: String,
    pub scale: u32,
    pub action_mode: ActionMode,
    pub focus_status: Option<String>,
    pub snooze_mins: Option<u64>,
    pub sound_enabled: bool,
    pub home_base: bool,
    pub tabs_cut_today: u32,
}

impl PopoverSnapshot {
    pub fn from_app(config: &AppConfig, snooze_mins: Option<u64>, focus_status: Option<String>) -> Self {
        Self {
            palette: SpritePalette::from_name(&config.companion.palette),
            active_skin: config.companion.active_skin.clone(),
            scale: config.companion.scale.clamp(2, 5),
            action_mode: config.action_mode,
            focus_status,
            snooze_mins,
            sound_enabled: config.sound_enabled,
            home_base: config.companion.taskbar_home_base,
            tabs_cut_today: config.stats.tabs_cut_today,
        }
    }
}

#[derive(Debug, Clone)]
struct PopoverBtn {
    rect: RECT,
    label: String,
    cmd: PopoverCommand,
    active: bool,
    swatch: Option<COLORREF>,
    primary: bool,
    danger: bool,
}

#[derive(Default)]
struct PopoverShared {
    notify_hwnd: isize,
    snapshot: Option<PopoverSnapshot>,
    buttons: Vec<PopoverBtn>,
    hover_idx: Option<usize>,
    pending_cmds: Vec<PopoverCommand>,
    is_visible: bool,
    last_deactivated_at: Option<Instant>,
}

thread_local! {
    static POPOVER_STATE: RefCell<PopoverShared> = RefCell::new(PopoverShared::default());
}

/// Native Win32 GDI dark-mode floating Quick Control Popover window.
/// Stays open while clicking palettes, sizes, and toggles; closes on Esc or outside click.
pub struct QuickPopover {
    pub hwnd: HWND,
}

impl QuickPopover {
    pub fn new(notify_hwnd: HWND) -> Self {
        let hwnd = create_popover_window();
        POPOVER_STATE.with(|st| {
            st.borrow_mut().notify_hwnd = notify_hwnd.0 as isize;
        });
        Self { hwnd }
    }

    pub fn is_visible(&self) -> bool {
        POPOVER_STATE.with(|st| st.borrow().is_visible)
    }

    /// Toggles the popover near the cursor / taskbar tray icon.
    /// Guards against the brief `WA_INACTIVE` close race when left-clicking the tray icon to dismiss.
    pub fn toggle_near_cursor(&self, snapshot: PopoverSnapshot) {
        let suppressed_by_recent_close = POPOVER_STATE.with(|st| {
            let s = st.borrow();
            if s.is_visible {
                return false;
            }
            s.last_deactivated_at
                .map(|t| t.elapsed().as_millis() < 220)
                .unwrap_or(false)
        });

        if self.is_visible() || suppressed_by_recent_close {
            self.hide();
        } else {
            let mut pt = POINT::default();
            let _ = unsafe { GetCursorPos(&mut pt) };
            self.show_at(pt.x, pt.y, snapshot);
        }
    }

    pub fn show_at(&self, anchor_x: i32, anchor_y: i32, snapshot: PopoverSnapshot) {
        if self.hwnd.0.is_null() {
            return;
        }
        let buttons = build_layout(&snapshot);
        POPOVER_STATE.with(|st| {
            let mut s = st.borrow_mut();
            s.snapshot = Some(snapshot);
            s.buttons = buttons;
            s.hover_idx = None;
            s.is_visible = true;
            s.last_deactivated_at = None;
        });

        let work = CatFsm::query_work_area_for_point(anchor_x, anchor_y);
        let x = (anchor_x - POPOVER_WIDTH / 2)
            .clamp(work.left + 8, (work.right - POPOVER_WIDTH - 8).max(work.left + 8));
        let y = (work.bottom - POPOVER_HEIGHT - 8).max(work.top + 8);

        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                POPOVER_WIDTH,
                POPOVER_HEIGHT,
                SWP_NOACTIVATE,
            );
            let _ = ShowWindow(self.hwnd, SW_SHOW);
            let _ = SetForegroundWindow(self.hwnd);
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub fn refresh(&self, snapshot: PopoverSnapshot) {
        let buttons = build_layout(&snapshot);
        let visible = POPOVER_STATE.with(|st| {
            let mut s = st.borrow_mut();
            s.snapshot = Some(snapshot);
            s.buttons = buttons;
            s.is_visible
        });
        if visible && !self.hwnd.0.is_null() {
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
    }

    pub fn hide(&self) {
        POPOVER_STATE.with(|st| {
            let mut s = st.borrow_mut();
            s.is_visible = false;
            s.hover_idx = None;
        });
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
    }

    pub fn drain_commands() -> Vec<PopoverCommand> {
        POPOVER_STATE.with(|st| std::mem::take(&mut st.borrow_mut().pending_cmds))
    }
}

impl Drop for QuickPopover {
    fn drop(&mut self) {
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

fn rect_wh(left: i32, top: i32, w: i32, h: i32) -> RECT {
    RECT {
        left,
        top,
        right: left + w,
        bottom: top + h,
    }
}

fn point_in_rect(r: RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

fn build_layout(snap: &PopoverSnapshot) -> Vec<PopoverBtn> {
    let mut btns = Vec::new();
    let pad = 14;

    // 1. Color Palettes row (5 swatch pills)
    let palettes = [
        (SpritePalette::Void, "Void", rgb(43, 36, 54)),
        (SpritePalette::Tabby, "Tabby", rgb(255, 166, 77)),
        (SpritePalette::Tuxedo, "Tuxedo", rgb(70, 77, 97)),
        (SpritePalette::Calico, "Calico", rgb(255, 246, 232)),
        (SpritePalette::Sakura, "Sakura", rgb(255, 158, 196)),
    ];
    let pal_w = 58;
    let pal_gap = 5;
    for (idx, (pal, label, swatch_col)) in palettes.iter().enumerate() {
        let x = pad + (idx as i32) * (pal_w + pal_gap);
        btns.push(PopoverBtn {
            rect: rect_wh(x, 66, pal_w, 28),
            label: (*label).to_string(),
            cmd: PopoverCommand::SetPalette(*pal),
            active: snap.palette == *pal,
            swatch: Some(*swatch_col),
            primary: false,
            danger: false,
        });
    }

    // Custom Skin row
    let skin_count = list_custom_skins().len();
    let skin_label = if snap.active_skin.eq_ignore_ascii_case("default") {
        if skin_count > 0 {
            format!("Skin: Default ({skin_count} custom)")
        } else {
            "Skin: Default Kitty".to_string()
        }
    } else {
        format!("Skin: {}", snap.active_skin)
    };
    btns.push(PopoverBtn {
        rect: rect_wh(pad, 100, 206, 24),
        label: skin_label,
        cmd: PopoverCommand::CycleSkin,
        active: !snap.active_skin.eq_ignore_ascii_case("default"),
        swatch: None,
        primary: false,
        danger: false,
    });
    btns.push(PopoverBtn {
        rect: rect_wh(pad + 212, 100, 96, 24),
        label: "Skins Folder".to_string(),
        cmd: PopoverCommand::OpenSkinsFolder,
        active: false,
        swatch: None,
        primary: false,
        danger: false,
    });

    // 2. Cat Size row (Small 2x, Med 3x, Large 4x, XL 5x)
    let sizes = [
        (2u32, "Small 2x"),
        (3u32, "Med 3x"),
        (4u32, "Large 4x"),
        (5u32, "XL 5x"),
    ];
    let size_w = 73;
    let size_gap = 5;
    for (idx, (sc, label)) in sizes.iter().enumerate() {
        let x = pad + (idx as i32) * (size_w + size_gap);
        btns.push(PopoverBtn {
            rect: rect_wh(x, 152, size_w, 28),
            label: (*label).to_string(),
            cmd: PopoverCommand::SetScale(*sc),
            active: snap.scale == *sc,
            swatch: None,
            primary: false,
            danger: false,
        });
    }

    // 3. Mode & Companion toggles
    let guard_label = if snap.action_mode == ActionMode::Swat {
        "Guard: Swat"
    } else {
        "Guard: Nudge"
    };
    let focus_label = match &snap.focus_status {
        Some(s) => s.replace("Focus Guard ", "Stop "),
        None => "Focus 25m".to_string(),
    };
    let pause_label = match snap.snooze_mins {
        Some(m) => format!("Paused ({m}m)"),
        None => "Pause 15m".to_string(),
    };

    btns.push(PopoverBtn {
        rect: rect_wh(pad, 210, 99, 28),
        label: guard_label.to_string(),
        cmd: PopoverCommand::ToggleActionMode,
        active: snap.action_mode == ActionMode::Swat,
        swatch: None,
        primary: false,
        danger: false,
    });
    btns.push(PopoverBtn {
        rect: rect_wh(pad + 105, 210, 99, 28),
        label: focus_label,
        cmd: PopoverCommand::ToggleFocus25m,
        active: snap.focus_status.is_some(),
        swatch: None,
        primary: false,
        danger: false,
    });
    btns.push(PopoverBtn {
        rect: rect_wh(pad + 210, 210, 98, 28),
        label: pause_label,
        cmd: PopoverCommand::ToggleSnooze,
        active: snap.snooze_mins.is_some(),
        swatch: None,
        primary: false,
        danger: false,
    });

    // Companion row 2
    btns.push(PopoverBtn {
        rect: rect_wh(pad, 244, 73, 28),
        label: if snap.sound_enabled { "Sound On" } else { "Muted" }.to_string(),
        cmd: PopoverCommand::ToggleSound,
        active: snap.sound_enabled,
        swatch: None,
        primary: false,
        danger: false,
    });
    btns.push(PopoverBtn {
        rect: rect_wh(pad + 78, 244, 73, 28),
        label: "Home Base".to_string(),
        cmd: PopoverCommand::ToggleHomeBase,
        active: snap.home_base,
        swatch: None,
        primary: false,
        danger: false,
    });
    btns.push(PopoverBtn {
        rect: rect_wh(pad + 156, 244, 73, 28),
        label: "Laser 30s".to_string(),
        cmd: PopoverCommand::StartLaserMode,
        active: false,
        swatch: None,
        primary: false,
        danger: false,
    });
    btns.push(PopoverBtn {
        rect: rect_wh(pad + 234, 244, 74, 28),
        label: "Fish Treat".to_string(),
        cmd: PopoverCommand::DropFishTreat,
        active: false,
        swatch: None,
        primary: false,
        danger: false,
    });

    // 4. Bottom Actions: Summon Cat & Quit
    btns.push(PopoverBtn {
        rect: rect_wh(pad, 300, 204, 38),
        label: "Summon Cat to Taskbar".to_string(),
        cmd: PopoverCommand::SummonCat,
        active: false,
        swatch: None,
        primary: true,
        danger: false,
    });
    btns.push(PopoverBtn {
        rect: rect_wh(pad + 212, 300, 96, 38),
        label: "Quit Kiri".to_string(),
        cmd: PopoverCommand::Quit,
        active: false,
        swatch: None,
        primary: false,
        danger: true,
    });

    btns
}

fn create_popover_window() -> HWND {
    unsafe {
        let Ok(instance) = GetModuleHandleW(None) else {
            return HWND(null_mut());
        };
        let wnd_class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: WNDCLASS_STYLES(0),
            lpfnWndProc: Some(popover_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance.into(),
            hIcon: HICON(null_mut()),
            hCursor: HCURSOR(null_mut()),
            hbrBackground: HBRUSH(null_mut()),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: POPOVER_CLASS_NAME,
            hIconSm: HICON(null_mut()),
        };
        let _ = RegisterClassExW(&wnd_class);

        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            POPOVER_CLASS_NAME,
            w!("Kiri Quick Controls"),
            WS_POPUP,
            0,
            0,
            POPOVER_WIDTH,
            POPOVER_HEIGHT,
            None,
            None,
            Some(instance.into()),
            None,
        )
        .unwrap_or(HWND(null_mut()))
    }
}

unsafe fn draw_text_utf16(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    text: &str,
    mut rect: RECT,
    flags: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
) {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    if wide.is_empty() {
        return;
    }
    let _ = DrawTextW(hdc, &mut wide, &mut rect, flags);
}

unsafe fn paint_popover(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    if hdc.is_invalid() {
        return;
    }

    let mem_dc = CreateCompatibleDC(Some(hdc));
    let mem_bmp = CreateCompatibleBitmap(hdc, POPOVER_WIDTH, POPOVER_HEIGHT);
    let old_bmp = SelectObject(mem_dc, mem_bmp.into());

    // Fill outer background + 1px border
    let bg_brush = CreateSolidBrush(COL_BG);
    let full = rect_wh(0, 0, POPOVER_WIDTH, POPOVER_HEIGHT);
    let _ = FillRect(mem_dc, &full, bg_brush);
    let _ = DeleteObject(bg_brush.into());

    let border_pen: HPEN = CreatePen(PS_SOLID, 1, COL_BORDER);
    let null_brush = CreateSolidBrush(COL_BG);
    let old_pen = SelectObject(mem_dc, border_pen.into());
    let old_brush = SelectObject(mem_dc, null_brush.into());
    let _ = RoundRect(mem_dc, 0, 0, POPOVER_WIDTH, POPOVER_HEIGHT, 10, 10);
    SelectObject(mem_dc, old_pen);
    SelectObject(mem_dc, old_brush);
    let _ = DeleteObject(border_pen.into());
    let _ = DeleteObject(null_brush.into());

    let title_font: HFONT = CreateFontW(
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
    let body_font: HFONT = CreateFontW(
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
    let bold_body_font: HFONT = CreateFontW(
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
    let label_font: HFONT = CreateFontW(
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

    let _ = SetBkMode(mem_dc, TRANSPARENT);
    let old_font = SelectObject(mem_dc, title_font.into());

    POPOVER_STATE.with(|st| {
        let s = st.borrow();
        let cuts_today = s.snapshot.as_ref().map(|x| x.tabs_cut_today).unwrap_or(0);
        let mins_saved = cuts_today * 4;

        // Header
        SelectObject(mem_dc, title_font.into());
        SetTextColor(mem_dc, COL_TEXT);
        draw_text_utf16(
            mem_dc,
            "Kiri Controls",
            rect_wh(14, 12, 140, 24),
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );

        SelectObject(mem_dc, body_font.into());
        SetTextColor(mem_dc, COL_MUTED);
        draw_text_utf16(
            mem_dc,
            &format!("Today: {cuts_today} cuts (~{mins_saved}m)"),
            rect_wh(154, 12, 168, 24),
            DT_RIGHT | DT_VCENTER | DT_SINGLELINE,
        );

        // Section Headers
        SelectObject(mem_dc, label_font.into());
        draw_text_utf16(
            mem_dc,
            "COLOR PALETTE & SKINS",
            rect_wh(14, 46, 200, 16),
            DT_LEFT | DT_SINGLELINE,
        );
        draw_text_utf16(
            mem_dc,
            "CAT SIZE (LIVE RESIZE)",
            rect_wh(14, 134, 200, 16),
            DT_LEFT | DT_SINGLELINE,
        );
        draw_text_utf16(
            mem_dc,
            "GUARDIAN & COMPANION",
            rect_wh(14, 192, 200, 16),
            DT_LEFT | DT_SINGLELINE,
        );

        // Divider above action buttons
        let div_brush = CreateSolidBrush(COL_BORDER);
        let _ = FillRect(mem_dc, &rect_wh(14, 286, POPOVER_WIDTH - 28, 1), div_brush);
        let _ = DeleteObject(div_brush.into());

        // Interactive Buttons
        for (idx, btn) in s.buttons.iter().enumerate() {
            let hovered = s.hover_idx == Some(idx);
            let fill_col = if btn.primary {
                if hovered { COL_ACCENT_HOVER } else { COL_ACCENT }
            } else if btn.danger {
                if hovered { COL_DANGER_HOVER } else { COL_DANGER }
            } else if btn.active {
                COL_ACTIVE_FILL
            } else if hovered {
                COL_SURFACE_HOVER
            } else {
                COL_SURFACE
            };

            let edge_col = if btn.active || btn.primary {
                COL_ACTIVE_BORDER
            } else {
                COL_BORDER
            };

            let b_brush = CreateSolidBrush(fill_col);
            let b_pen = CreatePen(PS_SOLID, 1, edge_col);
            let prev_b = SelectObject(mem_dc, b_brush.into());
            let prev_p = SelectObject(mem_dc, b_pen.into());
            let _ = RoundRect(
                mem_dc,
                btn.rect.left,
                btn.rect.top,
                btn.rect.right,
                btn.rect.bottom,
                8,
                8,
            );
            SelectObject(mem_dc, prev_b);
            SelectObject(mem_dc, prev_p);
            let _ = DeleteObject(b_brush.into());
            let _ = DeleteObject(b_pen.into());

            if let Some(swatch) = btn.swatch {
                let sw_brush = CreateSolidBrush(swatch);
                let sw_pen = CreatePen(PS_SOLID, 1, COL_TEXT);
                let pb = SelectObject(mem_dc, sw_brush.into());
                let pp = SelectObject(mem_dc, sw_pen.into());
                let cy = (btn.rect.top + btn.rect.bottom) / 2;
                let _ = Ellipse(mem_dc, btn.rect.left + 6, cy - 4, btn.rect.left + 14, cy + 4);
                SelectObject(mem_dc, pb);
                SelectObject(mem_dc, pp);
                let _ = DeleteObject(sw_brush.into());
                let _ = DeleteObject(sw_pen.into());
            }

            if btn.primary || btn.active {
                SelectObject(mem_dc, bold_body_font.into());
            } else {
                SelectObject(mem_dc, body_font.into());
            }
            SetTextColor(mem_dc, COL_TEXT);

            let text_rect = if btn.swatch.is_some() {
                RECT {
                    left: btn.rect.left + 16,
                    top: btn.rect.top,
                    right: btn.rect.right - 2,
                    bottom: btn.rect.bottom,
                }
            } else {
                btn.rect
            };
            draw_text_utf16(
                mem_dc,
                &btn.label,
                text_rect,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
        }

        // Footer hint
        SelectObject(mem_dc, label_font.into());
        SetTextColor(mem_dc, COL_MUTED);
        draw_text_utf16(
            mem_dc,
            "Click outside or Esc to close  •  Drag Kiri anytime",
            rect_wh(14, 352, POPOVER_WIDTH - 28, 18),
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
    });

    SelectObject(mem_dc, old_font);
    let _ = DeleteObject(title_font.into());
    let _ = DeleteObject(body_font.into());
    let _ = DeleteObject(bold_body_font.into());
    let _ = DeleteObject(label_font.into());

    let _ = BitBlt(hdc, 0, 0, POPOVER_WIDTH, POPOVER_HEIGHT, Some(mem_dc), 0, 0, SRCCOPY);
    SelectObject(mem_dc, old_bmp);
    let _ = DeleteObject(mem_bmp.into());
    let _ = DeleteDC(mem_dc);
    let _ = EndPaint(hwnd, &ps);
}

unsafe extern "system" fn popover_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint_popover(hwnd);
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let hit = (lparam.0 & 0xFFFF) as i16 as isize;
            if hit == HTCLIENT as isize {
                let over_btn = POPOVER_STATE.with(|st| st.borrow().hover_idx.is_some());
                if over_btn {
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
            let changed = POPOVER_STATE.with(|st| {
                let mut s = st.borrow_mut();
                let next = s.buttons.iter().position(|b| point_in_rect(b.rect, x, y));
                if next != s.hover_idx {
                    s.hover_idx = next;
                    true
                } else {
                    false
                }
            });
            if changed {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let notify_target = POPOVER_STATE.with(|st| {
                let mut s = st.borrow_mut();
                if let Some(btn) = s.buttons.iter().find(|b| point_in_rect(b.rect, x, y)).cloned() {
                    s.pending_cmds.push(btn.cmd);
                    s.notify_hwnd
                } else {
                    0
                }
            });
            if notify_target != 0 {
                let _ = PostMessageW(
                    Some(HWND(notify_target as *mut _)),
                    WM_APP_POPOVER_CMD,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 as u16 == VK_ESCAPE.0 {
                POPOVER_STATE.with(|st| {
                    let mut s = st.borrow_mut();
                    s.is_visible = false;
                    s.hover_idx = None;
                });
                let _ = ShowWindow(hwnd, SW_HIDE);
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_ACTIVATE => {
            let active_state = (wparam.0 & 0xFFFF) as u32;
            if active_state == WA_INACTIVE {
                POPOVER_STATE.with(|st| {
                    let mut s = st.borrow_mut();
                    if s.is_visible {
                        s.is_visible = false;
                        s.hover_idx = None;
                        s.last_deactivated_at = Some(Instant::now());
                    }
                });
                let _ = ShowWindow(hwnd, SW_HIDE);
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_popover_layout_non_overlapping_and_within_bounds() {
        let snap = PopoverSnapshot {
            palette: SpritePalette::Sakura,
            active_skin: "default".to_string(),
            scale: 3,
            action_mode: ActionMode::Swat,
            focus_status: None,
            snooze_mins: None,
            sound_enabled: true,
            home_base: true,
            tabs_cut_today: 4,
        };
        let btns = build_layout(&snap);
        assert!(btns.len() >= 15);
        for (i, b) in btns.iter().enumerate() {
            assert!(b.rect.left >= 0 && b.rect.right <= POPOVER_WIDTH);
            assert!(b.rect.top >= 0 && b.rect.bottom <= POPOVER_HEIGHT);
            for (j, other) in btns.iter().enumerate() {
                if i == j {
                    continue;
                }
                let overlaps = b.rect.left < other.rect.right
                    && b.rect.right > other.rect.left
                    && b.rect.top < other.rect.bottom
                    && b.rect.bottom > other.rect.top;
                assert!(!overlaps, "Buttons '{}' and '{}' overlap", b.label, other.label);
            }
        }
    }
}
