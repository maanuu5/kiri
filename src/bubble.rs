use std::time::{Duration, Instant};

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

const BORDER_BGRA: [u8; 4] = [0x1f, 0x12, 0x17, 0xff]; // #17121f
const FILL_BGRA: [u8; 4] = [0xf5, 0xfd, 0xff, 0xff]; // #fffdf5
const INK_BGRA: [u8; 4] = [0x2b, 0x17, 0x1f, 0xff]; // #1f172b
const ACCENT_BGRA: [u8; 4] = [0x6e, 0x3c, 0xe0, 0xff]; // #e03c6e (heart / alert accent)

/// Secondary click-through layered window rendering crisp pixel speech bubbles above Kiri.
pub struct SpeechBubbleOverlay {
    pub hwnd: HWND,
    pub is_visible: bool,
    visible_until: Option<Instant>,
    width: i32,
    height: i32,
    last_text: String,
    last_px_scale: u32,
}

impl SpeechBubbleOverlay {
    pub fn new() -> Result<Self, String> {
        unsafe {
            let instance = GetModuleHandleW(None)
                .map_err(|e| format!("GetModuleHandleW failed for bubble: {e}"))?;
            let class_name: PCWSTR = w!("KiriSpeechBubbleClass");

            let wc = WNDCLASSW {
                lpfnWndProc: Some(bubble_wnd_proc),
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
                w!("KiriSpeechBubble"),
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
            .map_err(|e| format!("CreateWindowExW failed for bubble: {e}"))?;

            Ok(Self {
                hwnd,
                is_visible: false,
                visible_until: None,
                width: 0,
                height: 0,
                last_text: String::new(),
                last_px_scale: 0,
            })
        }
    }

    pub fn show_text(
        &mut self,
        cat_x: i32,
        cat_y: i32,
        cat_w: i32,
        scale: u32,
        text: &str,
        duration_secs: f32,
    ) {
        let px_scale = (scale / 2).clamp(1, 2);
        let needs_redraw =
            !self.is_visible || self.last_text != text || self.last_px_scale != px_scale;

        if needs_redraw {
            let (w, h, bgra) = render_bubble_bitmap(text, px_scale);
            self.width = w as i32;
            self.height = h as i32;
            self.last_text = text.to_string();
            self.last_px_scale = px_scale;
            self.upload_bgra(cat_x, cat_y, cat_w, w as i32, h as i32, &bgra);
        } else {
            self.reposition(cat_x, cat_y, cat_w, scale);
        }

        self.visible_until = Some(Instant::now() + Duration::from_secs_f32(duration_secs.max(0.5)));
        self.is_visible = true;
    }

    pub fn reposition(&self, cat_x: i32, cat_y: i32, cat_w: i32, _scale: u32) {
        if !self.is_visible || self.width <= 0 || self.height <= 0 {
            return;
        }
        let (bx, by) = compute_bubble_origin(cat_x, cat_y, cat_w, self.width, self.height);
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                bx,
                by,
                0,
                0,
                SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }

    pub fn tick_expiry(&mut self, now: Instant) {
        if let Some(until) = self.visible_until {
            if now >= until {
                self.hide();
            }
        }
    }

    pub fn hide(&mut self) {
        self.visible_until = None;
        if self.is_visible {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            self.is_visible = false;
        }
    }

    fn upload_bgra(
        &self,
        cat_x: i32,
        cat_y: i32,
        cat_w: i32,
        w: i32,
        h: i32,
        bgra_pixels: &[u8],
    ) {
        let (bx, by) = compute_bubble_origin(cat_x, cat_y, cat_w, w, h);
        unsafe {
            let hdc_screen: HDC = HDC::default();
            let hdc_mem = CreateCompatibleDC(Some(hdc_screen));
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
            let pt_dst = POINT { x: bx, y: by };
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

impl Drop for SpeechBubbleOverlay {
    fn drop(&mut self) {
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

unsafe extern "system" fn bubble_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

pub fn compute_bubble_origin(cat_x: i32, cat_y: i32, cat_w: i32, bw: i32, bh: i32) -> (i32, i32) {
    let bx = cat_x + (cat_w - bw) / 2;
    let by = (cat_y - bh + 4).max(2);
    (bx.max(2), by)
}

/// Renders a pixel-art speech bubble with a 5x7 crisp font into premultiplied BGRA pixels.
pub fn render_bubble_bitmap(text: &str, px_scale: u32) -> (u32, u32, Vec<u8>) {
    let scale = px_scale.clamp(1, 3);
    let chars: Vec<char> = text.chars().take(28).collect();
    let char_count = chars.len().max(1) as u32;

    let glyph_w = 5u32;
    let glyph_h = 7u32;
    let char_gap = 1u32;
    let pad_x = 4u32;
    let pad_y = 3u32;
    let tail_h = 3u32;

    let text_w = char_count * glyph_w + (char_count - 1) * char_gap;
    let grid_w = (text_w + pad_x * 2 + 2).max(16);
    let box_h = glyph_h + pad_y * 2 + 2;
    let grid_h = box_h + tail_h;

    let mut grid = vec![[0u8; 4]; (grid_w * grid_h) as usize];

    let mut set_px = |gx: u32, gy: u32, rgba: [u8; 4]| {
        if gx < grid_w && gy < grid_h {
            grid[(gy * grid_w + gx) as usize] = rgba;
        }
    };

    // Rounded pixel box interior & border
    for y in 0..box_h {
        for x in 0..grid_w {
            let is_corner = (x == 0 || x == grid_w - 1) && (y == 0 || y == box_h - 1);
            if is_corner {
                continue;
            }
            let on_edge = x == 0
                || x == grid_w - 1
                || y == 0
                || y == box_h - 1
                || ((x == 1 || x == grid_w - 2) && (y == 1 || y == box_h - 2));
            set_px(x, y, if on_edge { BORDER_BGRA } else { FILL_BGRA });
        }
    }

    // Bottom center pointer tail
    let tail_cx = grid_w / 2;
    set_px(tail_cx.saturating_sub(1), box_h - 1, FILL_BGRA);
    set_px(tail_cx, box_h - 1, FILL_BGRA);
    set_px(tail_cx + 1, box_h - 1, FILL_BGRA);

    set_px(tail_cx.saturating_sub(2), box_h, BORDER_BGRA);
    set_px(tail_cx.saturating_sub(1), box_h, FILL_BGRA);
    set_px(tail_cx, box_h, FILL_BGRA);
    set_px(tail_cx + 1, box_h, BORDER_BGRA);

    set_px(tail_cx.saturating_sub(1), box_h + 1, BORDER_BGRA);
    set_px(tail_cx, box_h + 1, FILL_BGRA);
    set_px(tail_cx + 1, box_h + 1, BORDER_BGRA);

    set_px(tail_cx, box_h + 2, BORDER_BGRA);

    // Draw crisp 5x7 glyphs
    let start_x = 1 + pad_x;
    let start_y = 1 + pad_y;
    for (idx, ch) in chars.iter().enumerate() {
        let rows = glyph_5x7(*ch);
        let color = if *ch == '\u{2665}' || *ch == '!' {
            ACCENT_BGRA
        } else {
            INK_BGRA
        };
        let gx0 = start_x + (idx as u32) * (glyph_w + char_gap);
        for (ry, bits) in rows.iter().enumerate() {
            for rx in 0..5u32 {
                if (bits & (1 << (4 - rx))) != 0 {
                    set_px(gx0 + rx, start_y + ry as u32, color);
                }
            }
        }
    }

    // Scale nearest-neighbor to final premultiplied BGRA buffer
    let out_w = grid_w * scale;
    let out_h = grid_h * scale;
    let mut out = vec![0u8; (out_w * out_h * 4) as usize];

    for y in 0..out_h {
        let gy = y / scale;
        for x in 0..out_w {
            let gx = x / scale;
            let px = grid[(gy * grid_w + gx) as usize];
            let di = ((y * out_w + x) * 4) as usize;
            out[di..di + 4].copy_from_slice(&px);
        }
    }

    (out_w, out_h, out)
}

/// Embedded ~600-byte 5x7 bitmap font (supports A-Z, a-z, 0-9, punctuation, and heart `♥`).
fn glyph_5x7(ch: char) -> [u8; 7] {
    if ch == '\u{2665}' {
        return [
            0b01010,
            0b11111,
            0b11111,
            0b11111,
            0b01110,
            0b00100,
            0b00000,
        ];
    }
    match ch.to_ascii_uppercase() {
        'A' => [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'B' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
        'C' => [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110],
        'D' => [0b11100, 0b10010, 0b10001, 0b10001, 0b10001, 0b10010, 0b11100],
        'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        'G' => [0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01110],
        'H' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'I' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        'J' => [0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100],
        'K' => [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001],
        'L' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
        'M' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        'N' => [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001],
        'O' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'P' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
        'Q' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101],
        'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        'U' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'V' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
        'W' => [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001],
        'X' => [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001],
        'Y' => [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100],
        'Z' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111],
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        '3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b10000, 0b11110, 0b00001, 0b00001, 0b11110],
        '6' => [0b01110, 0b10000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001, 0b01110],
        '!' => [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00000, 0b00100],
        '?' => [0b01110, 0b10001, 0b00001, 0b00110, 0b00100, 0b00000, 0b00100],
        '.' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00100],
        ',' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00100, 0b01000],
        ':' => [0b00000, 0b00100, 0b00000, 0b00000, 0b00000, 0b00100, 0b00000],
        '\'' => [0b00100, 0b00100, 0b01000, 0b00000, 0b00000, 0b00000, 0b00000],
        '-' => [0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000],
        '+' => [0b00000, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0b00000],
        '/' => [0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000],
        '(' => [0b00010, 0b00100, 0b01000, 0b01000, 0b01000, 0b00100, 0b00010],
        ')' => [0b01000, 0b00100, 0b00010, 0b00010, 0b00010, 0b00100, 0b01000],
        '%' => [0b11001, 0b11010, 0b00010, 0b00100, 0b01000, 0b01011, 0b10011],
        ' ' => [0; 7],
        _ => [0; 7],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_speech_bubble_bitmap_generation() {
        let (w, h, pixels) = render_bubble_bitmap("Meow!", 2);
        assert!(w > 40);
        assert_eq!(h, (7 + 3 * 2 + 2 + 3) * 2);
        assert_eq!(pixels.len(), (w * h * 4) as usize);

        // Top-left corner pixel (gx=0, gy=0) is cut out (alpha == 0) for rounded pixel edge
        assert_eq!(pixels[3], 0);
        // Border pixel on row 0 col 4 (gx=2, gy=0) has opaque dark border
        let top_edge_idx = (4 * 4) as usize;
        assert_eq!(pixels[top_edge_idx..top_edge_idx + 4], BORDER_BGRA);
        // Interior pixel (gx=2, gy=2 -> x=4, y=4) is opaque cream or ink
        let inner_idx = ((4 * w + 4) * 4) as usize;
        assert_eq!(pixels[inner_idx + 3], 255);
    }

    #[test]
    fn test_bubble_origin_above_cat() {
        let (bx, by) = compute_bubble_origin(400, 600, 64, 120, 36);
        assert_eq!(bx, 400 + (64 - 120) / 2);
        assert_eq!(by, 600 - 36 + 4);
    }
}
