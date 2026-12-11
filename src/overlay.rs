use std::cell::{Cell, RefCell};
use std::ptr::null_mut;

use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, AC_SRC_ALPHA,
    AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP,
    HDC, HGDIOBJ, RGBQUAD,
};
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, ReleaseCapture, SetCapture, VK_LBUTTON};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetWindowLongPtrW, KillTimer,
    LoadCursorW, PostQuitMessage, RegisterClassExW, SetCursor, SetTimer, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, UpdateLayeredWindow, GWL_EXSTYLE, HCURSOR, HICON, HTCLIENT,
    HTTRANSPARENT, HWND_TOPMOST, IDC_HAND, MA_NOACTIVATE, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_SHOWNA, ULW_ALPHA, WM_APP,
    WM_CAPTURECHANGED, WM_DESTROY, WM_HOTKEY, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE,
    WM_MOUSEMOVE, WM_NCHITTEST, WM_RBUTTONUP, WM_SETCURSOR, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

const WINDOW_CLASS_NAME: &windows::core::PCWSTR = &w!("KiriCatOverlayWindowClass");
pub const WM_APP_WAKE: u32 = WM_APP + 1;
pub const WM_APP_TRAY: u32 = WM_APP + 2;
pub const WM_APP_POPOVER_CMD: u32 = WM_APP + 3;
pub const WM_APP_RELOAD_CONFIG: u32 = WM_APP + 10;
pub const FRAME_TIMER_ID: usize = 1;
pub const SNOOZE_TIMER_ID: usize = 2;
const ALPHA_HIT_THRESHOLD: u8 = 0;

/// Raw Win32 mouse event captured from the interactive cat overlay window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayMouseMsg {
    Move { screen_x: i32, screen_y: i32 },
    LeftDown { screen_x: i32, screen_y: i32 },
    LeftUp { screen_x: i32, screen_y: i32 },
    RightUp { screen_x: i32, screen_y: i32 },
    CaptureLost,
}

#[derive(Default)]
struct HitTestState {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    click_through: bool,
    alpha_mask: Vec<u8>,
}

impl HitTestState {
    fn hit_test(&self, screen_x: i32, screen_y: i32) -> isize {
        if self.click_through || self.width <= 0 || self.height <= 0 {
            return HTTRANSPARENT as isize;
        }
        let lx = screen_x - self.x;
        let ly = screen_y - self.y;
        if lx < 0 || ly < 0 || lx >= self.width || ly >= self.height {
            return HTTRANSPARENT as isize;
        }
        let idx = (ly as usize) * (self.width as usize) + (lx as usize);
        let alpha = self.alpha_mask.get(idx).copied().unwrap_or(0);
        if alpha > ALPHA_HIT_THRESHOLD {
            HTCLIENT as isize
        } else {
            HTTRANSPARENT as isize
        }
    }
}

thread_local! {
    static FRAME_TICK_PENDING: Cell<bool> = const { Cell::new(false) };
    static HOTKEY_PENDING: Cell<bool> = const { Cell::new(false) };
    static SNOOZE_EXPIRED_PENDING: Cell<bool> = const { Cell::new(false) };
    static HIT_TEST_STATE: RefCell<HitTestState> = RefCell::new(HitTestState::default());
    static MOUSE_EVENTS: RefCell<Vec<OverlayMouseMsg>> = const { RefCell::new(Vec::new()) };
    static RELOAD_COMMANDS: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

/// Win32 layered, topmost overlay window with pixel-perfect WM_NCHITTEST alpha hit-testing
/// and dynamic WS_EX_TRANSPARENT toggling.
pub struct CatOverlay {
    pub hwnd: HWND,
    mem_dc: HDC,
    dib_bitmap: HBITMAP,
    old_bitmap: HGDIOBJ,
    pixel_buffer: *mut u8,
    pub width: i32,
    pub height: i32,
    pub is_visible: bool,
    pub timer_active: bool,
    pub timer_interval_ms: u32,
    high_res_active: bool,
    pub click_through: bool,
}

impl CatOverlay {
    /// Creates a tiny borderless layered window sized to the scaled sprite.
    pub fn new(width: i32, height: i32) -> Result<Self, windows::core::Error> {
        unsafe {
            let instance = GetModuleHandleW(None)?;

            let wnd_class = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: windows::Win32::UI::WindowsAndMessaging::WNDCLASS_STYLES(0),
                lpfnWndProc: Some(overlay_wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: instance.into(),
                hIcon: HICON(null_mut()),
                hCursor: HCURSOR(null_mut()),
                hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(null_mut()),
                lpszMenuName: windows::core::PCWSTR::null(),
                lpszClassName: *WINDOW_CLASS_NAME,
                hIconSm: HICON(null_mut()),
            };

            let _ = RegisterClassExW(&wnd_class);

            // Start interactive (without WS_EX_TRANSPARENT or WS_EX_NOACTIVATE);
            // WM_NCHITTEST passes transparent pixels through and WM_MOUSEACTIVATE returns MA_NOACTIVATE.
            let ex_style = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW;

            let hwnd = CreateWindowExW(
                ex_style,
                *WINDOW_CLASS_NAME,
                w!("Kiri Cat"),
                WS_POPUP,
                -1000,
                -1000,
                width,
                height,
                None,
                None,
                Some(instance.into()),
                None,
            )?;

            let mem_dc = CreateCompatibleDC(None);
            let (dib_bitmap, pixel_buffer) = create_dib_section(mem_dc, width, height);
            let old_bitmap = SelectObject(mem_dc, dib_bitmap.into());

            HIT_TEST_STATE.with(|st| {
                let mut s = st.borrow_mut();
                s.width = width;
                s.height = height;
                s.click_through = false;
                s.alpha_mask.resize((width * height) as usize, 0);
            });

            Ok(Self {
                hwnd,
                mem_dc,
                dib_bitmap,
                old_bitmap,
                pixel_buffer,
                width,
                height,
                is_visible: false,
                timer_active: false,
                timer_interval_ms: 0,
                high_res_active: false,
                click_through: false,
            })
        }
    }

    /// Enables or disables WS_EX_TRANSPARENT dynamically (true during SwatSequence).
    pub fn set_click_through(&mut self, transparent: bool) {
        if self.click_through == transparent {
            return;
        }
        self.click_through = transparent;
        HIT_TEST_STATE.with(|st| st.borrow_mut().click_through = transparent);

        unsafe {
            let ex_style = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE);
            let new_style = if transparent {
                ex_style | (WS_EX_TRANSPARENT.0 as isize)
            } else {
                ex_style & !(WS_EX_TRANSPARENT.0 as isize)
            };
            SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, new_style);
            let _ = SetWindowPos(
                self.hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }

    /// Blits a premultiplied BGRA frame to the layered window at signed screen coordinates,
    /// updating the alpha hit-test map in lockstep.
    pub fn update_frame(&mut self, screen_x: i32, screen_y: i32, bgra_pixels: &[u8]) {
        unsafe {
            let pixel_count = (self.width * self.height) as usize;
            let buffer_len = pixel_count * 4;
            if bgra_pixels.len() >= buffer_len && !self.pixel_buffer.is_null() {
                std::ptr::copy_nonoverlapping(bgra_pixels.as_ptr(), self.pixel_buffer, buffer_len);

                HIT_TEST_STATE.with(|st| {
                    let mut s = st.borrow_mut();
                    s.x = screen_x;
                    s.y = screen_y;
                    s.width = self.width;
                    s.height = self.height;
                    if s.alpha_mask.len() != pixel_count {
                        s.alpha_mask.resize(pixel_count, 0);
                    }
                    for i in 0..pixel_count {
                        s.alpha_mask[i] = bgra_pixels[i * 4 + 3];
                    }
                });

                let pt_dst = POINT {
                    x: screen_x,
                    y: screen_y,
                };
                let size_dst = SIZE {
                    cx: self.width,
                    cy: self.height,
                };
                let pt_src = POINT { x: 0, y: 0 };

                let blend = BLENDFUNCTION {
                    BlendOp: AC_SRC_OVER as u8,
                    BlendFlags: 0,
                    SourceConstantAlpha: 255,
                    AlphaFormat: AC_SRC_ALPHA as u8,
                };

                let _ = UpdateLayeredWindow(
                    self.hwnd,
                    None,
                    Some(&pt_dst),
                    Some(&size_dst),
                    Some(self.mem_dc),
                    Some(&pt_src),
                    COLORREF(0),
                    Some(&blend),
                    ULW_ALPHA,
                );
            }
        }
    }

    /// Shows the overlay window without stealing focus and asserts topmost z-order.
    pub fn show(&mut self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOWNA);
            self.is_visible = true;
            self.reassert_topmost();
        }
    }

    /// Re-asserts `HWND_TOPMOST` so clicking the Windows taskbar never buries Kiri underneath it.
    pub fn reassert_topmost(&self) {
        if self.hwnd.0.is_null() {
            return;
        }
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }

    /// Hides the overlay window (returns to 0.0% idle CPU).
    pub fn hide(&mut self) {
        self.stop_frame_timer();
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
            self.is_visible = false;
        }
    }

    /// Temporarily hides the overlay window (e.g. during fullscreen games/videos) while
    /// preserving a low-frequency timer so Kiri restores cleanly when fullscreen exits.
    pub fn hide_preserving_timer(&mut self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
            self.is_visible = false;
        }
    }

    /// Starts or adjusts the frame timer cadence (e.g. 16ms=60FPS, 500ms=2FPS idle, 1000ms=1FPS nap).
    pub fn set_frame_interval_ms(&mut self, interval_ms: u32) {
        let interval_ms = interval_ms.max(16);
        if self.timer_active && self.timer_interval_ms == interval_ms {
            return;
        }
        let want_high_res = interval_ms <= 33;
        unsafe {
            if self.timer_active {
                let _ = KillTimer(Some(self.hwnd), FRAME_TIMER_ID);
            }
            if want_high_res && !self.high_res_active {
                timeBeginPeriod(1);
                self.high_res_active = true;
            } else if !want_high_res && self.high_res_active {
                timeEndPeriod(1);
                self.high_res_active = false;
            }
            SetTimer(Some(self.hwnd), FRAME_TIMER_ID, interval_ms, None);
        }
        self.timer_active = true;
        self.timer_interval_ms = interval_ms;
    }

    pub fn start_frame_timer(&mut self) {
        self.set_frame_interval_ms(16);
    }

    /// Stops the active frame timer cleanly so idle CPU returns to 0.0%.
    pub fn stop_frame_timer(&mut self) {
        if !self.timer_active {
            return;
        }
        unsafe {
            let _ = KillTimer(Some(self.hwnd), FRAME_TIMER_ID);
            if self.high_res_active {
                timeEndPeriod(1);
                self.high_res_active = false;
            }
        }
        self.timer_active = false;
        self.timer_interval_ms = 0;
        FRAME_TICK_PENDING.with(|f| f.set(false));
    }

    pub fn take_frame_tick() -> bool {
        FRAME_TICK_PENDING.with(|f| f.replace(false))
    }

    pub fn take_hotkey_trigger() -> bool {
        HOTKEY_PENDING.with(|f| f.replace(false))
    }

    pub fn start_snooze_timer(&self, ms: u32) {
        unsafe {
            SetTimer(Some(self.hwnd), SNOOZE_TIMER_ID, ms, None);
        }
    }

    pub fn stop_snooze_timer(&self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), SNOOZE_TIMER_ID);
        }
        SNOOZE_EXPIRED_PENDING.with(|f| f.set(false));
    }

    pub fn take_snooze_expired() -> bool {
        SNOOZE_EXPIRED_PENDING.with(|f| f.replace(false))
    }

    pub fn drain_mouse_events() -> Vec<OverlayMouseMsg> {
        MOUSE_EVENTS.with(|q| std::mem::take(&mut *q.borrow_mut()))
    }

    pub fn drain_reload_commands() -> Vec<usize> {
        RELOAD_COMMANDS.with(|q| std::mem::take(&mut *q.borrow_mut()))
    }

    /// Queries the OS directly for physical cursor coordinates and left mouse button state.
    /// Used while dragging so pointer tracking never drops when the cursor moves rapidly over other apps.
    pub fn query_pointer_state() -> Option<(i32, i32, bool)> {
        unsafe {
            let mut pt = POINT::default();
            if GetCursorPos(&mut pt).is_ok() {
                let held = (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0;
                Some((pt.x, pt.y, held))
            } else {
                None
            }
        }
    }

    /// Re-allocates the underlying DIB section when DPI scale changes.
    pub fn resize(&mut self, new_width: i32, new_height: i32) {
        if self.width == new_width && self.height == new_height {
            return;
        }

        unsafe {
            SelectObject(self.mem_dc, self.old_bitmap);
            let _ = DeleteObject(self.dib_bitmap.into());

            self.width = new_width;
            self.height = new_height;

            let (dib, ptr) = create_dib_section(self.mem_dc, new_width, new_height);
            self.dib_bitmap = dib;
            self.pixel_buffer = ptr;
            self.old_bitmap = SelectObject(self.mem_dc, dib.into());

            HIT_TEST_STATE.with(|st| {
                let mut s = st.borrow_mut();
                s.width = new_width;
                s.height = new_height;
                s.alpha_mask.resize((new_width * new_height) as usize, 0);
            });
        }
    }
}

impl Drop for CatOverlay {
    fn drop(&mut self) {
        self.stop_frame_timer();
        unsafe {
            SelectObject(self.mem_dc, self.old_bitmap);
            let _ = DeleteObject(self.dib_bitmap.into());
            let _ = DeleteDC(self.mem_dc);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

unsafe fn create_dib_section(hdc: HDC, width: i32, height: i32) -> (HBITMAP, *mut u8) {
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        },
        bmiColors: [RGBQUAD::default()],
    };

    let mut bits: *mut std::ffi::c_void = null_mut();
    let dib = CreateDIBSection(
        Some(hdc),
        &mut bmi,
        DIB_RGB_COLORS,
        &mut bits,
        None,
        0,
    )
    .expect("Failed to create 32-bit DIB section");

    (dib, bits as *mut u8)
}

#[inline]
fn screen_coords_from_lparam(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    (x, y)
}

#[inline]
fn client_to_screen(lparam: LPARAM) -> (i32, i32) {
    let (lx, ly) = screen_coords_from_lparam(lparam);
    HIT_TEST_STATE.with(|st| {
        let s = st.borrow();
        (s.x + lx, s.y + ly)
    })
}

#[inline]
fn screen_cursor_or(lparam: LPARAM) -> (i32, i32) {
    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt) }.is_ok() {
        (pt.x, pt.y)
    } else {
        client_to_screen(lparam)
    }
}

/// Window message handler driving pixel-perfect hit-testing, gestures, timers, hotkeys, and wakeups.
unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCHITTEST => {
            let (sx, sy) = screen_coords_from_lparam(lparam);
            let res = HIT_TEST_STATE.with(|st| st.borrow().hit_test(sx, sy));
            LRESULT(res)
        }
        WM_SETCURSOR => {
            let hit = (lparam.0 & 0xFFFF) as i16 as isize;
            if hit == HTCLIENT as isize {
                if let Ok(hand) = LoadCursorW(None, IDC_HAND) {
                    let _ = SetCursor(Some(hand));
                    return LRESULT(1);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE => {
            let (sx, sy) = screen_cursor_or(lparam);
            MOUSE_EVENTS.with(|q| q.borrow_mut().push(OverlayMouseMsg::Move { screen_x: sx, screen_y: sy }));
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let _ = SetCapture(hwnd);
            let (sx, sy) = screen_cursor_or(lparam);
            MOUSE_EVENTS.with(|q| q.borrow_mut().push(OverlayMouseMsg::LeftDown { screen_x: sx, screen_y: sy }));
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let _ = ReleaseCapture();
            let (sx, sy) = screen_cursor_or(lparam);
            MOUSE_EVENTS.with(|q| q.borrow_mut().push(OverlayMouseMsg::LeftUp { screen_x: sx, screen_y: sy }));
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let (sx, sy) = screen_cursor_or(lparam);
            MOUSE_EVENTS.with(|q| q.borrow_mut().push(OverlayMouseMsg::RightUp { screen_x: sx, screen_y: sy }));
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            MOUSE_EVENTS.with(|q| q.borrow_mut().push(OverlayMouseMsg::CaptureLost));
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == FRAME_TIMER_ID => {
            FRAME_TICK_PENDING.with(|f| f.set(true));
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == SNOOZE_TIMER_ID => {
            let _ = KillTimer(Some(hwnd), SNOOZE_TIMER_ID);
            SNOOZE_EXPIRED_PENDING.with(|f| f.set(true));
            LRESULT(0)
        }
        WM_HOTKEY => {
            HOTKEY_PENDING.with(|f| f.set(true));
            LRESULT(0)
        }
        WM_APP_WAKE => LRESULT(0),
        WM_APP_RELOAD_CONFIG => {
            RELOAD_COMMANDS.with(|q| q.borrow_mut().push(wparam.0));
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_alpha_hit_testing() {
        let mut mask = vec![0u8; 64 * 64];
        mask[10 * 64 + 20] = 255; // Opaque pixel at (20, 10)
        mask[11 * 64 + 20] = 1;   // Tight bounding-box catch pixel (alpha = 1)

        let state = HitTestState {
            x: 100,
            y: 200,
            width: 64,
            height: 64,
            click_through: false,
            alpha_mask: mask,
        };

        assert_eq!(state.hit_test(120, 210), HTCLIENT as isize);
        assert_eq!(state.hit_test(120, 211), HTCLIENT as isize);
        assert_eq!(state.hit_test(100, 200), HTTRANSPARENT as isize);
        assert_eq!(state.hit_test(50, 210), HTTRANSPARENT as isize);
    }
}
