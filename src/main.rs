#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::mpsc::channel;
use std::time::Instant;

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, PostQuitMessage, TranslateMessage, MSG,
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
mod sprite;
mod system_monitor;
mod tray;
mod uia_address;
mod uia_tab;
mod url_matcher;
mod watcher;

use cat_fsm::{CatFsm, CatState, FsmAction};
use closer::CloseResult;
use config::{sync_startup_registry, ActionMode, AppConfig};
use hygiene::{register_snooze_hotkey, unregister_snooze_hotkey, SingleInstanceGuard, SnoozeTimer};
use overlay::CatOverlay;
use sprite::SpriteBank;
use tray::{open_config_folder, TrayAction, TrayManager};
use watcher::{spawn_watcher_thread, WatcherCommand, WatcherEvent};

fn compute_scale(hwnd: HWND) -> u32 {
    if hwnd.0.is_null() {
        return 2;
    }
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi >= 192 {
        4
    } else if dpi >= 144 {
        3
    } else {
        2
    }
}

fn toggle_snooze(
    snooze: &mut SnoozeTimer,
    overlay: &mut CatOverlay,
    fsm: &mut CatFsm,
    cmd_tx: &std::sync::mpsc::Sender<WatcherCommand>,
) {
    let now_snoozed = snooze.toggle();
    let _ = cmd_tx.send(WatcherCommand::SetSnoozed(now_snoozed));
    if now_snoozed {
        overlay.start_snooze_timer(15 * 60 * 1000);
        if fsm.state != CatState::Hidden {
            fsm.transition_to(CatState::Hidden);
            overlay.hide();
        }
        logger::log_info("Snooze enabled for 15 minutes");
    } else {
        overlay.stop_snooze_timer();
        logger::log_info("Snooze disabled; patrolling resumed");
    }
}

fn main() {
    let _instance_guard = match SingleInstanceGuard::acquire() {
        Some(g) => g,
        None => {
            // Second launch exits silently per system hygiene spec
            return;
        }
    };

    logger::init();
    println!("==================================================");
    println!("   Kiri (切り) — Pixel Cat Doomscroll Patrol");
    println!("==================================================");

    let mut config = AppConfig::load_or_create();
    println!("Config path: {}", AppConfig::config_path().display());
    println!("Target Rules:");
    for rule in &config.detector.target_rules {
        println!("  - {rule}");
    }
    println!();
    println!("Escalation thresholds:");
    println!(
        "  Strike 1 (Peeking):    {} unique swipes OR {:.0}s dwell time",
        config.detector.strike_1_swipes, config.detector.strike_1_secs
    );
    println!(
        "  Strike 2 (Patrolling): {} unique swipes OR {:.0}s dwell time",
        config.detector.strike_2_swipes, config.detector.strike_2_secs
    );
    println!(
        "  Strike 3 (Swatting):   {} unique swipes OR {:.0}s dwell time -> Swat Tab",
        config.detector.strike_3_swipes, config.detector.strike_3_secs
    );
    println!("Action mode: {:?}", config.action_mode);
    println!("--------------------------------------------------");
    println!("Watching foreground Chromium windows (0.0% idle CPU)...");
    println!("Global snooze hotkey: Ctrl+Shift+Alt+K | Tray menu ready.\n");

    let mut current_scale = 2;
    let mut sprite_bank = SpriteBank::new(current_scale);
    let mut overlay = match CatOverlay::new(sprite_bank.width(), sprite_bank.height()) {
        Ok(ov) => ov,
        Err(e) => {
            logger::log_error(&format!("Failed to initialize transparent layered overlay: {e}"));
            eprintln!("Failed to initialize transparent layered overlay: {e}");
            return;
        }
    };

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
    let mut snooze = SnoozeTimer::default();
    let mut last_tick = Instant::now();

    // Pure Win32 GetMessageW event loop: blocks at 0.0% CPU while hidden,
    // wakes on WM_APP_WAKE, tray interaction, hotkey, or 16ms active frame timer.
    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);

            // Handle global snooze hotkey (Ctrl+Shift+Alt+K)
            if CatOverlay::take_hotkey_trigger() {
                toggle_snooze(&mut snooze, &mut overlay, &mut fsm, &cmd_tx);
            }

            // Handle automatic snooze expiry after 15 minutes
            if CatOverlay::take_snooze_expired() && !snooze.is_active() {
                let _ = cmd_tx.send(WatcherCommand::SetSnoozed(false));
                logger::log_info("15-minute snooze timer expired; resuming");
            }

            // Handle System Tray right/left click
            if TrayManager::take_tray_click() {
                let was_timer_active = overlay.timer_active;
                overlay.stop_frame_timer();

                let chosen = tray.show_context_menu(&config, snooze.remaining_mins());

                // Reset tick delta and resume 60 FPS animation if still active
                last_tick = Instant::now();
                if was_timer_active && fsm.state != CatState::Hidden {
                    overlay.start_frame_timer();
                }

                if let Some(action) = chosen {
                    match action {
                        TrayAction::ToggleSnooze => {
                            toggle_snooze(&mut snooze, &mut overlay, &mut fsm, &cmd_tx);
                        }
                        TrayAction::SetActionMode(mode) => {
                            config.action_mode = mode;
                            let _ = config.save();
                            logger::log_info(&format!("Action mode set to {:?}", mode));
                        }
                        TrayAction::SetTriggerPreset(preset) => {
                            config.apply_preset(preset);
                            let _ = config.save();
                            let _ = cmd_tx.send(WatcherCommand::UpdateConfig(config.detector.clone()));
                            logger::log_info(&format!("Trigger preset updated to {:?}", preset));
                        }
                        TrayAction::ToggleSound => {
                            config.sound_enabled = !config.sound_enabled;
                            let _ = config.save();
                            logger::log_info(&format!("Sound enabled: {}", config.sound_enabled));
                        }
                        TrayAction::ToggleStartWithWindows => {
                            let target = !config.start_with_windows;
                            match sync_startup_registry(target) {
                                Ok(()) => {
                                    config.start_with_windows = target;
                                    let _ = config.save();
                                    logger::log_info(&format!("Start with Windows set to {target}"));
                                }
                                Err(e) => {
                                    logger::log_warn(&format!("Startup registry sync failed: {e}"));
                                }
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

            // 1. Drain pending watcher telemetry events
            while let Ok(event) = event_rx.try_recv() {
                match event {
                    WatcherEvent::Idle => {
                        if fsm.state != CatState::Hidden {
                            fsm.transition_to(CatState::Hidden);
                            overlay.hide();
                        }
                    }
                    WatcherEvent::Active(telemetry) => {
                        let target_hwnd = HWND(telemetry.hwnd as *mut _);
                        let desired_scale = compute_scale(target_hwnd);
                        if desired_scale != current_scale {
                            current_scale = desired_scale;
                            sprite_bank = SpriteBank::new(current_scale);
                            overlay.resize(sprite_bank.width(), sprite_bank.height());
                            fsm.scale = current_scale as f32;
                            fsm.animator.scale = current_scale as f32;
                            fsm.animator.max_walk_speed = 120.0 * (current_scale as f32);
                            fsm.animator.arrival_radius = 28.0 * (current_scale as f32);
                        }

                        let was_hidden = fsm.state == CatState::Hidden;
                        fsm.apply_telemetry(&telemetry);
                        if was_hidden && fsm.state != CatState::Hidden {
                            last_tick = Instant::now();
                            overlay.start_frame_timer();
                        }
                    }
                    WatcherEvent::SwatExecuted(result) => {
                        logger::log_info(&format!("Swat executed: {:?}", result));
                        println!(">>> [SWAT RESULT]: {:?}", result);
                        if matches!(
                            result,
                            CloseResult::InvokedDirectly | CloseResult::SentCtrlWFallback
                        ) {
                            config.record_tab_cut();
                        }
                    }
                }
            }

            // 2. Step animation & physics on 60 FPS timer tick while visible
            if CatOverlay::take_frame_tick() && fsm.state != CatState::Hidden {
                let now = Instant::now();
                let dt = now.duration_since(last_tick).as_secs_f32().clamp(0.001, 0.05);
                last_tick = now;

                match fsm.update(dt) {
                    FsmAction::None => {}
                    FsmAction::AlertSound => {
                        audio::play_meow(config.sound_enabled);
                    }
                    FsmAction::ExecuteSwat => {
                        println!("\n==================================================");
                        println!(">>> [IMPACT FRAME 11] Paw slams down on 'X' button!");
                        println!("==================================================");

                        if config.action_mode == ActionMode::Swat {
                            let _ = cmd_tx.send(WatcherCommand::ExecuteSwat);
                        } else {
                            println!(">>> [NUDGE MODE] Swat simulated (tab left open).");
                        }

                        audio::play_bap(config.sound_enabled);
                    }
                    FsmAction::NudgeOnly => {
                        println!(">>> [PINNED TAB GUARD] Visual paw nudge played (pinned tab left open).");
                        audio::play_bap(config.sound_enabled);
                    }
                    FsmAction::MercyBribeGranted | FsmAction::TreatEaten => {}
                    FsmAction::HideOverlay => {
                        overlay.hide();
                    }
                }

                if fsm.state != CatState::Hidden {
                    if !overlay.is_visible {
                        overlay.show();
                    }
                    let pixels =
                        sprite_bank.get_frame(fsm.animator.frame_index, fsm.animator.facing);
                    let (screen_x, screen_y) = fsm.animator.screen_coords();
                    overlay.update_frame(screen_x, screen_y, pixels);
                } else {
                    overlay.hide();
                }
            }
        }
        PostQuitMessage(0);
    }

    // Explicit clean teardown before exit so no ghost tray icon lingers
    let _ = cmd_tx.send(WatcherCommand::Stop);
    unregister_snooze_hotkey(overlay.hwnd);
    drop(tray);
}
