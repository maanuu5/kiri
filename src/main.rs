#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetCursorPos, GetMessageW, PostQuitMessage, TranslateMessage, MSG,
};

mod animator;
mod audio;
mod browser;
mod bubble;
mod cat_fsm;
mod closer;
mod config;
mod detector;
mod hygiene;
mod input;
mod logger;
mod overlay;
mod pomodoro;
mod popover;
mod sprite;
mod system_monitor;
mod tray;
mod uia_address;
mod uia_tab;
mod url_matcher;
mod watcher;

use bubble::SpeechBubbleOverlay;
use cat_fsm::{CatFsm, CatState, FsmAction, SPRITE_CELL_SIZE};
use closer::CloseResult;
use config::{sync_startup_registry, ActionMode, AppConfig};
use hygiene::{register_snooze_hotkey, unregister_snooze_hotkey, SingleInstanceGuard, SnoozeTimer};
use input::{GestureEvent, GestureRecognizer};
use overlay::CatOverlay;
use pomodoro::{FishTreatOverlay, PomodoroGuard, PomodoroTick};
use popover::{PopoverCommand, PopoverSnapshot, QuickPopover};
use sprite::{list_custom_skins, SpriteBank, SpritePalette};
use system_monitor::{SystemAlert, SystemMonitor};
use tray::{open_config_folder, open_skins_folder, TrayAction, TrayClick, TrayManager};
use watcher::{spawn_watcher_thread, WatcherCommand, WatcherEvent};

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
    let popover = QuickPopover::new(overlay.hwnd);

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

            // 1. Handle direct companion mouse gestures (Poke, Pet, Drag, Drop, Right-Click)
            for mouse_msg in CatOverlay::drain_mouse_events() {
                if let Some(ev) = gestures.process(
                    mouse_msg,
                    now,
                    Some(overlay.hwnd),
                    config.companion.allow_petting,
                    config.companion.allow_drag_drop,
                ) {
                    match ev {
                        GestureEvent::Poke => {
                            fsm.trigger_poke();
                            audio::play_meow(config.sound_enabled);
                            let quote =
                                pick_poke_quote(&config.companion.custom_quotes, &mut quote_idx);
                            show_bubble(&mut bubble, &fsm, current_scale, &quote, 2.5);
                            overlay.set_frame_interval_ms(fsm.recommended_timer_ms());
                        }
                        GestureEvent::Pet => {
                            if let Some(FsmAction::MercyBribeGranted) = fsm.trigger_pet(now) {
                                let _ = cmd_tx.send(WatcherCommand::GrantMercy(
                                    config.companion.mercy_bribe_secs,
                                ));
                                audio::play_meow(config.sound_enabled);
                                show_bubble(
                                    &mut bubble,
                                    &fsm,
                                    current_scale,
                                    "2 mins... purr",
                                    3.0,
                                );
                            } else {
                                show_bubble(&mut bubble, &fsm, current_scale, "Purr \u{2665}", 2.2);
                            }
                            overlay.set_frame_interval_ms(fsm.recommended_timer_ms());
                        }
                        GestureEvent::DragMove { screen_x, screen_y } => {
                            if fsm.state != CatState::Dragging {
                                fsm.start_drag(screen_x, screen_y);
                                if let Some(b) = bubble.as_mut() {
                                    b.hide();
                                }
                                overlay.set_frame_interval_ms(16);
                            } else {
                                fsm.drag_to(screen_x, screen_y);
                            }
                            render_current_frame(&mut overlay, &sprite_bank, &fsm);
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
                        GestureEvent::ContextMenu { screen_x, screen_y } => {
                            if popover.is_visible() {
                                popover.hide();
                            } else {
                                popover.show_at(
                                    screen_x,
                                    screen_y,
                                    PopoverSnapshot::from_app(
                                        &config,
                                        snooze.remaining_mins(),
                                        pomodoro.status_text(),
                                    ),
                                );
                            }
                        }
                    }
                }
            }

            // 2. Handle global snooze hotkey (Ctrl+Shift+Alt+K)
            if CatOverlay::take_hotkey_trigger() {
                toggle_snooze(
                    &mut snooze,
                    &mut overlay,
                    &mut bubble,
                    &mut fsm,
                    &config,
                    &cmd_tx,
                );
                popover.refresh(PopoverSnapshot::from_app(
                    &config,
                    snooze.remaining_mins(),
                    pomodoro.status_text(),
                ));
            }

            // 3. Handle automatic snooze expiry after 15 minutes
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

            // 4. Handle System Tray Left-Click (toggle live floating Popover) & Right-Click (minimal native menu)
            if let Some(click) = TrayManager::take_tray_click() {
                match click {
                    TrayClick::Left => {
                        popover.toggle_near_cursor(PopoverSnapshot::from_app(
                            &config,
                            snooze.remaining_mins(),
                            pomodoro.status_text(),
                        ));
                    }
                    TrayClick::Right => {
                        let was_timer_active = overlay.timer_active;
                        overlay.stop_frame_timer();

                        let chosen = tray.show_context_menu(&config, snooze.remaining_mins());

                        last_tick = Instant::now();
                        if was_timer_active && fsm.state != CatState::Hidden {
                            overlay.start_frame_timer();
                        }

                        if let Some(action) = chosen {
                            match action {
                                TrayAction::OpenControls => {
                                    popover.toggle_near_cursor(PopoverSnapshot::from_app(
                                        &config,
                                        snooze.remaining_mins(),
                                        pomodoro.status_text(),
                                    ));
                                }
                                TrayAction::SummonCat => {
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
                                TrayAction::ToggleSnooze => {
                                    toggle_snooze(
                                        &mut snooze,
                                        &mut overlay,
                                        &mut bubble,
                                        &mut fsm,
                                        &config,
                                        &cmd_tx,
                                    );
                                }
                                TrayAction::ToggleStartWithWindows => {
                                    let target = !config.start_with_windows;
                                    match sync_startup_registry(target) {
                                        Ok(()) => {
                                            config.start_with_windows = target;
                                            let _ = config.save();
                                            logger::log_info(&format!(
                                                "Start with Windows set to {target}"
                                            ));
                                        }
                                        Err(e) => logger::log_warn(&format!(
                                            "Startup registry sync failed: {e}"
                                        )),
                                    }
                                }
                                TrayAction::OpenConfigFolder => {
                                    open_config_folder(overlay.hwnd);
                                }
                                TrayAction::Quit => {
                                    logger::log_info("Quit selected from tray menu");
                                    break;
                                }
                            }
                        }
                    }
                }
            }

            // 5. Handle live interactive commands from the floating Quick Control Popover
            let mut quit_from_popover = false;
            for cmd in QuickPopover::drain_commands() {
                match cmd {
                    PopoverCommand::SetPalette(new_pal) => {
                        palette = new_pal;
                        config.companion.palette = new_pal.as_str().to_string();
                        let _ = config.save();
                        sprite_bank = SpriteBank::load(
                            current_scale,
                            palette,
                            &config.companion.active_skin,
                        );
                        render_current_frame(&mut overlay, &sprite_bank, &fsm);
                    }
                    PopoverCommand::CycleSkin => {
                        let mut skins = vec!["default".to_string()];
                        skins.extend(list_custom_skins());
                        let pos = skins
                            .iter()
                            .position(|s| *s == config.companion.active_skin)
                            .unwrap_or(0);
                        let next_skin = skins[(pos + 1) % skins.len()].clone();
                        config.companion.active_skin = next_skin;
                        let _ = config.save();
                        sprite_bank = SpriteBank::load(
                            current_scale,
                            palette,
                            &config.companion.active_skin,
                        );
                        render_current_frame(&mut overlay, &sprite_bank, &fsm);
                    }
                    PopoverCommand::OpenSkinsFolder => {
                        open_skins_folder(overlay.hwnd);
                    }
                    PopoverCommand::SetScale(user_scale) => {
                        config.companion.scale = user_scale.clamp(2, 5);
                        let _ = config.save();
                        let target_scale = effective_scale(config.companion.scale, fsm.target_hwnd);
                        apply_live_scale(
                            target_scale,
                            &mut current_scale,
                            palette,
                            &config.companion.active_skin,
                            &mut sprite_bank,
                            &mut overlay,
                            &mut fsm,
                        );
                    }
                    PopoverCommand::ToggleActionMode => {
                        config.action_mode = match config.action_mode {
                            ActionMode::Swat => ActionMode::NudgeOnly,
                            ActionMode::NudgeOnly => ActionMode::Swat,
                        };
                        let _ = config.save();
                    }
                    PopoverCommand::ToggleFocus25m => {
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
                    PopoverCommand::ToggleSnooze => {
                        toggle_snooze(
                            &mut snooze,
                            &mut overlay,
                            &mut bubble,
                            &mut fsm,
                            &config,
                            &cmd_tx,
                        );
                    }
                    PopoverCommand::ToggleSound => {
                        config.sound_enabled = !config.sound_enabled;
                        let _ = config.save();
                    }
                    PopoverCommand::ToggleHomeBase => {
                        config.companion.taskbar_home_base = !config.companion.taskbar_home_base;
                        fsm.taskbar_home_base = config.companion.taskbar_home_base;
                        let _ = config.save();
                        if fsm.taskbar_home_base {
                            if !snooze.is_active() && fsm.state == CatState::Hidden {
                                fsm.enter_home_base();
                                overlay.set_click_through(false);
                                overlay.set_frame_interval_ms(fsm.recommended_timer_ms());
                                overlay.show();
                                render_current_frame(&mut overlay, &sprite_bank, &fsm);
                                overlay.start_frame_timer();
                            }
                        } else if matches!(
                            fsm.state,
                            CatState::HomeBase
                                | CatState::Napping
                                | CatState::Stretching
                                | CatState::LaserChase
                                | CatState::ChasingTreat
                        ) {
                            fsm.transition_to(CatState::Hidden);
                            if let Some(b) = bubble.as_mut() {
                                b.hide();
                            }
                            overlay.hide();
                            overlay.stop_frame_timer();
                        }
                    }
                    PopoverCommand::StartLaserMode => {
                        if snooze.is_active() {
                            snooze.toggle();
                            overlay.stop_snooze_timer();
                            let _ = cmd_tx.send(WatcherCommand::SetSnoozed(false));
                        }
                        fsm.start_laser(30.0);
                        overlay.set_click_through(false);
                        overlay.set_frame_interval_ms(16);
                        overlay.show();
                        overlay.start_frame_timer();
                        show_bubble(&mut bubble, &fsm, current_scale, "!", 1.2);
                    }
                    PopoverCommand::DropFishTreat => {
                        if snooze.is_active() {
                            snooze.toggle();
                            overlay.stop_snooze_timer();
                            let _ = cmd_tx.send(WatcherCommand::SetSnoozed(false));
                        }
                        spawn_taskbar_treat(&mut treat, &mut fsm, current_scale);
                        overlay.set_click_through(false);
                        overlay.set_frame_interval_ms(16);
                        overlay.show();
                        overlay.start_frame_timer();
                    }
                    PopoverCommand::SummonCat => {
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
                    PopoverCommand::Quit => {
                        popover.hide();
                        quit_from_popover = true;
                        break;
                    }
                }
                popover.refresh(PopoverSnapshot::from_app(
                    &config,
                    snooze.remaining_mins(),
                    pomodoro.status_text(),
                ));
            }
            if quit_from_popover {
                logger::log_info("Quit selected from quick popover");
                break;
            }

            // 6. Drain pending watcher telemetry events
            while let Ok(event) = event_rx.try_recv() {
                match event {
                    WatcherEvent::Idle => {
                        let is_browser_patrol = matches!(
                            fsm.state,
                            CatState::Peeking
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

                        let was_hidden = fsm.state == CatState::Hidden;
                        fsm.apply_telemetry(&telemetry);
                        if was_hidden && fsm.state != CatState::Hidden {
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

            // 7. Step animation, physics, fullscreen check, topmost assert & system monitor
            if CatOverlay::take_frame_tick() && fsm.state != CatState::Hidden {
                let tick_now = Instant::now();
                let dt = tick_now.duration_since(last_tick).as_secs_f32().clamp(0.001, 1.2);
                last_tick = tick_now;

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

                // Track cursor X continuously in LaserChase mode
                if fsm.state == CatState::LaserChase {
                    let mut pt = POINT::default();
                    if GetCursorPos(&mut pt).is_ok() {
                        fsm.set_laser_cursor_x(pt.x as f32);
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

                overlay.set_click_through(fsm.should_be_click_through());
                overlay.set_frame_interval_ms(fsm.recommended_timer_ms());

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

    // Explicit clean teardown before exit so no ghost tray icon lingers
    let _ = cmd_tx.send(WatcherCommand::Stop);
    unregister_snooze_hotkey(overlay.hwnd);
    drop(popover);
    drop(bubble);
    drop(treat);
    drop(tray);
}
