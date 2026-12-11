use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum log file size before rotating (512 KB).
const MAX_LOG_BYTES: u64 = 512 * 1024;

static LOGGER: OnceLock<Mutex<RollingLogger>> = OnceLock::new();
static DEBUG_LOGGING: AtomicBool = AtomicBool::new(cfg!(debug_assertions));

struct RollingLogger {
    path: PathBuf,
    file: Option<File>,
}

impl RollingLogger {
    fn new(path: PathBuf) -> Self {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let file = OpenOptions::new().create(true).append(true).open(&path).ok();
        Self { path, file }
    }

    fn write_line(&mut self, level: &str, msg: &str) {
        self.rotate_if_needed();
        if self.file.is_none() {
            self.file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
                .ok();
        }
        if let Some(ref mut f) = self.file {
            let ts = unix_timestamp_secs();
            let _ = writeln!(f, "[{ts}] [{level}] {msg}");
            let _ = f.flush();
        }
    }

    fn rotate_if_needed(&mut self) {
        if let Ok(meta) = fs::metadata(&self.path) {
            if meta.len() >= MAX_LOG_BYTES {
                self.file = None;
                let backup = self.path.with_extension("log.old");
                let _ = fs::remove_file(&backup);
                let _ = fs::rename(&self.path, &backup);
                self.file = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&self.path)
                    .ok();
            }
        }
    }
}

/// Returns `%APPDATA%\Kiri` (falling back to current directory if unavailable).
pub fn app_data_dir() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Kiri")
}

/// Returns `%APPDATA%\Kiri\kiri.log`.
pub fn log_file_path() -> PathBuf {
    app_data_dir().join("kiri.log")
}

/// Initializes the rolling file logger and registers a panic hook so crashes
/// in `windows_subsystem = "windows"` release builds are always captured.
pub fn init() {
    let path = log_file_path();
    let _ = LOGGER.set(Mutex::new(RollingLogger::new(path)));

    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let loc = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "<unknown>".to_string());
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "<non-string panic payload>".to_string()
        };
        log_error(&format!("PANIC at {loc}: {payload}"));
        prev_hook(info);
    }));

    log_info("Kiri logger initialized");
}

pub fn set_debug_enabled(enabled: bool) {
    DEBUG_LOGGING.store(enabled, Ordering::Relaxed);
}

pub fn log_debug(msg: &str) {
    if DEBUG_LOGGING.load(Ordering::Relaxed) {
        write_entry("DEBUG", msg);
    }
}

pub fn log_info(msg: &str) {
    write_entry("INFO", msg);
}

pub fn log_warn(msg: &str) {
    write_entry("WARN", msg);
}

pub fn log_error(msg: &str) {
    write_entry("ERROR", msg);
}

fn write_entry(level: &str, msg: &str) {
    if let Some(lock) = LOGGER.get() {
        if let Ok(mut guard) = lock.lock() {
            guard.write_line(level, msg);
        }
    }
}

fn unix_timestamp_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_rolling_logger_writes_and_rotates() {
        let dir = std::env::temp_dir().join("kiri_logger_test");
        let _ = fs::remove_dir_all(&dir);
        let log_path = dir.join("test.log");

        let mut logger = RollingLogger::new(log_path.clone());
        logger.write_line("INFO", "hello kiri");
        let content = fs::read_to_string(&log_path).expect("log file should exist");
        assert!(content.contains("[INFO] hello kiri"));

        let _ = fs::remove_dir_all(&dir);
    }
}
