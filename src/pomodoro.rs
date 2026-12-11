use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, AC_SRC_ALPHA,
    AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP,
    HDC,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, SetWindowPos, ShowWindow,
    UpdateLayeredWindow, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
    SW_HIDE, ULW_ALPHA, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PomodoroMode {
    Inactive,
    Focus25,
    DeepWork50,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PomodoroTick {
    None,
    Completed,
}

/// Manages optional Focus / Deep Work Guard sessions with zero-tolerance distraction defense.
pub struct PomodoroGuard {
    pub mode: PomodoroMode,
    pub remaining_secs: f32,
    pub treats_earned: u32,
}

impl PomodoroGuard {
    pub fn new() -> Self {
        Self {
            mode: PomodoroMode::Inactive,
            remaining_secs: 0.0,
            treats_earned: 0,
        }
    }

    pub fn is_active(&self) -> bool {
        self.mode != PomodoroMode::Inactive
    }

    pub fn start_focus_25m(&mut self) {
        self.mode = PomodoroMode::Focus25;
        self.remaining_secs = 25.0 * 60.0;
    }

    pub fn start_deep_work_50m(&mut self) {
        self.mode = PomodoroMode::DeepWork50;
        self.remaining_secs = 50.0 * 60.0;
    }

    pub fn stop(&mut self) {
        self.mode = PomodoroMode::Inactive;
        self.remaining_secs = 0.0;
    }

    pub fn tick(&mut self, dt_secs: f32) -> PomodoroTick {
        if self.mode == PomodoroMode::Inactive {
            return PomodoroTick::None;
        }
        self.remaining_secs -= dt_secs.max(0.0);
        if self.remaining_secs <= 0.0 {
            self.mode = PomodoroMode::Inactive;
            self.remaining_secs = 0.0;
            self.treats_earned += 1;
            PomodoroTick::Completed
        } else {
            PomodoroTick::None
        }
    }

    pub fn status_text(&self) -> Option<String> {
        if !self.is_active() {
            return None;
        }
        let total = self.remaining_secs.ceil().max(0.0) as u32;
        let mins = total / 60;
        let secs = total % 60;
        Some(format!("Focus Guard ({mins:02}:{secs:02})"))
    }
}

/// Layered taskbar prop rendering a tiny pixel fish treat for Kiri to chase and eat.
pub struct FishTreatOverlay {
    pub hwnd: HWND,
    pub is_visible: bool,
    pub x: i32,
    pub y: i32,
}

impl FishTreatOverlay {
    pub fn new() -> Result<Self, String> {
        unsafe {
            let instance = GetModuleHandleW(None)
                .map_err(|e| format!("GetModuleHandleW failed for fish treat: {e}"))?;
            let class_name: PCWSTR = w!("KiriFishTreatClass");

            let wc = WNDCLASSW {
                lpfnWndProc: Some(treat_wnd_proc),
                hInstance: instance.into(),
                lpszClassName: class_name,
                ..Default::default()
            };
            RegisterClassW(&wc);

            let hwnd = CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE,
                class_name,
                w!("KiriFishTreat"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .map_err(|e| format!("CreateWindowExW failed for fish treat: {e}"))?;

            Ok(Self {
                hwnd,
                is_visible: false,
                x: 0,
                y: 0,
            })
        }
    }

    pub fn spawn_on_taskbar(&mut self, x: i32, taskbar_bottom_y: i32, scale: u32) {
        let px_scale = (scale / 2).clamp(1, 3);
        let (w, h, bgra) = render_fish_treat_bitmap(px_scale);
        // Row 9 in 14x10 bitmap is empty margin, so `9 * px_scale` rests fish flush on taskbar edge
        let draw_y = taskbar_bottom_y - (9 * px_scale as i32);
        self.x = x;
        self.y = draw_y;
        self.upload_bgra(x, draw_y, w as i32, h as i32, &bgra);
        self.is_visible = true;
    }

    pub fn hide(&mut self) {
        if self.is_visible {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            self.is_visible = false;
        }
    }

    fn upload_bgra(&self, x: i32, y: i32, w: i32, h: i32, bgra_pixels: &[u8]) {
        unsafe {
            let hdc_mem = CreateCompatibleDC(Some(HDC::default()));
            if hdc_mem.is_invalid() {
                return;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let hbmp: HBITMAP = match CreateDIBSection(
                Some(hdc_mem),
                &bmi,
                DIB_RGB_COLORS,
                &mut bits,
                None,
                0,
            ) {
                Ok(b) => b,
                Err(_) => {
                    let _ = DeleteDC(hdc_mem);
                    return;
                }
            };
            if !bits.is_null() {
                let dst = std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize);
                dst.copy_from_slice(bgra_pixels);
            }
            let old_obj = SelectObject(hdc_mem, hbmp.into());
            let pt_dst = POINT { x, y };
            let size = SIZE { cx: w, cy: h };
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
                Some(&size),
                Some(hdc_mem),
                Some(&pt_src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            SelectObject(hdc_mem, old_obj);
            let _ = DeleteObject(hbmp.into());
            let _ = DeleteDC(hdc_mem);
        }
    }
}

impl Drop for FishTreatOverlay {
    fn drop(&mut self) {
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

unsafe extern "system" fn treat_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// Renders a 14x10 crisp pixel salmon fish treat scaled into premultiplied BGRA.
pub fn render_fish_treat_bitmap(px_scale: u32) -> (u32, u32, Vec<u8>) {
    let scale = px_scale.clamp(1, 4);
    const GW: u32 = 14;
    const GH: u32 = 10;
    const SPRITE: [&str; 10] = [
        "..............",
        ".....oooo.....",
        "...ooBBBBoo...",
        ".ooBBSSSSBBoo.",
        "oBBBBSSSSBBBo.",
        "oBBBESSSSBBo..",
        ".ooBBSSSSBBoo.",
        "...ooBBBBoo...",
        ".....oooo.....",
        "..............",
    ];

    let out_w = GW * scale;
    let out_h = GH * scale;
    let mut out = vec![0u8; (out_w * out_h * 4) as usize];

    let color_of = |ch: u8| -> [u8; 4] {
        match ch {
            b'o' => [0x1f, 0x12, 0x17, 0xff], // dark pixel outline
            b'B' => [0x6e, 0x8c, 0xf5, 0xff], // salmon orange-pink body
            b'S' => [0xb5, 0xc7, 0xff, 0xff], // highlight belly
            b'E' => [0xff, 0xff, 0xff, 0xff], // shine eye
            _ => [0, 0, 0, 0],
        }
    };

    for y in 0..out_h {
        let gy = (y / scale) as usize;
        let row = SPRITE[gy].as_bytes();
        for x in 0..out_w {
            let gx = (x / scale) as usize;
            let px = color_of(row[gx]);
            let di = ((y * out_w + x) * 4) as usize;
            out[di..di + 4].copy_from_slice(&px);
        }
    }

    (out_w, out_h, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pomodoro_guard_countdown() {
        let mut guard = PomodoroGuard::new();
        assert!(!guard.is_active());
        guard.start_focus_25m();
        assert!(guard.is_active());
        assert_eq!(guard.status_text(), Some("Focus Guard (25:00)".to_string()));

        assert_eq!(guard.tick(600.0), PomodoroTick::None);
        assert_eq!(guard.status_text(), Some("Focus Guard (15:00)".to_string()));

        assert_eq!(guard.tick(905.0), PomodoroTick::Completed);
        assert!(!guard.is_active());
        assert_eq!(guard.treats_earned, 1);
    }

    #[test]
    fn test_fish_treat_bitmap_renders_pixels() {
        let (w, h, pixels) = render_fish_treat_bitmap(2);
        assert_eq!(w, 28);
        assert_eq!(h, 20);
        assert_eq!(pixels.len(), (w * h * 4) as usize);
        let non_transparent = pixels.chunks_exact(4).filter(|p| p[3] > 0).count();
        assert!(non_transparent > 80);
    }
}
