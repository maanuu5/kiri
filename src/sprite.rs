use std::fs;
use std::io::Cursor;
use std::path::PathBuf;

use crate::logger::app_data_dir;

pub const RAW_SPRITE_SHEET: &[u8] = include_bytes!("../assets/cat_sheet.png");
pub const FRAME_WIDTH: usize = 32;
pub const FRAME_HEIGHT: usize = 32;
pub const TOTAL_FRAMES: usize = 24;

/// Facing direction of the cat sprite.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FacingDirection {
    Right,
    Left,
}

/// Built-in color palette swaps applied in memory at load time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpritePalette {
    Void,
    Tabby,
    Tuxedo,
    Calico,
    Sakura,
}

impl SpritePalette {
    pub fn from_name(name: &str) -> Self {
        match name.to_ascii_lowercase().as_str() {
            "tabby" => Self::Tabby,
            "tuxedo" => Self::Tuxedo,
            "calico" => Self::Calico,
            "sakura" => Self::Sakura,
            _ => Self::Void,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Void => "void",
            Self::Tabby => "tabby",
            Self::Tuxedo => "tuxedo",
            Self::Calico => "calico",
            Self::Sakura => "sakura",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Void => "Void (Piixpal)",
            Self::Tabby => "Tabby",
            Self::Tuxedo => "Tuxedo",
            Self::Calico => "Calico",
            Self::Sakura => "Sakura",
        }
    }

    /// Remaps Piixpal base fur/highlight/eye colors cleanly without external assets.
    fn remap_rgba(&self, r: u8, g: u8, b: u8, a: u8, sy: usize, sx: usize) -> (u8, u8, u8, u8) {
        if a == 0 || *self == Self::Void {
            return (r, g, b, a);
        }

        // Source Piixpal kitty base colors:
        // body #2b2436 = (43, 36, 54)
        // highlight #4a3f5e = (74, 63, 94)
        // lime eyes #c6f432 = (198, 244, 50)
        // cream socks #fffdf5 = (255, 253, 245)
        let is_body = r == 0x2B && g == 0x24 && b == 0x36;
        let is_hi = r == 0x4A && g == 0x3F && b == 0x5E;
        let is_eye = r == 0xC6 && g == 0xF4 && b == 0x32;
        let is_cream = r == 0xFF && g == 0xFD && b == 0xF5;

        match self {
            Self::Void => (r, g, b, a),
            Self::Tabby => {
                if is_body {
                    // Subtle tabby stripe banding
                    if sy % 3 == 0 && sx % 4 == 0 {
                        (0xD9, 0x7A, 0x1F, a)
                    } else {
                        (0xFF, 0xA6, 0x4D, a)
                    }
                } else if is_hi {
                    (0xFF, 0xCF, 0x87, a)
                } else if is_eye {
                    (0x2B, 0x24, 0x36, a)
                } else {
                    (r, g, b, a)
                }
            }
            Self::Tuxedo => {
                if is_body {
                    (0x22, 0x24, 0x2D, a)
                } else if is_hi {
                    (0x46, 0x4D, 0x61, a)
                } else if is_eye {
                    (0x52, 0xD1, 0xFF, a)
                } else {
                    (r, g, b, a)
                }
            }
            Self::Calico => {
                if is_body {
                    if (sx + sy) % 11 < 4 {
                        (0xFF, 0x9E, 0x44, a)
                    } else if (sx + sy) % 11 == 4 {
                        (0x3A, 0x2D, 0x3D, a)
                    } else {
                        (0xFF, 0xF6, 0xE8, a)
                    }
                } else if is_hi {
                    (0xFF, 0xFF, 0xFF, a)
                } else if is_eye {
                    (0x4E, 0xC8, 0x64, a)
                } else if is_cream {
                    (0xFF, 0xF6, 0xE8, a)
                } else {
                    (r, g, b, a)
                }
            }
            Self::Sakura => {
                if is_body {
                    (0xFF, 0x9E, 0xC4, a)
                } else if is_hi {
                    (0xFF, 0xD6, 0xE6, a)
                } else if is_eye {
                    (0x58, 0xC8, 0xFF, a)
                } else {
                    (r, g, b, a)
                }
            }
        }
    }
}

/// Returns `%APPDATA%\Kiri\skins`.
pub fn skins_dir() -> PathBuf {
    app_data_dir().join("skins")
}

/// Lists valid custom `.png` skin filenames inside `%APPDATA%\Kiri\skins\`.
pub fn list_custom_skins() -> Vec<String> {
    let dir = skins_dir();
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if p.is_file()
                && p.extension()
                    .and_then(|s| s.to_str())
                    .map(|s| s.eq_ignore_ascii_case("png"))
                    .unwrap_or(false)
            {
                p.file_name().and_then(|s| s.to_str()).map(String::from)
            } else {
                None
            }
        })
        .collect();
    names.sort();
    names
}

/// Pre-processed, integer nearest-neighbor scaled, premultiplied-alpha BGRA sprite bank.
#[derive(Clone)]
pub struct SpriteBank {
    pub scale: u32,
    pub scaled_width: usize,
    pub scaled_height: usize,
    /// 24 frames facing Right, stored as raw 32-bit premultiplied BGRA scanlines.
    frames_right: Vec<Vec<u8>>,
    /// 24 pre-mirrored frames facing Left, stored as raw 32-bit premultiplied BGRA scanlines.
    frames_left: Vec<Vec<u8>>,
}

impl SpriteBank {
    /// Decodes the embedded sprite sheet with default palette.
    pub fn new(scale: u32) -> Self {
        Self::load(scale, SpritePalette::Void, "default")
    }

    /// Loads either a custom `%APPDATA%\Kiri\skins\<name>` PNG or the embedded sprite sheet
    /// with the selected palette swap. Supports both 16-frame (512x32) and 24-frame (768x32) sheets.
    pub fn load(scale: u32, palette: SpritePalette, skin_name: &str) -> Self {
        let custom_bytes = if skin_name != "default" && !skin_name.is_empty() {
            fs::read(skins_dir().join(skin_name)).ok()
        } else {
            None
        };

        if let Some(bytes) = custom_bytes {
            if let Some(bank) = Self::from_png_bytes(scale, SpritePalette::Void, &bytes) {
                return bank;
            }
            crate::logger::log_warn(&format!(
                "Custom skin '{skin_name}' failed to load or had invalid dimensions; using default"
            ));
        }

        Self::from_png_bytes(scale, palette, RAW_SPRITE_SHEET)
            .expect("Invalid embedded sprite sheet PNG")
    }

    pub fn from_png_bytes(scale: u32, palette: SpritePalette, png_bytes: &[u8]) -> Option<Self> {
        let scale = scale.max(1);
        let scaled_width = FRAME_WIDTH * scale as usize;
        let scaled_height = FRAME_HEIGHT * scale as usize;

        let decoder = png::Decoder::new(Cursor::new(png_bytes));
        let mut reader = decoder.read_info().ok()?;
        let mut raw_rgba = vec![0u8; reader.output_buffer_size()];
        let output_info = reader.next_frame(&mut raw_rgba).ok()?;
        raw_rgba.truncate(output_info.buffer_size());

        let sheet_width = output_info.width as usize;
        let sheet_height = output_info.height as usize;
        if sheet_height < FRAME_HEIGHT || sheet_width < FRAME_WIDTH {
            return None;
        }
        let available_frames = (sheet_width / FRAME_WIDTH).min(TOTAL_FRAMES);
        if available_frames < 16 {
            return None;
        }

        let mut frames_right = Vec::with_capacity(TOTAL_FRAMES);
        let mut frames_left = Vec::with_capacity(TOTAL_FRAMES);

        for frame_idx in 0..available_frames {
            let src_x_offset = frame_idx * FRAME_WIDTH;
            let mut grid = [[0u8; 4]; FRAME_WIDTH * FRAME_HEIGHT];

            // 1. Decode & palette-remap into unscaled 32x32 RGBA grid
            for sy in 0..FRAME_HEIGHT {
                for sx in 0..FRAME_WIDTH {
                    let sheet_x = src_x_offset + sx;
                    let pixel_idx = (sy * sheet_width + sheet_x) * 4;
                    if pixel_idx + 3 >= raw_rgba.len() {
                        continue;
                    }
                    let (rr, gg, bb, aa) = palette.remap_rgba(
                        raw_rgba[pixel_idx],
                        raw_rgba[pixel_idx + 1],
                        raw_rgba[pixel_idx + 2],
                        raw_rgba[pixel_idx + 3],
                        sy,
                        sx,
                    );
                    grid[sy * FRAME_WIDTH + sx] = [rr, gg, bb, aa];
                }
            }

            // 2. Add crisp 1px dark outline (#17121f) around opaque sprite pixels
            let base_grid = grid;
            for sy in 0..FRAME_HEIGHT {
                for sx in 0..FRAME_WIDTH {
                    if base_grid[sy * FRAME_WIDTH + sx][3] != 0 {
                        continue;
                    }
                    let has_opaque_neighbor = (sx > 0 && base_grid[sy * FRAME_WIDTH + sx - 1][3] >= 128)
                        || (sx + 1 < FRAME_WIDTH && base_grid[sy * FRAME_WIDTH + sx + 1][3] >= 128)
                        || (sy > 0 && base_grid[(sy - 1) * FRAME_WIDTH + sx][3] >= 128)
                        || (sy + 1 < FRAME_HEIGHT && base_grid[(sy + 1) * FRAME_WIDTH + sx][3] >= 128);
                    if has_opaque_neighbor {
                        grid[sy * FRAME_WIDTH + sx] = [0x17, 0x12, 0x1F, 255];
                    }
                }
            }

            // 3. Find tight sprite bounding box so interior gaps get alpha = 1 for easy grabbing
            let mut min_x = FRAME_WIDTH;
            let mut min_y = FRAME_HEIGHT;
            let mut max_x = 0usize;
            let mut max_y = 0usize;
            for sy in 0..FRAME_HEIGHT {
                for sx in 0..FRAME_WIDTH {
                    if grid[sy * FRAME_WIDTH + sx][3] > 0 {
                        min_x = min_x.min(sx);
                        min_y = min_y.min(sy);
                        max_x = max_x.max(sx);
                        max_y = max_y.max(sy);
                    }
                }
            }

            let mut bgra_right = vec![0u8; scaled_width * scaled_height * 4];
            let mut bgra_left = vec![0u8; scaled_width * scaled_height * 4];

            for sy in 0..FRAME_HEIGHT {
                for sx in 0..FRAME_WIDTH {
                    let px = grid[sy * FRAME_WIDTH + sx];
                    let (premult_b, premult_g, premult_r, premult_a) = if px[3] > 0 {
                        let r = px[0] as u32;
                        let g = px[1] as u32;
                        let b = px[2] as u32;
                        let a = px[3] as u32;
                        (
                            ((b * a) / 255) as u8,
                            ((g * a) / 255) as u8,
                            ((r * a) / 255) as u8,
                            a as u8,
                        )
                    } else if min_x <= max_x
                        && sx >= min_x
                        && sx <= max_x
                        && sy >= min_y
                        && sy <= max_y
                    {
                        // Invisible hit-catch pixel (alpha = 1) inside tight sprite body bounds
                        (0, 0, 0, 1)
                    } else {
                        (0, 0, 0, 0)
                    };

                    for dy in 0..scale as usize {
                        for dx in 0..scale as usize {
                            let out_y = sy * scale as usize + dy;
                            let out_x_right = sx * scale as usize + dx;
                            let out_x_left = (FRAME_WIDTH - 1 - sx) * scale as usize + dx;

                            let right_offset = (out_y * scaled_width + out_x_right) * 4;
                            bgra_right[right_offset] = premult_b;
                            bgra_right[right_offset + 1] = premult_g;
                            bgra_right[right_offset + 2] = premult_r;
                            bgra_right[right_offset + 3] = premult_a;

                            let left_offset = (out_y * scaled_width + out_x_left) * 4;
                            bgra_left[left_offset] = premult_b;
                            bgra_left[left_offset + 1] = premult_g;
                            bgra_left[left_offset + 2] = premult_r;
                            bgra_left[left_offset + 3] = premult_a;
                        }
                    }
                }
            }

            frames_right.push(bgra_right);
            frames_left.push(bgra_left);
        }

        // Backward-compatibility pad if loading a 16-frame custom v1 skin
        while frames_right.len() < TOTAL_FRAMES {
            let fallback_idx = match frames_right.len() {
                16 | 17 | 18 | 21 => 0,
                19 | 20 => 13,
                22 => 15,
                _ => 12,
            };
            frames_right.push(frames_right[fallback_idx].clone());
            frames_left.push(frames_left[fallback_idx].clone());
        }

        Some(Self {
            scale,
            scaled_width,
            scaled_height,
            frames_right,
            frames_left,
        })
    }

    /// Retrieves the raw 32-bit premultiplied BGRA buffer for a specific frame and direction.
    pub fn get_frame(&self, frame_index: usize, direction: FacingDirection) -> &[u8] {
        let idx = frame_index % TOTAL_FRAMES;
        match direction {
            FacingDirection::Right => &self.frames_right[idx],
            FacingDirection::Left => &self.frames_left[idx],
        }
    }

    pub fn width(&self) -> i32 {
        self.scaled_width as i32
    }

    pub fn height(&self) -> i32 {
        self.scaled_height as i32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sprite_bank_decoding() {
        let bank = SpriteBank::new(2);
        assert_eq!(bank.scaled_width, 64);
        assert_eq!(bank.scaled_height, 64);

        let frame0 = bank.get_frame(0, FacingDirection::Right);
        assert_eq!(frame0.len(), 64 * 64 * 4);

        let frame23 = bank.get_frame(23, FacingDirection::Left);
        assert_eq!(frame23.len(), 64 * 64 * 4);
    }

    #[test]
    fn test_palette_swap_changes_fur_pixels() {
        let void_bank = SpriteBank::load(1, SpritePalette::Void, "default");
        let tabby_bank = SpriteBank::load(1, SpritePalette::Tabby, "default");
        assert_ne!(
            void_bank.get_frame(0, FacingDirection::Right),
            tabby_bank.get_frame(0, FacingDirection::Right)
        );
    }
}
