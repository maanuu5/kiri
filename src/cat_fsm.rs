use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, SystemParametersInfoW, SPI_GETWORKAREA,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};

use crate::animator::{AnimationClip, Animator};
use crate::browser::{get_valid_window_rect, RelativeRect};
use crate::config::StrikeLevel;
use crate::logger::log_debug;
use crate::sprite::FacingDirection;
use crate::uia_tab::TabStripOrientation;
use crate::watcher::BrowserTelemetry;

/// Paw tip & ground baseline offsets in unscaled 32x32 sprite coordinates (facing right).
pub const PAW_OFFSET_X: f32 = 26.0;
pub const PAW_OFFSET_Y: f32 = 24.0;
/// Visual head top padding in unscaled 32x32 sprite rows (rows 0..=6 are empty in Idle/Walk).
pub const HEAD_TOP_EMPTY_Y: f32 = 7.0;
/// Visual feet + 1px dark outline reach row index 24 (bottom edge at 25.0).
pub const FEET_BOTTOM_Y: f32 = 25.0;
pub const SPRITE_CELL_SIZE: f32 = 32.0;
const WORK_AREA_MARGIN_UNSCALED: f32 = 4.0;
/// Window drag speed threshold (px/sec) above which the cat falls off the tab bar.
const RAPID_DRAG_SPEED_PX_PER_SEC: f32 = 900.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatState {
    /// Hidden from desktop, 0.0% idle CPU.
    Hidden,
    /// Perched on the Windows taskbar above rcWork.bottom (v2 Home Base).
    HomeBase,
    /// Sleeping peacefully on the taskbar after extended user AFK.
    Napping,
    /// Waking up from a nap with a stretch before resuming HomeBase.
    Stretching,
    /// Short interactive greeting (Wave or Purr) after click/pet.
    Greeting,
    /// Dragged by the user's cursor.
    Dragging,
    /// Chasing the mouse cursor freely in 2D across the desktop.
    LaserChase,
    /// Sprinting across the taskbar to eat a dropped fish treat.
    ChasingTreat,
    /// Walking smoothly across the screen up onto the browser tab/search bar ledge.
    ClimbingToLedge,
    /// Strike 1: Perched near tab bar edge, flicking tail (Idle).
    Peeking,
    /// Strike 2: Trotting back and forth along tab strip ledge (Walk).
    Patrolling,
    /// Strike 3: Alerted with pixel '!' (Alert 400ms).
    Alert,
    /// Trotting smoothly to align paw over the active tab's X button.
    WalkingToTarget,
    /// Swatting sequence: WindUp -> Anticipate -> Impact -> FollowThrough.
    SwatSequence,
    /// Smug paw-lick then trotting off-screen.
    SmugExit,
    /// User escaped doomscrolling tab: '?' overhead, trotting off-screen.
    ConfusedAbort,
    /// Browser minimized/closed or dropped mid-air: falling with gravity.
    Falling,
}

/// Outcome of an FSM update tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsmAction {
    /// Continue rendering normal frame.
    None,
    /// Alert state entered (plays optional alert sound).
    AlertSound,
    /// Swat impact frame reached! Execute tab close and optional sound.
    ExecuteSwat,
    /// Swat impact frame reached on a pinned tab (visual nudge only, tab left intact).
    NudgeOnly,
    /// Cat was petted during patrolling/swat escalation and accepted a Mercy Bribe.
    MercyBribeGranted,
    /// Cat reached the dropped fish treat on the taskbar.
    TreatEaten,
    /// Cat has completed its exit and should hide (returning to 0.0% CPU).
    HideOverlay,
}

/// The high-level state machine coordinating live window tracking,
/// strike escalation, sub-pixel steering, and animation sequences.
pub struct CatFsm {
    pub state: CatState,
    pub animator: Animator,
    pub scale: f32,
    pub allow_close_pinned: bool,
    pub taskbar_home_base: bool,
    pub anchored_to_browser: bool,

    // Window tracking state
    pub target_hwnd: HWND,
    pub tab_strip_relative: Option<RelativeRect>,
    pub tab_strip_orientation: Option<TabStripOrientation>,
    pub address_bar_relative: Option<RelativeRect>,
    pub close_button_relative: Option<RelativeRect>,
    pub is_maximized: bool,
    pub is_fullscreen: bool,
    pub is_pinned: bool,

    // Movement & patrol bounds
    patrol_left: f32,
    patrol_right: f32,
    patrol_direction: FacingDirection,
    patrol_timer: f32,

    // Swatting phase tracking
    swat_fired: bool,
    alert_sound_pending: bool,
    exit_target_x: f32,

    // Falling physics & landing
    pub vel_y: f32,
    gravity: f32,
    drop_target_y: Option<f32>,
    drop_target_on_browser: bool,
    landing_squish_timer: f32,

    // Companion / v2 interactive state
    drag_offset_x: f32,
    drag_offset_y: f32,
    greet_timer: f32,
    home_patrol_target_x: Option<f32>,
    home_patrol_wait: f32,
    pub laser_target: Option<(f32, f32)>,
    laser_remaining_secs: f32,
    pub treat_target_x: Option<f32>,
    climb_target_state: CatState,
    mercy_cooldown_until: Option<Instant>,
    pub mercy_bribe_secs: u64,
    pub mercy_cooldown_secs: u64,

    // Last known browser screen bounds
    last_window_rect: RECT,
}

impl CatFsm {
    pub fn new(scale: u32) -> Self {
        let scale_f = scale.max(1) as f32;
        Self {
            state: CatState::Hidden,
            animator: Animator::new(scale_f),
            scale: scale_f,
            allow_close_pinned: false,
            taskbar_home_base: true,
            anchored_to_browser: false,
            target_hwnd: HWND::default(),
            tab_strip_relative: None,
            tab_strip_orientation: None,
            address_bar_relative: None,
            close_button_relative: None,
            is_maximized: false,
            is_fullscreen: false,
            is_pinned: false,
            patrol_left: 0.0,
            patrol_right: 0.0,
            patrol_direction: FacingDirection::Right,
            patrol_timer: 0.0,
            swat_fired: false,
            alert_sound_pending: false,
            exit_target_x: 0.0,
            vel_y: 0.0,
            gravity: 1200.0 * scale_f,
            drop_target_y: None,
            drop_target_on_browser: false,
            landing_squish_timer: 0.0,
            drag_offset_x: 16.0 * scale_f,
            drag_offset_y: 16.0 * scale_f,
            greet_timer: 0.0,
            home_patrol_target_x: None,
            home_patrol_wait: 0.0,
            laser_target: None,
            laser_remaining_secs: 0.0,
            treat_target_x: None,
            climb_target_state: CatState::Peeking,
            mercy_cooldown_until: None,
            mercy_bribe_secs: 120,
            mercy_cooldown_secs: 900,
            last_window_rect: RECT::default(),
        }
    }

    /// Receives fresh 400ms telemetry from the UIA watcher.
    pub fn apply_telemetry(&mut self, telemetry: &BrowserTelemetry) {
        self.target_hwnd = HWND(telemetry.hwnd as *mut _);
        self.tab_strip_relative = telemetry.tab_strip_relative;
        self.tab_strip_orientation = telemetry.tab_strip_orientation;
        self.address_bar_relative = telemetry.address_bar_relative;
        self.close_button_relative = telemetry.close_button_relative;
        self.is_maximized = telemetry.is_maximized;
        self.is_fullscreen = telemetry.is_fullscreen;
        self.is_pinned = telemetry.is_pinned;

        if !self.target_hwnd.0.is_null() {
            if let Some(rect) = get_valid_window_rect(self.target_hwnd) {
                self.last_window_rect = rect;
            } else {
                // Target browser is minimized, cloaked, invisible, or offscreen sentinel
                self.target_hwnd = HWND::default();
                self.is_fullscreen = false;
                if matches!(
                    self.state,
                    CatState::Peeking
                        | CatState::Patrolling
                        | CatState::Alert
                        | CatState::WalkingToTarget
                        | CatState::SwatSequence
                ) {
                    if self.taskbar_home_base {
                        self.enter_home_base();
                    } else {
                        self.transition_to(CatState::Hidden);
                    }
                }
                return;
            }
        }

        let strike = telemetry.detector.current_strike;

        // If fullscreen (e.g. F11 or full-screen video), suppress overlay
        if self.is_fullscreen {
            if self.state != CatState::Hidden {
                self.transition_to(CatState::Hidden);
            }
            return;
        }

        // State escalation handling based on strike level
        match self.state {
            CatState::Dragging => {}
            CatState::Hidden
            | CatState::HomeBase
            | CatState::Napping
            | CatState::Stretching
            | CatState::Greeting
            | CatState::LaserChase
            | CatState::ChasingTreat => match strike {
                StrikeLevel::Strike1 => self.begin_climb_to(CatState::Peeking),
                StrikeLevel::Strike2 => self.begin_climb_to(CatState::Patrolling),
                StrikeLevel::Strike3 => self.begin_climb_to(CatState::Alert),
                StrikeLevel::None => {}
            },
            CatState::ClimbingToLedge => match strike {
                StrikeLevel::Strike1 => {
                    if self.climb_target_state == CatState::Patrolling {
                        self.climb_target_state = CatState::Peeking;
                    }
                }
                StrikeLevel::Strike2 => {
                    if self.climb_target_state == CatState::Peeking {
                        self.climb_target_state = CatState::Patrolling;
                    }
                }
                StrikeLevel::Strike3 => self.climb_target_state = CatState::Alert,
                StrikeLevel::None => {
                    if self.taskbar_home_base {
                        self.start_falling();
                    } else {
                        self.start_confused_abort();
                    }
                }
            },
            CatState::Peeking => match strike {
                StrikeLevel::Strike2 => self.start_patrolling(),
                StrikeLevel::Strike3 => self.start_swat_escalation(),
                StrikeLevel::None => {
                    if !self.anchored_to_browser {
                        self.start_confused_abort();
                    }
                }
                _ => {}
            },
            CatState::Patrolling => match strike {
                StrikeLevel::Strike3 => self.start_swat_escalation(),
                StrikeLevel::None => self.start_confused_abort(),
                _ => {}
            },
            CatState::Alert | CatState::WalkingToTarget => {
                // If the user navigates away or closes the doomscroll tab before impact:
                if strike == StrikeLevel::None || telemetry.detector.matched_rule.is_none() {
                    self.start_confused_abort();
                }
            }
            CatState::SwatSequence => {
                // In swat sequence, if user escaped during Anticipate (before impact):
                if !self.swat_fired
                    && (strike == StrikeLevel::None || telemetry.detector.matched_rule.is_none())
                {
                    self.start_confused_abort();
                }
            }
            CatState::SmugExit | CatState::ConfusedAbort | CatState::Falling => {
                // Already completing exit animations
            }
        }
    }

    /// Frame tick (60 FPS when animating, 2 FPS HomeBase idle, 1 FPS napping):
    /// queries live window position, steps physics & animation.
    pub fn update(&mut self, dt: f32) -> FsmAction {
        if self.state == CatState::Hidden {
            return FsmAction::None;
        }

        let is_browser_perched = matches!(
            self.state,
            CatState::ClimbingToLedge
                | CatState::Peeking
                | CatState::Patrolling
                | CatState::Alert
                | CatState::WalkingToTarget
                | CatState::SwatSequence
                | CatState::SmugExit
                | CatState::ConfusedAbort
        ) || (self.state == CatState::Greeting && self.anchored_to_browser);

        // 1. Live window & focus verification (only while perched on a browser window)
        if is_browser_perched && !self.target_hwnd.0.is_null() {
            if let Some(rect) = get_valid_window_rect(self.target_hwnd) {
                let dx = (rect.left - self.last_window_rect.left) as f32;
                let dy = (rect.top - self.last_window_rect.top) as f32;
                let has_prev = self.last_window_rect.right > self.last_window_rect.left;
                self.last_window_rect = rect;

                if has_prev && self.state != CatState::Falling {
                    let speed = (dx * dx + dy * dy).sqrt() / dt.max(0.001);
                    if speed > RAPID_DRAG_SPEED_PX_PER_SEC {
                        // Violent window drag shakes the cat off the ledge
                        self.anchored_to_browser = false;
                        self.start_falling();
                    } else {
                        // Glue horizontally to gentle window drags without lag
                        self.animator.pos_x += dx;
                    }
                }

                // Alt+Tab guard: if user switched to another application
                // (ignore Kiri's own tray helper/menu and Windows taskbar/tray clicks)
                let fg = unsafe { GetForegroundWindow() };
                if fg != self.target_hwnd
                    && !crate::browser::is_tray_or_shell_foreground(fg)
                    && self.state != CatState::Falling
                    && self.state != CatState::ConfusedAbort
                {
                    self.anchored_to_browser = false;
                    if self.taskbar_home_base {
                        self.enter_home_base();
                        return FsmAction::None;
                    }
                    self.transition_to(CatState::Hidden);
                    return FsmAction::HideOverlay;
                }
            } else {
                // Browser window closed, minimized, cloaked, or off-screen
                self.anchored_to_browser = false;
                self.target_hwnd = HWND::default();
                self.start_falling();
            }
        }

        // 2. State-specific motion and animation update
        let mut action = if self.alert_sound_pending {
            self.alert_sound_pending = false;
            FsmAction::AlertSound
        } else {
            FsmAction::None
        };

        match self.state {
            CatState::Hidden => FsmAction::None,

            CatState::HomeBase => {
                self.update_home_base(dt);
                self.animator.update(dt);
                action
            }

            CatState::Napping => {
                self.align_to_taskbar_floor();
                self.animator.update(dt);
                action
            }

            CatState::Stretching => {
                self.align_to_taskbar_floor();
                self.animator.update(dt);
                if self.animator.is_finished {
                    self.transition_to(CatState::HomeBase);
                }
                action
            }

            CatState::Greeting => {
                if self.anchored_to_browser {
                    self.align_to_tab_bar_ledge();
                } else {
                    self.align_to_taskbar_floor();
                }
                self.animator.update(dt);
                self.greet_timer -= dt;
                if self.greet_timer <= 0.0 {
                    if self.anchored_to_browser {
                        self.transition_to(CatState::Peeking);
                        self.animator.play(AnimationClip::Idle);
                    } else if self.taskbar_home_base {
                        self.transition_to(CatState::HomeBase);
                    } else {
                        self.transition_to(CatState::Hidden);
                        action = FsmAction::HideOverlay;
                    }
                }
                action
            }

            CatState::Dragging => {
                self.animator.update(dt);
                action
            }

            CatState::LaserChase => {
                self.laser_remaining_secs -= dt;
                if self.laser_remaining_secs <= 0.0 {
                    self.laser_target = None;
                    if self.animator.pos_y < self.monitor_floor_y() - 4.0 {
                        self.start_falling();
                    } else if self.taskbar_home_base {
                        self.transition_to(CatState::HomeBase);
                    } else {
                        self.transition_to(CatState::Hidden);
                        action = FsmAction::HideOverlay;
                    }
                    return action;
                }

                if let Some((cursor_x, cursor_y)) = self.laser_target {
                    let sprite_w = SPRITE_CELL_SIZE * self.scale;
                    let feet_h = FEET_BOTTOM_Y * self.scale;
                    let cat_cx = self.animator.pos_x + sprite_w * 0.5;
                    let cat_cy = self.animator.pos_y + feet_h * 0.6;

                    let raw_dx = cursor_x - cat_cx;
                    let raw_dy = cursor_y - cat_cy;
                    let raw_dist = (raw_dx * raw_dx + raw_dy * raw_dy).sqrt();

                    // Chase right behind the cursor (stay ~16*scale px behind it so pointer remains unblocked)
                    let trail_dist = 16.0 * self.scale;
                    if raw_dist > trail_dist + 2.0 {
                        let desired_cx = cursor_x - (raw_dx / raw_dist) * trail_dist;
                        let desired_cy = cursor_y - (raw_dy / raw_dist) * trail_dist;
                        let desired_x = desired_cx - sprite_w * 0.5;
                        let desired_y = desired_cy - feet_h * 0.6;

                        let work = Self::query_work_area_for_point(
                            cursor_x.round() as i32,
                            cursor_y.round() as i32,
                        );
                        let margin = WORK_AREA_MARGIN_UNSCALED * self.scale;
                        let (clamped_x, clamped_y) = Self::clamp_point_to_rect(
                            desired_x,
                            desired_y,
                            sprite_w,
                            feet_h,
                            margin,
                            work,
                            true,
                        );

                        let dx = clamped_x - self.animator.pos_x;
                        let dy = clamped_y - self.animator.pos_y;
                        let dist = (dx * dx + dy * dy).sqrt();
                        if dist > 2.0 {
                            self.animator.play(AnimationClip::Walk);
                            if raw_dx.abs() > 1.0 {
                                self.animator.facing = if raw_dx >= 0.0 {
                                    FacingDirection::Right
                                } else {
                                    FacingDirection::Left
                                };
                            }
                            let speed = 280.0 * self.scale;
                            let step = speed * dt;
                            if dist <= step {
                                self.animator.pos_x = clamped_x;
                                self.animator.pos_y = clamped_y;
                            } else {
                                self.animator.pos_x += (dx / dist) * step;
                                self.animator.pos_y += (dy / dist) * step;
                            }
                        } else {
                            self.animator.play(AnimationClip::Idle);
                        }
                    } else {
                        if raw_dx.abs() > 2.0 {
                            self.animator.facing = if raw_dx >= 0.0 {
                                FacingDirection::Right
                            } else {
                                FacingDirection::Left
                            };
                        }
                        self.animator.play(AnimationClip::Idle);
                    }
                }
                self.animator.update(dt);
                action
            }

            CatState::ClimbingToLedge => {
                let (target_x, target_y) = self.compute_ledge_target();
                let dx = target_x - self.animator.pos_x;
                let dy = target_y - self.animator.pos_y;
                let dist = (dx * dx + dy * dy).sqrt();

                self.animator.play(AnimationClip::Walk);
                if dx.abs() > 1.0 {
                    self.animator.facing = if dx >= 0.0 {
                        FacingDirection::Right
                    } else {
                        FacingDirection::Left
                    };
                }

                let speed = 260.0 * self.scale;
                let step = speed * dt;
                if dist <= step + 2.0 {
                    self.animator.pos_x = target_x;
                    self.animator.pos_y = target_y;
                    match self.climb_target_state {
                        CatState::Patrolling => self.start_patrolling(),
                        CatState::Alert => self.start_swat_escalation(),
                        _ => self.start_peeking(),
                    }
                } else {
                    self.animator.pos_x += (dx / dist) * step;
                    self.animator.pos_y += (dy / dist) * step;
                    self.animator.update(dt);
                }
                action
            }

            CatState::ChasingTreat => {
                self.align_to_taskbar_floor();
                if let Some(target_x) = self.treat_target_x {
                    self.animator.play(AnimationClip::Walk);
                    let desired_x = target_x - (SPRITE_CELL_SIZE * self.scale) * 0.45;
                    let arrived = self.animator.steer_horizontal(desired_x, dt);
                    self.animator.update(dt);
                    if arrived {
                        self.treat_target_x = None;
                        self.greet_timer = 1.4;
                        self.transition_to(CatState::Greeting);
                        self.animator.play(AnimationClip::Purr);
                        action = FsmAction::TreatEaten;
                    }
                } else {
                    self.transition_to(CatState::HomeBase);
                }
                action
            }

            CatState::Peeking => {
                self.align_to_tab_bar_ledge();
                self.animator.update(dt);
                action
            }

            CatState::Patrolling => {
                self.align_to_tab_bar_ledge();
                self.update_patrol(dt);
                self.animator.update(dt);
                action
            }

            CatState::Alert => {
                self.align_to_tab_bar_ledge();
                self.animator.update(dt);
                if self.animator.is_finished {
                    self.transition_to(CatState::WalkingToTarget);
                }
                action
            }

            CatState::WalkingToTarget => {
                self.align_to_tab_bar_ledge();
                let target_x = self.calculate_swat_window_x();
                let arrived = self.animator.steer_horizontal(target_x, dt);
                self.animator.update(dt);

                if arrived {
                    self.transition_to(CatState::SwatSequence);
                }
                action
            }

            CatState::SwatSequence => {
                self.align_to_tab_bar_ledge();
                self.animator.update(dt);

                // Step through swat clip phases: WindUp -> Anticipate -> Impact -> FollowThrough
                match self.animator.current_clip {
                    AnimationClip::WindUp => {
                        if self.animator.is_finished {
                            self.animator.play(AnimationClip::Anticipate);
                        }
                    }
                    AnimationClip::Anticipate => {
                        if self.animator.is_finished {
                            self.animator.play(AnimationClip::Impact);
                            if !self.swat_fired {
                                self.swat_fired = true;
                                action = if self.is_pinned && !self.allow_close_pinned {
                                    FsmAction::NudgeOnly
                                } else {
                                    FsmAction::ExecuteSwat
                                };
                            }
                        }
                    }
                    AnimationClip::Impact => {
                        if self.animator.is_finished {
                            self.animator.play(AnimationClip::FollowThrough);
                        }
                    }
                    AnimationClip::FollowThrough => {
                        if self.animator.is_finished {
                            self.transition_to(CatState::SmugExit);
                        }
                    }
                    _ => {}
                }
                action
            }

            CatState::SmugExit => {
                self.align_to_tab_bar_ledge();
                self.animator.update(dt);

                if self.animator.current_clip == AnimationClip::SmugLick {
                    if self.animator.is_finished {
                        self.animator.play(AnimationClip::Walk);
                        // Steer toward nearest window edge to exit
                        let left_dist = (self.animator.pos_x - self.last_window_rect.left as f32).abs();
                        let right_dist = (self.last_window_rect.right as f32 - self.animator.pos_x).abs();
                        if left_dist < right_dist {
                            self.exit_target_x = (self.last_window_rect.left - (SPRITE_CELL_SIZE * self.scale) as i32) as f32;
                        } else {
                            self.exit_target_x = (self.last_window_rect.right + 20) as f32;
                        }
                    }
                } else if self.animator.current_clip == AnimationClip::Walk {
                    let arrived = self.animator.steer_horizontal(self.exit_target_x, dt);
                    if arrived {
                        if self.taskbar_home_base {
                            self.enter_home_base();
                        } else {
                            self.transition_to(CatState::Hidden);
                            action = FsmAction::HideOverlay;
                        }
                    }
                }
                action
            }

            CatState::ConfusedAbort => {
                self.align_to_tab_bar_ledge();
                self.animator.update(dt);

                if self.animator.current_clip == AnimationClip::Confused {
                    if self.animator.is_finished {
                        self.animator.play(AnimationClip::Walk);
                        // Walk toward right edge of browser
                        self.exit_target_x = (self.last_window_rect.right + 20) as f32;
                    }
                } else if self.animator.current_clip == AnimationClip::Walk {
                    let arrived = self.animator.steer_horizontal(self.exit_target_x, dt);
                    if arrived {
                        if self.taskbar_home_base {
                            self.enter_home_base();
                        } else {
                            self.transition_to(CatState::Hidden);
                            action = FsmAction::HideOverlay;
                        }
                    }
                }
                action
            }

            CatState::Falling => {
                if self.animator.current_clip == AnimationClip::LandingSquish {
                    self.animator.update(dt);
                    self.landing_squish_timer -= dt;
                    if self.landing_squish_timer <= 0.0 {
                        if self.drop_target_on_browser {
                            self.drop_target_on_browser = false;
                            self.drop_target_y = None;
                            self.anchored_to_browser = true;
                            self.transition_to(CatState::Peeking);
                            self.animator.play(AnimationClip::Idle);
                        } else {
                            self.drop_target_y = None;
                            if self.taskbar_home_base {
                                self.transition_to(CatState::HomeBase);
                            } else {
                                self.transition_to(CatState::Hidden);
                                action = FsmAction::HideOverlay;
                            }
                        }
                    }
                    return action;
                }

                self.vel_y += self.gravity * dt;
                self.animator.pos_y += self.vel_y * dt;
                self.animator.update(dt);

                // Stop at dropped browser ledge or active monitor's work-area bottom
                let floor_y = self
                    .drop_target_y
                    .unwrap_or_else(|| self.monitor_floor_y());

                if self.animator.pos_y >= floor_y {
                    self.animator.pos_y = floor_y;
                    self.vel_y = 0.0;
                    self.landing_squish_timer = 0.25;
                    self.animator.play(AnimationClip::LandingSquish);
                }
                action
            }
        };

        // Enforce strict active-monitor rcWork containment across states so Kiri never vanishes
        // off-screen or dips below the Windows taskbar.
        // Browser-perched states allow empty top sprite padding (-HEAD_TOP_EMPTY_Y * scale)
        // above work.top so larger scales sit cleanly on the search bar without clipping ears.
        if !matches!(self.state, CatState::Hidden) {
            let clamp_x = !matches!(self.state, CatState::SmugExit | CatState::ConfusedAbort);
            self.clamp_to_work_area_ext(clamp_x, is_browser_perched);
        }
        action
    }

    /// Queries the `rcWork` desktop rectangle (excluding taskbars) for the monitor containing `(x, y)`.
    pub fn query_work_area_for_point(x: i32, y: i32) -> RECT {
        unsafe {
            let hmon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(hmon, &mut info).as_bool()
                && info.rcWork.right > info.rcWork.left
                && info.rcWork.bottom > info.rcWork.top
            {
                return info.rcWork;
            }
        }
        Self::query_primary_work_area()
    }

    /// Queries the work-area bottom (`rcWork.bottom - FEET_BOTTOM_Y * scale`) of whichever monitor
    /// currently contains Kiri so her paws rest flush on the Windows taskbar edge.
    fn monitor_floor_y(&self) -> f32 {
        let work = Self::query_work_area_for_point(
            self.animator.pos_x.round() as i32,
            self.animator.pos_y.round() as i32,
        );
        let feet_h = FEET_BOTTOM_Y * self.scale;
        (work.bottom as f32 - feet_h).max(work.top as f32)
    }

    /// Pure coordinate clamper keeping Kiri's visual body strictly inside `work`.
    pub fn clamp_point_to_rect(
        x: f32,
        y: f32,
        sprite_w: f32,
        feet_h: f32,
        margin: f32,
        work: RECT,
        clamp_x: bool,
    ) -> (f32, f32) {
        Self::clamp_point_with_top(x, y, sprite_w, feet_h, 0.0, margin, work, clamp_x)
    }

    pub fn clamp_point_with_top(
        x: f32,
        y: f32,
        sprite_w: f32,
        feet_h: f32,
        top_empty_pad: f32,
        margin: f32,
        work: RECT,
        clamp_x: bool,
    ) -> (f32, f32) {
        let min_y = work.top as f32 - top_empty_pad;
        let max_y = (work.bottom as f32 - feet_h).max(min_y);
        let clamped_y = y.clamp(min_y, max_y);

        let clamped_x = if clamp_x {
            let min_x = (work.left as f32 + margin).min(work.right as f32 - sprite_w);
            let max_x = (work.right as f32 - sprite_w - margin).max(min_x);
            x.clamp(min_x, max_x)
        } else {
            x
        };
        (clamped_x, clamped_y)
    }

    /// Clamps Kiri's position inside the active monitor's `rcWork` bounds.
    pub fn clamp_to_work_area(&mut self, clamp_x: bool) {
        self.clamp_to_work_area_ext(clamp_x, false);
    }

    fn clamp_to_work_area_ext(&mut self, clamp_x: bool, allow_top_padding: bool) {
        let sprite_w = SPRITE_CELL_SIZE * self.scale;
        let feet_h = FEET_BOTTOM_Y * self.scale;
        let top_pad = if allow_top_padding {
            HEAD_TOP_EMPTY_Y * self.scale
        } else {
            0.0
        };
        let cx = (self.animator.pos_x + sprite_w * 0.5).round() as i32;
        let cy = (self.animator.pos_y + feet_h * 0.5).round() as i32;
        let work = Self::query_work_area_for_point(cx, cy);
        let margin = WORK_AREA_MARGIN_UNSCALED * self.scale;

        let (nx, ny) = Self::clamp_point_with_top(
            self.animator.pos_x,
            self.animator.pos_y,
            sprite_w,
            feet_h,
            top_pad,
            margin,
            work,
            clamp_x,
        );
        if (nx - self.animator.pos_x).abs() > 0.5 || (ny - self.animator.pos_y).abs() > 0.5 {
            log_debug(&format!(
                "clamped pos ({:.1},{:.1}) -> ({nx:.1},{ny:.1}) inside rcWork [{},{}..{},{}]",
                self.animator.pos_x,
                self.animator.pos_y,
                work.left,
                work.top,
                work.right,
                work.bottom
            ));
        }
        self.animator.pos_x = nx;
        self.animator.pos_y = ny;
    }

    /// Computes the exact screen X coordinate where the cat window must be placed
    /// so its paw tip strikes precisely at the active tab's X button center.
    pub fn calculate_swat_window_x(&self) -> f32 {
        if let Some(btn) = self.close_button_relative {
            let target_center_x = (self.last_window_rect.left + btn.rel_x + (btn.width / 2)) as f32;
            match self.animator.facing {
                FacingDirection::Right => target_center_x - (PAW_OFFSET_X * self.scale),
                FacingDirection::Left => {
                    target_center_x - ((SPRITE_CELL_SIZE - PAW_OFFSET_X) * self.scale)
                }
            }
        } else if self.tab_strip_orientation == Some(TabStripOrientation::Vertical) {
            // Vertical tabs: patrol to top-left toolbar area near tabs
            (self.last_window_rect.left + 80) as f32
        } else {
            // Pinned tabs or fallback: target near right edge of tab strip
            (self.last_window_rect.right - 100) as f32
        }
    }

    /// Computes exact top-left Y so Kiri's feet sit flush on the search/address bar or tab ledge
    /// across any sprite scale (`2x`..`6x`), keeping her visible ears inside `work.top`.
    pub fn compute_perch_y(
        win_top: i32,
        work: RECT,
        scale: f32,
        is_maximized: bool,
        orientation: Option<TabStripOrientation>,
        strip: Option<RelativeRect>,
        addr: Option<RelativeRect>,
    ) -> f32 {
        let feet_h = FEET_BOTTOM_Y * scale;
        let top_pad = HEAD_TOP_EMPTY_Y * scale;
        let min_perch_y = work.top as f32 - top_pad;
        let max_perch_y = (work.bottom as f32 - feet_h).max(min_perch_y);

        let raw_y = if orientation == Some(TabStripOrientation::Vertical) {
            if let Some(a) = addr {
                let addr_top = (win_top + a.rel_y) as f32;
                let addr_bottom = addr_top + a.height as f32;
                if !is_maximized && addr_top - feet_h >= min_perch_y {
                    addr_top - feet_h
                } else {
                    addr_bottom - feet_h
                }
            } else {
                let win_ledge = win_top as f32 - feet_h;
                if win_ledge >= min_perch_y {
                    win_ledge
                } else {
                    min_perch_y
                }
            }
        } else if let Some(a) = addr {
            let addr_top = (win_top + a.rel_y) as f32;
            let addr_bottom = addr_top + a.height as f32;
            if addr_top - feet_h >= min_perch_y {
                // Rest feet cleanly on top edge of the search bar pill
                addr_top - feet_h
            } else {
                // Maximized / tall scale (3x..5x): rest feet cleanly on bottom edge of search bar
                addr_bottom - feet_h
            }
        } else if let Some(s) = strip {
            let strip_top = (win_top + s.rel_y) as f32;
            let strip_bottom = strip_top + s.height as f32;
            if !is_maximized && strip_top - feet_h >= min_perch_y {
                strip_top - feet_h
            } else {
                // Estimated search bar divider when address rect wasn't cached yet
                let approx_search_bottom = strip_bottom + 36.0;
                if strip_bottom - feet_h >= min_perch_y {
                    strip_bottom - feet_h
                } else {
                    approx_search_bottom - feet_h
                }
            }
        } else {
            win_top.max(work.top) as f32 - top_pad
        };

        raw_y.clamp(min_perch_y, max_perch_y)
    }

    /// Computes the target `(x, y)` on top of the browser tab bar / search bar ledge.
    pub fn compute_ledge_target(&self) -> (f32, f32) {
        let work = Self::query_work_area_for_point(
            (self.last_window_rect.left + self.last_window_rect.right) / 2,
            self.last_window_rect.top,
        );

        let raw_x = if let Some(strip) = self.tab_strip_relative {
            (self.last_window_rect.left + strip.rel_x + 40) as f32
        } else {
            (self.last_window_rect.left + 100) as f32
        };

        let raw_y = Self::compute_perch_y(
            self.last_window_rect.top,
            work,
            self.scale,
            self.is_maximized,
            self.tab_strip_orientation,
            self.tab_strip_relative,
            self.address_bar_relative,
        );

        let margin = WORK_AREA_MARGIN_UNSCALED * self.scale;
        Self::clamp_point_with_top(
            raw_x,
            raw_y,
            SPRITE_CELL_SIZE * self.scale,
            FEET_BOTTOM_Y * self.scale,
            HEAD_TOP_EMPTY_Y * self.scale,
            margin,
            work,
            true,
        )
    }

    /// Aligns Y coordinate and perching ledge with the browser tab bar, clamped within active `rcWork`.
    pub fn align_to_tab_bar_ledge(&mut self) {
        let (_, y) = self.compute_ledge_target();
        self.animator.pos_y = y;
    }

    fn update_patrol(&mut self, dt: f32) {
        if self.tab_strip_orientation == Some(TabStripOrientation::Vertical) {
            self.patrol_left = (self.last_window_rect.left + 60) as f32;
            self.patrol_right = (self.last_window_rect.right - 120)
                .max(self.last_window_rect.left + 160) as f32;
        } else if let Some(strip) = self.tab_strip_relative {
            self.patrol_left = (self.last_window_rect.left + strip.rel_x + 20) as f32;
            self.patrol_right =
                ((self.last_window_rect.left + strip.rel_x + strip.width - 60) as f32).max(self.patrol_left + 100.0);
        } else {
            self.patrol_left = (self.last_window_rect.left + 50) as f32;
            self.patrol_right = (self.last_window_rect.right - 100) as f32;
        }

        self.patrol_timer += dt;

        // Alternate walking and brief pauses every 2.5 seconds
        if (self.patrol_timer as u32) % 4 == 0 {
            self.animator.play(AnimationClip::Idle);
        } else {
            self.animator.play(AnimationClip::Walk);
            let target = match self.patrol_direction {
                FacingDirection::Right => self.patrol_right,
                FacingDirection::Left => self.patrol_left,
            };

            let arrived = self.animator.steer_horizontal(target, dt);
            if arrived {
                self.patrol_direction = match self.patrol_direction {
                    FacingDirection::Right => FacingDirection::Left,
                    FacingDirection::Left => FacingDirection::Right,
                };
            }
        }
    }

    /// Starts walking smoothly across the screen up to the browser ledge instead of teleporting.
    fn begin_climb_to(&mut self, target_state: CatState) {
        if self.state == CatState::Hidden {
            let work = Self::query_primary_work_area();
            let sprite_size = SPRITE_CELL_SIZE * self.scale;
            let feet_h = FEET_BOTTOM_Y * self.scale;
            let margin = WORK_AREA_MARGIN_UNSCALED * self.scale;
            self.animator.pos_x =
                (work.right as f32 - sprite_size - 16.0 * self.scale).max(work.left as f32 + margin);
            self.animator.pos_y = (work.bottom as f32 - feet_h).max(work.top as f32);
        }
        self.climb_target_state = target_state;
        self.transition_to(CatState::ClimbingToLedge);
        self.animator.play(AnimationClip::Walk);
    }

    fn start_peeking(&mut self) {
        let (tx, ty) = self.compute_ledge_target();
        self.animator.pos_x = tx;
        self.animator.pos_y = ty;
        self.animator.facing = FacingDirection::Right;
        self.transition_to(CatState::Peeking);
        self.animator.play(AnimationClip::Idle);
    }

    fn start_patrolling(&mut self) {
        self.align_to_tab_bar_ledge();
        self.transition_to(CatState::Patrolling);
        self.animator.play(AnimationClip::Walk);
    }

    fn start_swat_escalation(&mut self) {
        self.align_to_tab_bar_ledge();
        self.transition_to(CatState::Alert);
        self.animator.play(AnimationClip::Alert);
        self.swat_fired = false;
        self.alert_sound_pending = true;
    }

    fn start_confused_abort(&mut self) {
        self.transition_to(CatState::ConfusedAbort);
        self.animator.play(AnimationClip::Confused);
    }

    fn start_falling(&mut self) {
        self.transition_to(CatState::Falling);
        self.animator.play(AnimationClip::Falling);
        self.vel_y = 50.0;
    }

    pub fn transition_to(&mut self, new_state: CatState) {
        self.state = new_state;
        match new_state {
            CatState::Hidden => {
                self.swat_fired = false;
                self.anchored_to_browser = false;
            }
            CatState::HomeBase => {
                self.swat_fired = false;
                self.anchored_to_browser = false;
                self.animator.play(AnimationClip::Idle);
                self.home_patrol_target_x = None;
                self.home_patrol_wait = 6.0;
            }
            CatState::Napping => {
                self.anchored_to_browser = false;
                self.animator.play(AnimationClip::Nap);
            }
            CatState::Stretching => {
                self.anchored_to_browser = false;
                self.animator.play(AnimationClip::Stretch);
            }
            CatState::Dragging => {
                self.anchored_to_browser = false;
                self.drop_target_y = None;
                self.drop_target_on_browser = false;
                self.animator.play(AnimationClip::Dangling);
            }
            CatState::LaserChase => {
                self.anchored_to_browser = false;
                self.animator.play(AnimationClip::Walk);
            }
            CatState::ChasingTreat => {
                self.anchored_to_browser = false;
                self.animator.play(AnimationClip::Walk);
            }
            CatState::WalkingToTarget => {
                self.animator.play(AnimationClip::Walk);
            }
            CatState::SwatSequence => {
                self.animator.play(AnimationClip::WindUp);
            }
            CatState::SmugExit => {
                self.animator.play(AnimationClip::SmugLick);
            }
            _ => {}
        }
    }

    /// Queries the primary monitor work area (excludes the Windows taskbar) via MonitorFromPoint/SPI_GETWORKAREA.
    pub fn query_primary_work_area() -> RECT {
        unsafe {
            let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(hmon, &mut info).as_bool()
                && info.rcWork.right > info.rcWork.left
                && info.rcWork.bottom > info.rcWork.top
            {
                return info.rcWork;
            }
        }
        let mut rect = RECT::default();
        let ok = unsafe {
            SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some(&mut rect as *mut RECT as *mut std::ffi::c_void),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
        };
        if ok.is_ok() && rect.right > rect.left && rect.bottom > rect.top {
            rect
        } else {
            RECT {
                left: 0,
                top: 0,
                right: 1280,
                bottom: 672,
            }
        }
    }

    /// Aligns Y so Kiri sits flush above the taskbar on her current monitor (`rcWork.bottom - sprite_height`).
    pub fn align_to_taskbar_floor(&mut self) {
        self.animator.pos_y = self.monitor_floor_y();
        self.clamp_to_work_area(true);
    }

    /// Places Kiri on the Windows taskbar near the system tray (Home Base mode).
    pub fn enter_home_base(&mut self) {
        let work = Self::query_primary_work_area();
        let sprite_size = SPRITE_CELL_SIZE * self.scale;
        let margin = WORK_AREA_MARGIN_UNSCALED * self.scale;
        let feet_h = FEET_BOTTOM_Y * self.scale;
        self.target_hwnd = HWND::default();
        self.animator.pos_x =
            (work.right as f32 - sprite_size - 16.0 * self.scale).max(work.left as f32 + margin);
        self.animator.pos_y = (work.bottom as f32 - feet_h).max(work.top as f32);
        self.animator.facing = FacingDirection::Left;
        self.transition_to(CatState::HomeBase);
        self.clamp_to_work_area(true);
        log_debug(&format!(
            "enter_home_base at ({:.1},{:.1}) rcWork [{},{}..{},{}] scale={}",
            self.animator.pos_x,
            self.animator.pos_y,
            work.left,
            work.top,
            work.right,
            work.bottom,
            self.scale
        ));
    }

    /// Teleports Kiri cleanly into the visible bottom-right corner above the taskbar and waves.
    pub fn summon_to_taskbar(&mut self) {
        self.enter_home_base();
        self.greet_timer = 1.2;
        self.transition_to(CatState::Greeting);
        self.animator.play(AnimationClip::Wave);
    }

    /// Dynamically updates sprite scale and keeps Kiri strictly inside `rcWork`.
    pub fn set_scale(&mut self, new_scale: u32) {
        let new_scale_f = new_scale.clamp(1, 6) as f32;
        let old_floor = self.monitor_floor_y();
        let was_on_floor = (self.animator.pos_y - old_floor).abs() <= 4.0 * self.scale;

        self.scale = new_scale_f;
        self.animator.scale = new_scale_f;
        self.animator.max_walk_speed = 120.0 * new_scale_f;
        self.animator.arrival_radius = 28.0 * new_scale_f;
        self.gravity = 1200.0 * new_scale_f;
        self.drag_offset_x = 16.0 * new_scale_f;
        self.drag_offset_y = 16.0 * new_scale_f;

        if was_on_floor
            || matches!(
                self.state,
                CatState::HomeBase | CatState::Napping | CatState::Stretching
            )
        {
            self.align_to_taskbar_floor();
        } else if matches!(
            self.state,
            CatState::Peeking | CatState::Patrolling | CatState::Alert | CatState::WalkingToTarget
        ) {
            self.align_to_tab_bar_ledge();
            self.clamp_to_work_area_ext(true, true);
        } else {
            self.clamp_to_work_area(true);
        }
    }

    fn update_home_base(&mut self, dt: f32) {
        self.align_to_taskbar_floor();
        let work = Self::query_work_area_for_point(
            self.animator.pos_x.round() as i32,
            self.animator.pos_y.round() as i32,
        );
        let margin = WORK_AREA_MARGIN_UNSCALED * self.scale;
        let min_x = (work.left as f32 + margin).min(work.right as f32 - SPRITE_CELL_SIZE * self.scale);
        let max_x = ((work.right as f32) - (SPRITE_CELL_SIZE * self.scale) - 16.0 * self.scale)
            .max(min_x + 40.0)
            .min(work.right as f32 - SPRITE_CELL_SIZE * self.scale - margin);

        if let Some(target_x) = self.home_patrol_target_x {
            self.animator.play(AnimationClip::Walk);
            let arrived = self.animator.steer_horizontal(target_x, dt);
            if arrived {
                self.home_patrol_target_x = None;
                self.home_patrol_wait = 8.0;
                self.animator.play(AnimationClip::Idle);
            }
        } else {
            self.animator.play(AnimationClip::Idle);
            self.home_patrol_wait -= dt;
            if self.home_patrol_wait <= 0.0 {
                // Occasional gentle stroll along the right third of the taskbar
                let home_right = max_x;
                let home_left = (max_x - 160.0 * self.scale).max(min_x);
                let next_x = if (self.animator.pos_x - home_right).abs() < 24.0 {
                    home_left
                } else {
                    home_right
                };
                self.home_patrol_target_x = Some(next_x);
            }
        }
    }

    /// Whether `WS_EX_TRANSPARENT` should bypass hit-testing (only during SwatSequence).
    pub fn should_be_click_through(&self) -> bool {
        matches!(self.state, CatState::SwatSequence)
    }

    /// Adaptive frame timer interval to guarantee near-0% CPU when resting on taskbar.
    pub fn recommended_timer_ms(&self) -> u32 {
        match self.state {
            CatState::Hidden => 500,
            CatState::Napping => 1000,
            CatState::HomeBase if self.home_patrol_target_x.is_none() => 500,
            _ => 16,
        }
    }

    /// Single-click poke interaction.
    pub fn trigger_poke(&mut self) {
        match self.state {
            CatState::Napping => {
                self.transition_to(CatState::Stretching);
            }
            CatState::Dragging | CatState::SwatSequence => {}
            _ => {
                self.greet_timer = 0.9;
                self.transition_to(CatState::Greeting);
                self.animator.play(AnimationClip::Wave);
            }
        }
    }

    /// Cursor rub / petting interaction. Grants Mercy Bribe if patrolling or pre-impact swatting.
    pub fn trigger_pet(&mut self, now: Instant) -> Option<FsmAction> {
        if matches!(
            self.state,
            CatState::Patrolling | CatState::Alert | CatState::WalkingToTarget | CatState::SwatSequence
        ) && !self.swat_fired
        {
            let cooldown_ok = match self.mercy_cooldown_until {
                Some(until) => now >= until,
                None => true,
            };
            if cooldown_ok {
                self.mercy_cooldown_until = Some(now + Duration::from_secs(self.mercy_cooldown_secs));
                self.anchored_to_browser = false;
                self.greet_timer = 1.6;
                self.transition_to(CatState::Greeting);
                self.animator.play(AnimationClip::Purr);
                return Some(FsmAction::MercyBribeGranted);
            }
        }

        match self.state {
            CatState::Dragging => {}
            _ => {
                self.greet_timer = 1.4;
                self.transition_to(CatState::Greeting);
                self.animator.play(AnimationClip::Purr);
            }
        }
        None
    }

    /// Begins a user drag-and-drop pick-up at screen coordinates `(cursor_x, cursor_y)`.
    pub fn start_drag(&mut self, cursor_x: i32, cursor_y: i32) {
        self.drag_offset_x = cursor_x as f32 - self.animator.pos_x;
        self.drag_offset_y = cursor_y as f32 - self.animator.pos_y;
        self.transition_to(CatState::Dragging);
    }

    /// Moves dangling Kiri while dragged by the user cursor (clamped to monitor `rcWork`).
    pub fn drag_to(&mut self, cursor_x: i32, cursor_y: i32) {
        if self.state != CatState::Dragging {
            return;
        }
        let next_x = cursor_x as f32 - self.drag_offset_x;
        let dx = next_x - self.animator.pos_x;
        if dx.abs() > 1.5 {
            self.animator.facing = if dx > 0.0 {
                FacingDirection::Right
            } else {
                FacingDirection::Left
            };
        }
        self.animator.pos_x = next_x;
        self.animator.pos_y = cursor_y as f32 - self.drag_offset_y;
        self.clamp_to_work_area(true);
    }

    /// Releases Kiri from drag, optionally landing on top of a visible browser window.
    pub fn drop_at(&mut self, browser_hwnd: HWND, browser_rect: Option<RECT>) {
        if self.state != CatState::Dragging {
            return;
        }
        let sprite_size = SPRITE_CELL_SIZE * self.scale;
        let feet_h = FEET_BOTTOM_Y * self.scale;
        let cat_center_x = self.animator.pos_x + sprite_size * 0.5;
        let cat_bottom_y = self.animator.pos_y + feet_h;

        if let Some(rect) = browser_rect {
            let work = Self::query_work_area_for_point(
                (rect.left + rect.right) / 2,
                (rect.top + rect.bottom) / 2,
            );
            let ledge_y = (rect.top as f32 - feet_h).max(work.top as f32);
            let within_x = cat_center_x >= rect.left as f32 && cat_center_x <= rect.right as f32;
            let above_or_near_ledge = cat_bottom_y <= (rect.top as f32 + 48.0 * self.scale);
            if within_x && above_or_near_ledge {
                self.target_hwnd = browser_hwnd;
                self.last_window_rect = rect;
                self.drop_target_y = Some(ledge_y);
                self.drop_target_on_browser = true;
                self.start_falling();
                return;
            }
        }

        self.target_hwnd = HWND::default();
        self.drop_target_y = None;
        self.drop_target_on_browser = false;
        self.start_falling();
    }

    /// Puts Kiri to sleep on the taskbar when user goes AFK.
    pub fn start_nap(&mut self) {
        if matches!(self.state, CatState::HomeBase | CatState::Greeting) {
            self.align_to_taskbar_floor();
            self.transition_to(CatState::Napping);
        }
    }

    /// Wakes Kiri up from AFK nap with a stretch.
    pub fn wake_from_nap(&mut self) {
        if self.state == CatState::Napping {
            self.transition_to(CatState::Stretching);
        }
    }

    /// Starts the 30s 2D Laser Pointer cursor-chase mini-game across the entire screen.
    pub fn start_laser(&mut self, duration_secs: f32) {
        if self.state == CatState::Hidden {
            self.enter_home_base();
        }
        self.laser_remaining_secs = duration_secs.max(1.0);
        self.transition_to(CatState::LaserChase);
    }

    /// Updates 2D cursor target `(x, y)` during LaserChase.
    pub fn set_laser_cursor_pos(&mut self, cursor_x: f32, cursor_y: f32) {
        self.laser_target = Some((cursor_x, cursor_y));
    }

    /// Sends Kiri sprinting to a dropped Fish Treat X on the taskbar.
    pub fn chase_treat(&mut self, treat_x: f32) {
        if !matches!(self.state, CatState::Dragging | CatState::SwatSequence) {
            self.align_to_taskbar_floor();
            self.treat_target_x = Some(treat_x);
            self.transition_to(CatState::ChasingTreat);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_swat_paw_offset_math() {
        let mut fsm = CatFsm::new(2);
        fsm.last_window_rect = RECT {
            left: 100,
            top: 50,
            right: 1000,
            bottom: 800,
        };
        fsm.close_button_relative = Some(RelativeRect {
            rel_x: 500,
            rel_y: 20,
            width: 16,
            height: 16,
        });

        // Facing right: target_x should be center_x (100 + 500 + 8 = 608) - (26 * 2 = 52) = 556
        fsm.animator.facing = FacingDirection::Right;
        let swat_x = fsm.calculate_swat_window_x();
        assert_eq!(swat_x, 556.0);

        // Facing left: target_x should be 608 - ((32 - 26) * 2 = 12) = 596
        fsm.animator.facing = FacingDirection::Left;
        let swat_x_left = fsm.calculate_swat_window_x();
        assert_eq!(swat_x_left, 596.0);
    }

    #[test]
    fn test_strike_escalation_transitions() {
        let mut fsm = CatFsm::new(2);
        assert_eq!(fsm.state, CatState::Hidden);

        let mut telemetry = BrowserTelemetry {
            hwnd: 0,
            process_name: "chrome.exe".to_string(),
            current_url: None,
            normalized_url: Some("youtube.com/shorts/test".to_string()),
            matched_rule: Some("youtube.com/shorts/".to_string()),
            is_maximized: true,
            is_fullscreen: false,
            tab_strip_relative: Some(RelativeRect {
                rel_x: 30,
                rel_y: 7,
                width: 800,
                height: 40,
            }),
            tab_strip_orientation: None,
            address_bar_relative: None,
            close_button_relative: Some(RelativeRect {
                rel_x: 400,
                rel_y: 18,
                width: 16,
                height: 16,
            }),
            is_pinned: false,
            detector: crate::detector::DetectorStatus {
                current_strike: StrikeLevel::Strike1,
                swipe_count: 2,
                dwell_secs: 15.0,
                matched_rule: Some("youtube.com/shorts/".to_string()),
                strike_changed: true,
                cooled_down: false,
            },
        };

        // Strike 1 -> walks smoothly up toward browser ledge (ClimbingToLedge), then Peeking
        fsm.apply_telemetry(&telemetry);
        assert_eq!(fsm.state, CatState::ClimbingToLedge);

        for _ in 0..450 {
            let _ = fsm.update(0.016);
            if fsm.state != CatState::ClimbingToLedge {
                break;
            }
        }
        assert_eq!(fsm.state, CatState::Peeking);

        // Strike 2 -> Patrolling
        telemetry.detector.current_strike = StrikeLevel::Strike2;
        fsm.apply_telemetry(&telemetry);
        assert_eq!(fsm.state, CatState::Patrolling);

        // Strike 3 -> Alert
        telemetry.detector.current_strike = StrikeLevel::Strike3;
        fsm.apply_telemetry(&telemetry);
        assert_eq!(fsm.state, CatState::Alert);
    }

    #[test]
    fn test_2d_laser_chase_moves_across_entire_screen() {
        let mut fsm = CatFsm::new(3);
        fsm.enter_home_base();
        let start_y = fsm.animator.pos_y;
        fsm.start_laser(30.0);
        assert_eq!(fsm.state, CatState::LaserChase);

        // Aim cursor near top-left of screen well above the taskbar
        fsm.set_laser_cursor_pos(120.0, 140.0);
        for _ in 0..30 {
            let _ = fsm.update(0.016);
        }
        assert!(fsm.animator.pos_y < start_y - 100.0);
    }

    #[test]
    fn test_search_bar_perch_at_multiple_sizes() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032,
        };
        let addr = RelativeRect {
            rel_x: 120,
            rel_y: 46,
            width: 1200,
            height: 36,
        };
        let strip = RelativeRect {
            rel_x: 30,
            rel_y: 4,
            width: 1400,
            height: 40,
        };

        // At 3x & 4x maximized, feet sit right on addr_bottom (82px) with ears visible above work.top
        for scale in [2.0, 3.0, 4.0] {
            let y = CatFsm::compute_perch_y(0, work, scale, true, None, Some(strip), Some(addr));
            assert!(
                y + HEAD_TOP_EMPTY_Y * scale >= work.top as f32,
                "ears clipped off top at scale {scale}"
            );
            let feet_y = y + FEET_BOTTOM_Y * scale;
            assert!(
                feet_y >= 46.0 && feet_y <= 84.0,
                "feet_y={feet_y} missed search bar at scale {scale}"
            );
        }
    }

    #[test]
    fn test_swat_sequence_progression() {
        let mut fsm = CatFsm::new(2);
        fsm.transition_to(CatState::SwatSequence);
        assert_eq!(fsm.animator.current_clip, AnimationClip::WindUp);

        // Advance past WindUp (120ms)
        fsm.animator.update(0.130);
        let action = fsm.update(0.016);
        assert_eq!(action, FsmAction::None);
        assert_eq!(fsm.animator.current_clip, AnimationClip::Anticipate);

        // Advance past Anticipate (180ms) -> triggers Impact and ExecuteSwat!
        fsm.animator.update(0.190);
        let action = fsm.update(0.016);
        assert_eq!(action, FsmAction::ExecuteSwat);
        assert_eq!(fsm.animator.current_clip, AnimationClip::Impact);

        // Advance past Impact (80ms)
        fsm.animator.update(0.090);
        let action = fsm.update(0.016);
        assert_eq!(action, FsmAction::None);
        assert_eq!(fsm.animator.current_clip, AnimationClip::FollowThrough);

        // Advance past FollowThrough (220ms) -> SmugExit
        fsm.animator.update(0.230);
        let action = fsm.update(0.016);
        assert_eq!(action, FsmAction::None);
        assert_eq!(fsm.state, CatState::SmugExit);
    }

    #[test]
    fn test_pinned_tab_nudge_guard() {
        let mut fsm = CatFsm::new(2);
        fsm.is_pinned = true;
        fsm.allow_close_pinned = false;
        fsm.transition_to(CatState::SwatSequence);

        fsm.animator.update(0.130);
        let _ = fsm.update(0.016);
        fsm.animator.update(0.190);
        let action = fsm.update(0.016);
        assert_eq!(action, FsmAction::NudgeOnly);
    }

    #[test]
    fn test_home_base_and_adaptive_timer_and_click_through() {
        let mut fsm = CatFsm::new(2);
        fsm.enter_home_base();
        assert_eq!(fsm.state, CatState::HomeBase);
        assert!(!fsm.should_be_click_through());
        assert_eq!(fsm.recommended_timer_ms(), 500);

        fsm.start_nap();
        assert_eq!(fsm.state, CatState::Napping);
        assert_eq!(fsm.recommended_timer_ms(), 1000);

        fsm.wake_from_nap();
        assert_eq!(fsm.state, CatState::Stretching);
        assert_eq!(fsm.recommended_timer_ms(), 16);

        fsm.transition_to(CatState::SwatSequence);
        assert!(fsm.should_be_click_through());
        assert_eq!(fsm.recommended_timer_ms(), 16);
    }

    #[test]
    fn test_mercy_bribe_and_cooldown() {
        let mut fsm = CatFsm::new(2);
        fsm.transition_to(CatState::Patrolling);
        let now = Instant::now();

        let res = fsm.trigger_pet(now);
        assert_eq!(res, Some(FsmAction::MercyBribeGranted));
        assert_eq!(fsm.state, CatState::Greeting);

        // Cooldown prevents an immediate second bribe during patrolling
        fsm.transition_to(CatState::Patrolling);
        let res2 = fsm.trigger_pet(now + Duration::from_secs(10));
        assert_eq!(res2, None);
    }

    #[test]
    fn test_drag_and_drop_onto_browser_vs_floor() {
        let mut fsm = CatFsm::new(2);
        fsm.enter_home_base();
        fsm.animator.pos_x = 400.0;
        fsm.animator.pos_y = 600.0;

        fsm.start_drag(420, 620);
        assert_eq!(fsm.state, CatState::Dragging);
        assert_eq!(fsm.animator.current_clip, AnimationClip::Dangling);

        // Drag above browser ledge
        let browser = RECT {
            left: 100,
            top: 200,
            right: 900,
            bottom: 800,
        };
        fsm.drag_to(500, 150);
        fsm.drop_at(HWND(0x1234 as *mut _), Some(browser));
        assert_eq!(fsm.state, CatState::Falling);
        assert!(fsm.drop_target_on_browser);
        assert!(fsm.drop_target_y.is_some());
    }

    #[test]
    fn test_clamp_within_work_area() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032,
        };
        // Large 4x sprite: width=128, feet_h=100, margin=16
        let (x, y) = CatFsm::clamp_point_to_rect(2500.0, 1080.0, 128.0, 100.0, 16.0, work, true);
        assert_eq!(x, 1920.0 - 128.0 - 16.0);
        assert_eq!(y, 1032.0 - 100.0);

        let (x2, y2) = CatFsm::clamp_point_to_rect(-32000.0, -50.0, 128.0, 100.0, 16.0, work, true);
        assert_eq!(x2, 16.0);
        assert_eq!(y2, 0.0);
    }
}
