use std::sync::mpsc::channel;
use std::time::Instant;

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, TranslateMessage, MSG,
};

mod animator;
mod audio;
mod browser;
mod cat_fsm;
mod closer;
mod config;
mod detector;
mod hygiene;
mod logger;
mod overlay;
mod sprite;
mod tray;
mod uia_address;
mod uia_tab;
mod url_matcher;
mod watcher;

use cat_fsm::{CatFsm, CatState, FsmAction};
use config::{ActionMode, AppConfig};
use overlay::CatOverlay;
use sprite::SpriteBank;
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

fn main() {
    let _instance_guard = match hygiene::SingleInstanceGuard::acquire() {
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
    let config = AppConfig::load_or_create();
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
    println!("Press Ctrl+C to terminate.\n");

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
    let mut last_tick = Instant::now();

    // Pure Win32 GetMessageW event loop: blocks at 0.0% CPU while hidden,
    // wakes immediately on WM_APP_WAKE, and runs 16ms WM_TIMER ticks only while visible.
    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);

            // 1. Drain any pending watcher telemetry events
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
    }

    let _ = cmd_tx.send(WatcherCommand::Stop);
}
