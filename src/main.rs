#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetCursorPos, GetMessageW, PostQuitMessage, TranslateMessage, MSG,
};

use kiri::audio;
use kiri::browser;
use kiri::bubble::SpeechBubbleOverlay;
use kiri::cat_fsm::{CatFsm, CatState, FsmAction, SPRITE_CELL_SIZE};
use kiri::closer::CloseResult;
use kiri::config::{ActionMode, AppConfig};
use kiri::hygiene::{register_snooze_hotkey, unregister_snooze_hotkey, SingleInstanceGuard, SnoozeTimer};
use kiri::input::{GestureEvent, GestureRecognizer};
use kiri::logger;
use kiri::overlay::{CatOverlay, OverlayMouseMsg};
use kiri::pomodoro::{FishTreatOverlay, PomodoroGuard, PomodoroTick};
use kiri::sprite::{SpriteBank, SpritePalette};
use kiri::system_monitor::{SystemAlert, SystemMonitor};
use kiri::tray::{open_settings_app, TrayAction, TrayClick, TrayManager};
use kiri::watcher::{spawn_watcher_thread, WatcherCommand, WatcherEvent};

fn effective_scale(user_scale: u32, hwnd: HWND) -> u32 {
    let base = user_scale.clamp(2, 5);
    if hwnd.0.is_null() {
        return base;
    }
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi >= 192 {
        (base + 1).min(6)
    } else {
        base
    }
}

fn toggle_snooze(
    snooze: &mut SnoozeTimer,
    overlay: &mut CatOverlay,
    bubble: &mut Option<SpeechBubbleOverlay>,
    treat: &mut Option<FishTreatOverlay>,
    fsm: &mut CatFsm,
    config: &AppConfig,
    cmd_tx: &std::sync::mpsc::Sender<WatcherCommand>,
) {
    let now_snoozed = snooze.toggle();
    let _ = cmd_tx.send(WatcherCommand::SetSnoozed(now_snoozed));
    if now_snoozed {
        overlay.start_snooze_timer(15 * 60 * 1000);
        if let Some(b) = bubble.as_mut() {
            b.hide();
        }
        if let Some(t) = treat.as_mut() {
            t.hide();
        }
        if fsm.state != CatState::Hidden {
            fsm.transition_to(CatState::Hidden);
            overlay.hide();
            overlay.stop_frame_timer();
        }
        logger::log_info("Snooze enabled for 15 minutes");
    } else {
        overlay.stop_snooze_timer();
        if config.companion.taskbar_home_base {
            fsm.enter_home_base();
            overlay.set_click_through(false);
            overlay.set_frame_interval_ms(fsm.recommended_timer_ms());
            overlay.show();
            overlay.start_frame_timer();
        }
        logger::log_info("Snooze disabled; patrolling resumed");
    }
}

fn show_bubble(
    bubble: &mut Option<SpeechBubbleOverlay>,
    fsm: &CatFsm,
    scale: u32,
    text: &str,
    duration_secs: f32,
) {
    if let Some(b) = bubble.as_mut() {
        let (cx, cy) = fsm.animator.screen_coords();
        let cat_w = (SPRITE_CELL_SIZE * scale as f32) as i32;
        b.show_text(cx, cy, cat_w, scale, text, duration_secs);
    }
}

fn pick_poke_quote(quotes: &[String], quote_idx: &mut usize) -> String {
    if quotes.is_empty() {
        return "Meow!".to_string();
    }
    let idx = *quote_idx % quotes.len();
    *quote_idx = idx + 1;
    quotes[idx].clone()
}

fn spawn_taskbar_treat(treat: &mut Option<FishTreatOverlay>, fsm: &mut CatFsm, scale: u32) {
    let work = CatFsm::query_primary_work_area();
    let treat_x = work.left + ((work.right - work.left) / 2);
    if let Some(t) = treat.as_mut() {
        t.spawn_on_taskbar(treat_x, work.bottom, scale);
    }
    fsm.chase_treat(treat_x as f32);
}

fn render_current_frame(overlay: &mut CatOverlay, sprite_bank: &SpriteBank, fsm: &CatFsm) {
    if fsm.state == CatState::Hidden {
        return;
    }
    let pixels = sprite_bank.get_frame(fsm.animator.frame_index, fsm.animator.facing);
    let (screen_x, screen_y) = fsm.animator.screen_coords();
    overlay.update_frame(screen_x, screen_y, pixels);
}

fn apply_live_scale(
    desired_scale: u32,
    current_scale: &mut u32,
    palette: SpritePalette,
    skin_name: &str,
    sprite_bank: &mut SpriteBank,
    overlay: &mut CatOverlay,
    fsm: &mut CatFsm,
) {
    let clamped = desired_scale.clamp(2, 6);
    if *current_scale == clamped {
        return;
    }
    *current_scale = clamped;
    *sprite_bank = SpriteBank::load(*current_scale, palette, skin_name);
    overlay.resize(sprite_bank.width(), sprite_bank.height());
    fsm.set_scale(*current_scale);
    if fsm.state != CatState::Hidden && overlay.is_visible {
        render_current_frame(overlay, sprite_bank, fsm);
        overlay.reassert_topmost();
    }
}

fn summon_cat(
    fsm: &mut CatFsm,
    overlay: &mut CatOverlay,
    sprite_bank: &SpriteBank,
    bubble: &mut Option<SpeechBubbleOverlay>,
    current_scale: u32,
    snooze: &mut SnoozeTimer,
    cmd_tx: &std::sync::mpsc::Sender<WatcherCommand>,
) {
    if snooze.is_active() {
        snooze.toggle();
        overlay.stop_snooze_timer();
        let _ = cmd_tx.send(WatcherCommand::SetSnoozed(false));
    }
    fsm.summon_to_taskbar();
    overlay.set_click_through(false);
    overlay.set_frame_interval_ms(fsm.recommended_timer_ms());
    overlay.show();
    render_current_frame(overlay, sprite_bank, fsm);
    overlay.reassert_topmost();
    overlay.start_frame_timer();
    show_bubble(bubble, fsm, current_scale, "Meow!", 2.0);
}

fn handle_gesture_event(
    ev: GestureEvent,
    down_origin: (i32, i32),
    now: Instant,
    fsm: &mut CatFsm,
    overlay: &mut CatOverlay,
    bubble: &mut Option<SpeechBubbleOverlay>,
    sprite_bank: &SpriteBank,
    config: &AppConfig,
    current_scale: u32,
    quote_idx: &mut usize,
    cmd_tx: &std::sync::mpsc::Sender<WatcherCommand>,
) {
    match ev {
        GestureEvent::Poke => {
            fsm.trigger_poke();
            audio::play_meow(config.sound_enabled);
            let quote = pick_poke_quote(&config.companion.custom_quotes, quote_idx);
            show_bubble(bubble, fsm, current_scale, &quote, 2.5);
            overlay.set_frame_interval_ms(16);
        }
        GestureEvent::Pet => {
            if let Some(FsmAction::MercyBribeGranted) = fsm.trigger_pet(now) {
                let _ = cmd_tx.send(WatcherCommand::GrantMercy(config.companion.mercy_bribe_secs));
                audio::play_meow(config.sound_enabled);
                show_bubble(bubble, fsm, current_scale, "2 mins... purr", 3.0);
            } else {
                show_bubble(bubble, fsm, current_scale, "Purr \u{2665}", 2.2);
            }
            overlay.set_frame_interval_ms(16);
        }
        GestureEvent::DragMove { screen_x, screen_y } => {
            if fsm.state != CatState::Dragging {
                fsm.start_drag(down_origin.0, down_origin.1);
                if let Some(b) = bubble.as_mut() {
                    b.hide();
                }
                overlay.set_frame_interval_ms(16);
            }
            fsm.drag_to(screen_x, screen_y);
            render_current_frame(overlay, sprite_bank, fsm);
        }
        GestureEvent::Drop { .. } => {
            if let Some(info) = browser::get_foreground_browser_info() {
                let r = RECT {
                    left: info.window_rect.left,
                    top: info.window_rect.top,
                    right: info.window_rect.right,
                    bottom: info.window_rect.bottom,
                };
                fsm.drop_at(info.hwnd, Some(r));
            } else {
                fsm.drop_at(HWND::default(), None);
            }
            overlay.set_frame_interval_ms(16);
        }
        GestureEvent::ContextMenu { .. } => {
            open_settings_app();
        }
    }
}

fn reload_from_disk(
    config: &mut AppConfig,
    palette: &mut SpritePalette,
    current_scale: &mut u32,
    sprite_bank: &mut SpriteBank,
    overlay: &mut CatOverlay,
    bubble: &mut Option<SpeechBubbleOverlay>,
    fsm: &mut CatFsm,
    snooze: &mut SnoozeTimer,
    cmd_tx: &std::sync::mpsc::Sender<WatcherCommand>,
) {
    let loaded = AppConfig::load_or_create();
    logger::set_debug_enabled(loaded.companion.debug_logging);
    let new_pal = SpritePalette::from_name(&loaded.companion.palette);
    let new_scale = effective_scale(loaded.companion.scale, fsm.target_hwnd);

    let skin_or_pal_changed = new_pal != *palette
        || loaded.companion.active_skin != config.companion.active_skin;

    *config = loaded;
    *palette = new_pal;
    fsm.allow_close_pinned = config.detector.allow_close_pinned;
    fsm.taskbar_home_base = config.companion.taskbar_home_base;
    fsm.mercy_bribe_secs = config.companion.mercy_bribe_secs;
    fsm.mercy_cooldown_secs = config.companion.mercy_cooldown_secs;
    let _ = cmd_tx.send(WatcherCommand::UpdateConfig(config.detector.clone()));

    if new_scale != *current_scale {
        apply_live_scale(
            new_scale,
            current_scale,
            *palette,
            &config.companion.active_skin,
            sprite_bank,
            overlay,
            fsm,
        );
    } else if skin_or_pal_changed {
        *sprite_bank = SpriteBank::load(*current_scale, *palette, &config.companion.active_skin);
        render_current_frame(overlay, sprite_bank, fsm);
    }

    if config.companion.taskbar_home_base && !snooze.is_active() && fsm.state == CatState::Hidden {
        fsm.enter_home_base();
        overlay.set_click_through(false);
        overlay.set_frame_interval_ms(fsm.recommended_timer_ms());
        overlay.show();
        render_current_frame(overlay, sprite_bank, fsm);
        overlay.start_frame_timer();
    } else if !config.companion.taskbar_home_base
        && matches!(
            fsm.state,
            CatState::HomeBase
                | CatState::Napping
                | CatState::Stretching
                | CatState::LaserChase
                | CatState::ChasingTreat
        )
    {
        fsm.transition_to(CatState::Hidden);
        if let Some(b) = bubble.as_mut() {
            b.hide();
        }
        overlay.hide();
        overlay.stop_frame_timer();
    }
}

fn main() {
    let _instance_guard = match SingleInstanceGuard::acquire() {
        Some(g) => g,
        None => return,
    };

    logger::init();
    let mut config = AppConfig::load_or_create();
    logger::set_debug_enabled(config.companion.debug_logging);

    let mut current_scale = effective_scale(config.companion.scale, HWND::default());
    let mut palette = SpritePalette::from_name(&config.companion.palette);
    let mut sprite_bank = SpriteBank::load(current_scale, palette, &config.companion.active_skin);
    let mut overlay = match CatOverlay::new(sprite_bank.width(), sprite_bank.height()) {
        Ok(ov) => ov,
        Err(e) => {
            logger::log_error(&format!("Failed to initialize transparent layered overlay: {e}"));
            return;
        }
    };

    let mut bubble = SpeechBubbleOverlay::new().ok();
    let mut treat = FishTreatOverlay::new().ok();

    let tray = TrayManager::new();
    if !register_snooze_hotkey(overlay.hwnd) {
        logger::log_warn("Could not register Ctrl+Shift+Alt+K global hotkey (already in use)");
    }

    let (cmd_tx, cmd_rx) = channel();
    let (event_tx, event_rx) = channel();
    let _watcher_handle = spawn_watcher_thread(
        config.detector.clone(),
        cmd_rx,
        event_tx,
        overlay.hwnd.0 as isize,
    );

    let mut fsm = CatFsm::new(current_scale);
    fsm.allow_close_pinned = config.detector.allow_close_pinned;
    fsm.taskbar_home_base = config.companion.taskbar_home_base;
    fsm.mercy_bribe_secs = config.companion.mercy_bribe_secs;
    fsm.mercy_cooldown_secs = config.companion.mercy_cooldown_secs;

    let mut gestures = GestureRecognizer::new();
    let mut sys_monitor = SystemMonitor::new();
    let mut pomodoro = PomodoroGuard::new();
    let mut snooze = SnoozeTimer::default();
    let mut last_tick = Instant::now();
    let mut last_topmost_assert = Instant::now();
    let mut hidden_for_fullscreen = false;
    let mut quote_idx: usize = 0;

    if config.companion.taskbar_home_base {
        fsm.enter_home_base();
        overlay.set_click_through(false);
        overlay.set_frame_interval_ms(fsm.recommended_timer_ms());
        overlay.show();
        render_current_frame(&mut overlay, &sprite_bank, &fsm);
        overlay.start_frame_timer();
    }

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);

            let now = Instant::now();

            // 1. Drain mouse events cleanly; ensure immediate 16ms polling on LMB down so drag never sticks
            for mouse_msg in CatOverlay::drain_mouse_events() {
                if matches!(mouse_msg, OverlayMouseMsg::LeftDown { .. }) {
                    overlay.set_frame_interval_ms(16);
                }
                if matches!(mouse_msg, OverlayMouseMsg::CaptureLost) {
                    if let Some((_, _, true)) = CatOverlay::query_pointer_state() {
                        // Ignore spurious CaptureLost while VK_LBUTTON is physically held across windows
                        continue;
                    }
                }
                let down_origin = gestures.down_pos();
                if let Some(ev) = gestures.process(
                    mouse_msg,
                    now,
                    Some(overlay.hwnd),
                    config.companion.allow_petting,
                    config.companion.allow_drag_drop,
                ) {
                    handle_gesture_event(
                        ev,
                        down_origin,
                        now,
                        &mut fsm,
                        &mut overlay,
                        &mut bubble,
                        &sprite_bank,
                        &config,
                        current_scale,
                        &mut quote_idx,
                        &cmd_tx,
                    );
                }
            }

            // 2. Global snooze hotkey (Ctrl+Shift+Alt+K)
            if CatOverlay::take_hotkey_trigger() {
                toggle_snooze(
                    &mut snooze,
                    &mut overlay,
                    &mut bubble,
                    &mut treat,
                    &mut fsm,
                    &config,
                    &cmd_tx,
                );
            }

            // 3. Automatic snooze expiry
            if CatOverlay::take_snooze_expired() && !snooze.is_active() {
                let _ = cmd_tx.send(WatcherCommand::SetSnoozed(false));
                if config.companion.taskbar_home_base && fsm.state == CatState::Hidden {
                    fsm.enter_home_base();
                    overlay.set_click_through(false);
                    overlay.set_frame_interval_ms(fsm.recommended_timer_ms());
                    overlay.show();
                    overlay.start_frame_timer();
                }
                logger::log_info("15-minute snooze timer expired; resuming");
            }

            // 4. Tray Left-Click opens standalone Windows Settings App; Right-Click shows minimal quick menu
            if let Some(click) = TrayManager::take_tray_click() {
                match click {
                    TrayClick::Left => open_settings_app(),
                    TrayClick::Right => {
                        let was_timer_active = overlay.timer_active;
                        overlay.stop_frame_timer();

                        let chosen =
                            tray.show_context_menu(snooze.remaining_mins(), pomodoro.is_active());

                        last_tick = Instant::now();
                        if was_timer_active && fsm.state != CatState::Hidden {
                            overlay.start_frame_timer();
                        }

                        if let Some(action) = chosen {
                            match action {
                                TrayAction::OpenSettingsApp => open_settings_app(),
                                TrayAction::SummonCat => summon_cat(
                                    &mut fsm,
                                    &mut overlay,
                                    &sprite_bank,
                                    &mut bubble,
                                    current_scale,
                                    &mut snooze,
                                    &cmd_tx,
                                ),
                                TrayAction::DropFishTreat => {
                                    if snooze.is_active() {
                                        toggle_snooze(
                                            &mut snooze,
                                            &mut overlay,
                                            &mut bubble,
                                            &mut treat,
                                            &mut fsm,
                                            &config,
                                            &cmd_tx,
                                        );
                                    }
                                    spawn_taskbar_treat(&mut treat, &mut fsm, current_scale);
                                    overlay.set_click_through(false);
                                    overlay.set_frame_interval_ms(16);
                                    overlay.show();
                                    overlay.start_frame_timer();
                                }
                                TrayAction::StartLaserMode => {
                                    if snooze.is_active() {
                                        toggle_snooze(
                                            &mut snooze,
                                            &mut overlay,
                                            &mut bubble,
                                            &mut treat,
                                            &mut fsm,
                                            &config,
                                            &cmd_tx,
                                        );
                                    }
                                    fsm.start_laser(30.0);
                                    overlay.set_click_through(false);
                                    overlay.set_frame_interval_ms(16);
                                    overlay.show();
                                    overlay.start_frame_timer();
                                    show_bubble(&mut bubble, &fsm, current_scale, "!", 1.2);
                                }
                                TrayAction::ToggleFocusGuard => {
                                    if pomodoro.is_active() {
                                        pomodoro.stop();
                                        let _ = cmd_tx.send(WatcherCommand::SetPomodoroGuard(false));
                                        show_bubble(&mut bubble, &fsm, current_scale, "Focus ended", 2.0);
                                    } else {
                                        pomodoro.start_focus_25m();
                                        let _ = cmd_tx.send(WatcherCommand::SetPomodoroGuard(true));
                                        show_bubble(&mut bubble, &fsm, current_scale, "Focus! 25m", 2.5);
                                    }
                                }
                                TrayAction::ToggleSnooze => toggle_snooze(
                                    &mut snooze,
                                    &mut overlay,
                                    &mut bubble,
                                    &mut treat,
                                    &mut fsm,
                                    &config,
                                    &cmd_tx,
                                ),
                                TrayAction::Quit => {
                                    logger::log_info("Quit selected from tray menu");
                                    break;
                                }
                            }
                        }
                    }
                }
            }

            // 5. Handle IPC commands from standalone `kiri-settings.exe`
            let mut quit_from_ipc = false;
            for code in CatOverlay::drain_reload_commands() {
                match code {
                    0 => reload_from_disk(
                        &mut config,
                        &mut palette,
                        &mut current_scale,
                        &mut sprite_bank,
                        &mut overlay,
                        &mut bubble,
                        &mut fsm,
                        &mut snooze,
                        &cmd_tx,
                    ),
                    1 => {
                        reload_from_disk(
                            &mut config,
                            &mut palette,
                            &mut current_scale,
                            &mut sprite_bank,
                            &mut overlay,
                            &mut bubble,
                            &mut fsm,
                            &mut snooze,
                            &cmd_tx,
                        );
                        summon_cat(
                            &mut fsm,
                            &mut overlay,
                            &sprite_bank,
                            &mut bubble,
                            current_scale,
                            &mut snooze,
                            &cmd_tx,
                        );
                    }
                    2 => {
                        spawn_taskbar_treat(&mut treat, &mut fsm, current_scale);
                        overlay.set_click_through(false);
                        overlay.set_frame_interval_ms(16);
                        overlay.show();
                        overlay.start_frame_timer();
                    }
                    3 => {
                        fsm.start_laser(30.0);
                        overlay.set_click_through(false);
                        overlay.set_frame_interval_ms(16);
                        overlay.show();
                        overlay.start_frame_timer();
                        show_bubble(&mut bubble, &fsm, current_scale, "!", 1.2);
                    }
                    4 => {
                        if pomodoro.is_active() {
                            pomodoro.stop();
                            let _ = cmd_tx.send(WatcherCommand::SetPomodoroGuard(false));
                            show_bubble(&mut bubble, &fsm, current_scale, "Focus ended", 2.0);
                        } else {
                            pomodoro.start_focus_25m();
                            let _ = cmd_tx.send(WatcherCommand::SetPomodoroGuard(true));
                            show_bubble(&mut bubble, &fsm, current_scale, "Focus! 25m", 2.5);
                        }
                    }
                    5 => toggle_snooze(
                        &mut snooze,
                        &mut overlay,
                        &mut bubble,
                        &mut treat,
                        &mut fsm,
                        &config,
                        &cmd_tx,
                    ),
                    6 => {
                        quit_from_ipc = true;
                        break;
                    }
                    _ => {}
                }
            }
            if quit_from_ipc {
                logger::log_info("Quit requested by kiri-settings app");
                break;
            }

            // 6. Drain pending watcher telemetry events
            while let Ok(event) = event_rx.try_recv() {
                match event {
                    WatcherEvent::Idle => {
                        let is_browser_patrol = matches!(
                            fsm.state,
                            CatState::ClimbingToLedge
                                | CatState::Peeking
                                | CatState::Patrolling
                                | CatState::Alert
                                | CatState::WalkingToTarget
                                | CatState::SwatSequence
                                | CatState::SmugExit
                                | CatState::ConfusedAbort
                        );
                        if is_browser_patrol {
                            if config.companion.taskbar_home_base && !snooze.is_active() {
                                fsm.enter_home_base();
                                overlay.set_click_through(false);
                                overlay.set_frame_interval_ms(fsm.recommended_timer_ms());
                            } else {
                                fsm.transition_to(CatState::Hidden);
                                if let Some(b) = bubble.as_mut() {
                                    b.hide();
                                }
                                overlay.hide();
                                overlay.stop_frame_timer();
                            }
                        }
                    }
                    WatcherEvent::Active(telemetry) => {
                        let target_hwnd = HWND(telemetry.hwnd as *mut _);
                        let desired_scale = effective_scale(config.companion.scale, target_hwnd);
                        apply_live_scale(
                            desired_scale,
                            &mut current_scale,
                            palette,
                            &config.companion.active_skin,
                            &mut sprite_bank,
                            &mut overlay,
                            &mut fsm,
                        );

                        let prev_state = fsm.state;
                        fsm.apply_telemetry(&telemetry);
                        if fsm.state != CatState::Hidden && prev_state != fsm.state {
                            last_tick = Instant::now();
                            overlay.set_click_through(fsm.should_be_click_through());
                            overlay.set_frame_interval_ms(fsm.recommended_timer_ms());
                            overlay.start_frame_timer();
                        }
                    }
                    WatcherEvent::SwatExecuted(result) => {
                        logger::log_info(&format!("Swat executed: {:?}", result));
                        if matches!(
                            result,
                            CloseResult::InvokedDirectly | CloseResult::SentCtrlWFallback
                        ) {
                            config.record_tab_cut();
                            show_bubble(&mut bubble, &fsm, current_scale, "Got it!", 2.0);
                        }
                    }
                }
            }

            // 7. Frame tick: physical cursor drag tracking, fullscreen check, treat eating, animation
            if CatOverlay::take_frame_tick() && fsm.state != CatState::Hidden {
                let tick_now = Instant::now();
                let dt = tick_now.duration_since(last_tick).as_secs_f32().clamp(0.001, 1.2);
                last_tick = tick_now;

                // Continuous OS-level pointer tracking whenever LMB was pressed on Kiri:
                // prevents SetCapture loss when dragging quickly above the sprite or across other windows!
                if gestures.is_button_down() {
                    if let Some((px, py, held)) = CatOverlay::query_pointer_state() {
                        let msg = if held {
                            OverlayMouseMsg::Move {
                                screen_x: px,
                                screen_y: py,
                            }
                        } else {
                            OverlayMouseMsg::LeftUp {
                                screen_x: px,
                                screen_y: py,
                            }
                        };
                        let down_origin = gestures.down_pos();
                        if let Some(ev) = gestures.process(
                            msg,
                            tick_now,
                            Some(overlay.hwnd),
                            config.companion.allow_petting,
                            config.companion.allow_drag_drop,
                        ) {
                            handle_gesture_event(
                                ev,
                                down_origin,
                                tick_now,
                                &mut fsm,
                                &mut overlay,
                                &mut bubble,
                                &sprite_bank,
                                &config,
                                current_scale,
                                &mut quote_idx,
                                &cmd_tx,
                            );
                        }
                    }
                }

                // Fullscreen video / D3D game guard via SHQueryUserNotificationState
                if browser::is_system_fullscreen_or_game() || fsm.is_fullscreen {
                    if !hidden_for_fullscreen {
                        hidden_for_fullscreen = true;
                        logger::log_debug("Fullscreen app/game detected; hiding overlay temporarily");
                        if let Some(b) = bubble.as_mut() {
                            b.hide();
                        }
                        if let Some(t) = treat.as_mut() {
                            t.hide();
                        }
                        overlay.hide_preserving_timer();
                        overlay.set_frame_interval_ms(1000);
                    }
                    continue;
                } else if hidden_for_fullscreen {
                    hidden_for_fullscreen = false;
                    logger::log_debug("Exited fullscreen; restoring overlay");
                    overlay.set_frame_interval_ms(fsm.recommended_timer_ms());
                    overlay.show();
                }

                // Periodically re-assert HWND_TOPMOST so taskbar clicks never bury Kiri
                if tick_now.duration_since(last_topmost_assert) >= Duration::from_secs(2) {
                    last_topmost_assert = tick_now;
                    overlay.reassert_topmost();
                }

                // Track 2D cursor `(x, y)` continuously in LaserChase mode anywhere on screen
                if fsm.state == CatState::LaserChase {
                    let mut pt = POINT::default();
                    if GetCursorPos(&mut pt).is_ok() {
                        fsm.set_laser_cursor_pos(pt.x as f32, pt.y as f32);
                    }
                }

                // Pomodoro countdown completion -> award Fish Treat
                if pomodoro.tick(dt) == PomodoroTick::Completed {
                    let _ = cmd_tx.send(WatcherCommand::SetPomodoroGuard(false));
                    audio::play_meow(config.sound_enabled);
                    spawn_taskbar_treat(&mut treat, &mut fsm, current_scale);
                    show_bubble(&mut bubble, &fsm, current_scale, "Focus done! \u{2665}", 3.5);
                }

                // System Monitor (10s AFK, Low Battery, Hydration Nudge)
                for alert in sys_monitor.poll(tick_now, &config.companion) {
                    match alert {
                        SystemAlert::EnterNap => {
                            fsm.start_nap();
                            if let Some(b) = bubble.as_mut() {
                                b.hide();
                            }
                        }
                        SystemAlert::WakeStretch => {
                            fsm.wake_from_nap();
                            show_bubble(&mut bubble, &fsm, current_scale, "*stretch*", 2.0);
                        }
                        SystemAlert::LowBattery(pct) => {
                            audio::play_meow(config.sound_enabled);
                            show_bubble(
                                &mut bubble,
                                &fsm,
                                current_scale,
                                &format!("Feed me power! ({pct}%)"),
                                5.0,
                            );
                        }
                        SystemAlert::HydrationNudge => {
                            show_bubble(&mut bubble, &fsm, current_scale, "Water break!", 4.5);
                        }
                    }
                }

                let sim_dt = if matches!(fsm.state, CatState::HomeBase | CatState::Napping) {
                    dt.min(0.6)
                } else {
                    dt.min(0.05)
                };

                match fsm.update(sim_dt) {
                    FsmAction::None => {}
                    FsmAction::AlertSound => {
                        audio::play_meow(config.sound_enabled);
                        show_bubble(&mut bubble, &fsm, current_scale, "!", 1.2);
                    }
                    FsmAction::ExecuteSwat => {
                        if config.action_mode == ActionMode::Swat {
                            let _ = cmd_tx.send(WatcherCommand::ExecuteSwat);
                        }
                        audio::play_bap(config.sound_enabled);
                    }
                    FsmAction::NudgeOnly => {
                        audio::play_bap(config.sound_enabled);
                    }
                    FsmAction::MercyBribeGranted => {
                        let _ = cmd_tx.send(WatcherCommand::GrantMercy(
                            config.companion.mercy_bribe_secs,
                        ));
                    }
                    FsmAction::TreatEaten => {
                        if let Some(t) = treat.as_mut() {
                            t.hide();
                        }
                        audio::play_meow(config.sound_enabled);
                        show_bubble(&mut bubble, &fsm, current_scale, "Yum! \u{2665}", 2.5);
                    }
                    FsmAction::HideOverlay => {
                        if let Some(b) = bubble.as_mut() {
                            b.hide();
                        }
                        overlay.hide();
                        overlay.stop_frame_timer();
                    }
                }

                // Never leave a Fish Treat stranded if Laser Mode / Falling interrupted ChasingTreat!
                if let Some(t) = treat.as_mut() {
                    if t.is_visible {
                        let cat_cx = fsm.animator.pos_x + (SPRITE_CELL_SIZE * current_scale as f32) * 0.5;
                        let cat_feet_y = fsm.animator.pos_y + (25.0 * current_scale as f32);
                        let treat_cx = t.x as f32 + 7.0 * ((current_scale / 2).clamp(1, 3) as f32);
                        let treat_bottom_y = t.y as f32 + 9.0 * ((current_scale / 2).clamp(1, 3) as f32);
                        if matches!(
                            fsm.state,
                            CatState::HomeBase | CatState::LaserChase | CatState::ChasingTreat
                        ) && (cat_cx - treat_cx).abs() <= 18.0 * (current_scale as f32)
                            && (cat_feet_y - treat_bottom_y).abs() <= 24.0 * (current_scale as f32)
                        {
                            t.hide();
                            fsm.treat_target_x = None;
                            audio::play_meow(config.sound_enabled);
                            show_bubble(&mut bubble, &fsm, current_scale, "Yum! \u{2665}", 2.5);
                        } else if fsm.state == CatState::HomeBase {
                            fsm.chase_treat(t.x as f32);
                        }
                    }
                }

                overlay.set_click_through(fsm.should_be_click_through());
                let desired_interval = if gestures.is_button_down() {
                    16
                } else {
                    fsm.recommended_timer_ms()
                };
                overlay.set_frame_interval_ms(desired_interval);

                if fsm.state != CatState::Hidden {
                    if !overlay.is_visible {
                        overlay.show();
                    }
                    render_current_frame(&mut overlay, &sprite_bank, &fsm);

                    if let Some(b) = bubble.as_mut() {
                        let (screen_x, screen_y) = fsm.animator.screen_coords();
                        let cat_w = (SPRITE_CELL_SIZE * current_scale as f32) as i32;
                        b.reposition(screen_x, screen_y, cat_w, current_scale);
                        b.tick_expiry(tick_now);
                    }
                } else {
                    if let Some(b) = bubble.as_mut() {
                        b.hide();
                    }
                    overlay.hide();
                    overlay.stop_frame_timer();
                }
            }
        }
        PostQuitMessage(0);
    }

    let _ = cmd_tx.send(WatcherCommand::Stop);
    unregister_snooze_hotkey(overlay.hwnd);
    drop(bubble);
    drop(treat);
    drop(tray);
}
