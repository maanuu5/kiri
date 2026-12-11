use std::collections::VecDeque;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};

use crate::overlay::OverlayMouseMsg;

const POKE_MAX_MS: u64 = 250;
const DRAG_THRESHOLD_PX: i32 = 5;
const PET_WINDOW_MS: u64 = 800;
const PET_FLIP_THRESHOLD: usize = 3;

/// High-level tactile gesture recognized from raw mouse events on Kiri.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GestureEvent {
    /// Single click (< 250ms, < 5px travel).
    Poke,
    /// Horizontal head-rub petting (3+ direction flips within 800ms).
    Pet,
    /// User picked Kiri up and moved (> 5px with button held).
    DragMove { screen_x: i32, screen_y: i32 },
    /// User released Kiri after dragging.
    Drop { screen_x: i32, screen_y: i32 },
    /// Right-click on Kiri overlay to toggle Quick Control Popover.
    ContextMenu { screen_x: i32, screen_y: i32 },
}

/// Stateful gesture recognizer separating Poke, Petting, and Drag-and-Drop
/// without any conflicts.
#[derive(Debug)]
pub struct GestureRecognizer {
    button_down: bool,
    down_pos: (i32, i32),
    down_at: Option<Instant>,
    is_dragging: bool,
    last_move_x: Option<i32>,
    last_dir: i32,
    flip_timestamps: VecDeque<Instant>,
    last_pet_fired: Option<Instant>,
}

impl Default for GestureRecognizer {
    fn default() -> Self {
        Self::new()
    }
}

impl GestureRecognizer {
    pub fn new() -> Self {
        Self {
            button_down: false,
            down_pos: (0, 0),
            down_at: None,
            is_dragging: false,
            last_move_x: None,
            last_dir: 0,
            flip_timestamps: VecDeque::new(),
            last_pet_fired: None,
        }
    }

    pub fn is_button_down(&self) -> bool {
        self.button_down
    }

    pub fn is_dragging(&self) -> bool {
        self.is_dragging
    }

    pub fn down_pos(&self) -> (i32, i32) {
        self.down_pos
    }

    /// Processes a raw overlay mouse message at timestamp `now`.
    /// Pass `capture_hwnd` (`Some(overlay.hwnd)`) in live runtime; `None` in unit tests.
    pub fn process(
        &mut self,
        msg: OverlayMouseMsg,
        now: Instant,
        capture_hwnd: Option<HWND>,
        allow_petting: bool,
        allow_drag_drop: bool,
    ) -> Option<GestureEvent> {
        match msg {
            OverlayMouseMsg::LeftDown { screen_x, screen_y } => {
                self.button_down = true;
                self.down_pos = (screen_x, screen_y);
                self.down_at = Some(now);
                self.is_dragging = false;
                crate::logger::log_debug(&format!(
                    "mouse down on cat at ({screen_x}, {screen_y})"
                ));
                None
            }
            OverlayMouseMsg::RightUp { screen_x, screen_y } => {
                crate::logger::log_debug(&format!(
                    "right-click context menu on cat at ({screen_x}, {screen_y})"
                ));
                Some(GestureEvent::ContextMenu { screen_x, screen_y })
            }
            OverlayMouseMsg::Move { screen_x, screen_y } => {
                if self.button_down {
                    if !allow_drag_drop {
                        return None;
                    }
                    let dx = (screen_x - self.down_pos.0).abs();
                    let dy = (screen_y - self.down_pos.1).abs();
                    if !self.is_dragging && (dx > DRAG_THRESHOLD_PX || dy > DRAG_THRESHOLD_PX) {
                        self.is_dragging = true;
                        crate::logger::log_debug(&format!(
                            "drag threshold exceeded ({dx}, {dy}) -> DragMove at ({screen_x}, {screen_y})"
                        ));
                        if let Some(hwnd) = capture_hwnd {
                            unsafe {
                                let _ = SetCapture(hwnd);
                            }
                        }
                    }
                    if self.is_dragging {
                        return Some(GestureEvent::DragMove { screen_x, screen_y });
                    }
                    None
                } else {
                    if !allow_petting {
                        return None;
                    }
                    // Detect horizontal rub direction flips inside WM_MOUSEMOVE
                    if let Some(prev_x) = self.last_move_x {
                        let dx = screen_x - prev_x;
                        if dx.abs() >= 2 {
                            let dir = if dx > 0 { 1 } else { -1 };
                            if self.last_dir != 0 && dir != self.last_dir {
                                self.flip_timestamps.push_back(now);
                            }
                            self.last_dir = dir;
                        }
                    }
                    self.last_move_x = Some(screen_x);

                    // Prune flips older than 800ms
                    let cutoff = Duration::from_millis(PET_WINDOW_MS);
                    while let Some(&front) = self.flip_timestamps.front() {
                        if now.duration_since(front) > cutoff {
                            self.flip_timestamps.pop_front();
                        } else {
                            break;
                        }
                    }

                    if self.flip_timestamps.len() >= PET_FLIP_THRESHOLD {
                        let cooled = self
                            .last_pet_fired
                            .map(|t| now.duration_since(t) >= Duration::from_millis(450))
                            .unwrap_or(true);
                        if cooled {
                            self.flip_timestamps.clear();
                            self.last_pet_fired = Some(now);
                            return Some(GestureEvent::Pet);
                        }
                    }
                    None
                }
            }
            OverlayMouseMsg::LeftUp { screen_x, screen_y } => {
                let was_dragging = self.is_dragging;
                let was_down = self.button_down;
                let down_at = self.down_at;
                let down_pos = self.down_pos;

                self.button_down = false;
                self.is_dragging = false;
                self.down_at = None;

                if was_dragging {
                    if capture_hwnd.is_some() {
                        unsafe {
                            let _ = ReleaseCapture();
                        }
                    }
                    crate::logger::log_debug(&format!(
                        "drag dropped at ({screen_x}, {screen_y})"
                    ));
                    return Some(GestureEvent::Drop { screen_x, screen_y });
                }

                if was_down {
                    let dx = (screen_x - down_pos.0).abs();
                    let dy = (screen_y - down_pos.1).abs();
                    let fast = down_at
                        .map(|t| now.duration_since(t) <= Duration::from_millis(POKE_MAX_MS))
                        .unwrap_or(false);
                    if fast && dx <= DRAG_THRESHOLD_PX && dy <= DRAG_THRESHOLD_PX {
                        return Some(GestureEvent::Poke);
                    }
                }
                None
            }
            OverlayMouseMsg::CaptureLost => {
                if self.is_dragging {
                    self.button_down = false;
                    self.is_dragging = false;
                    self.down_at = None;
                    let (x, y) = self.down_pos;
                    return Some(GestureEvent::Drop {
                        screen_x: x,
                        screen_y: y,
                    });
                }
                self.button_down = false;
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_poke_vs_drag_and_drop() {
        let mut rec = GestureRecognizer::new();
        let t0 = Instant::now();

        // Short click -> Poke
        assert_eq!(
            rec.process(
                OverlayMouseMsg::LeftDown {
                    screen_x: 100,
                    screen_y: 200
                },
                t0,
                None,
                true,
                true
            ),
            None
        );
        assert_eq!(
            rec.process(
                OverlayMouseMsg::LeftUp {
                    screen_x: 102,
                    screen_y: 201
                },
                t0 + Duration::from_millis(120),
                None,
                true,
                true
            ),
            Some(GestureEvent::Poke)
        );

        // Move > 5px -> DragMove then Drop
        let t1 = t0 + Duration::from_secs(1);
        rec.process(
            OverlayMouseMsg::LeftDown {
                screen_x: 100,
                screen_y: 200,
            },
            t1,
            None,
            true,
            true,
        );
        assert_eq!(
            rec.process(
                OverlayMouseMsg::Move {
                    screen_x: 120,
                    screen_y: 205
                },
                t1 + Duration::from_millis(30),
                None,
                true,
                true
            ),
            Some(GestureEvent::DragMove {
                screen_x: 120,
                screen_y: 205
            })
        );
        assert_eq!(
            rec.process(
                OverlayMouseMsg::LeftUp {
                    screen_x: 150,
                    screen_y: 250
                },
                t1 + Duration::from_millis(300),
                None,
                true,
                true
            ),
            Some(GestureEvent::Drop {
                screen_x: 150,
                screen_y: 250
            })
        );
    }

    #[test]
    fn test_petting_head_rub_detection() {
        let mut rec = GestureRecognizer::new();
        let t0 = Instant::now();
        let xs = [100, 112, 102, 115, 103];
        let mut pet_triggered = false;

        for (i, &x) in xs.iter().enumerate() {
            if let Some(GestureEvent::Pet) = rec.process(
                OverlayMouseMsg::Move {
                    screen_x: x,
                    screen_y: 100,
                },
                t0 + Duration::from_millis(i as u64 * 80),
                None,
                true,
                true,
            ) {
                pet_triggered = true;
            }
        }
        assert!(pet_triggered);
    }
}
