//! Единый журнал приложения.
//!
//! Пишет `data/logs/app.log` с ротацией и вырезает секреты. Технические
//! подробности остаются в журнале, пользователь видит понятный текст ошибки.

use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

use once_cell::sync::Lazy;

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;

static LOCK: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));

pub fn log_dir() -> PathBuf {
    crate::config::data_dir().join("logs")
}

pub fn app_log_path() -> PathBuf {
    log_dir().join("app.log")
}

pub fn info(scope: &str, message: &str) {
    write("INFO", scope, message);
}

pub fn warn(scope: &str, message: &str) {
    write("WARN", scope, message);
}

pub fn error(scope: &str, message: &str) {
    write("ERROR", scope, message);
}

fn write(level: &str, scope: &str, message: &str) {
    let line = format!(
        "{} [{}] {}: {}\n",
        timestamp(),
        level,
        scope,
        redact(message)
    );
    let _guard = LOCK.lock();
    let dir = log_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("app.log");

    let too_big = std::fs::metadata(&path)
        .map(|meta| meta.len() > MAX_LOG_BYTES)
        .unwrap_or(false);
    if too_big {
        let old = dir.join("app.1.log");
        let _ = std::fs::remove_file(&old);
        let _ = std::fs::rename(&path, &old);
    }

    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = file.write_all(line.as_bytes());
    }
}

/// Скрывает значения секретных заголовков и параметров.
pub fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        let secret = lower.contains("oauth_token")
            || lower.contains("sp_dc")
            || lower.contains("authorization:")
            || lower.contains("set-cookie")
            || lower.contains("cookie:");
        if secret {
            out.push_str("[секрет скрыт]");
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

/// Хвост журнала для диагностики.
pub fn tail(max_lines: usize) -> String {
    let Ok(text) = std::fs::read_to_string(app_log_path()) else {
        return String::new();
    };
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("\n")
}

/// Снимок для кнопки «Скопировать диагностику». Секретов не содержит.
pub fn diagnostics() -> String {
    let settings = crate::config::settings();
    let mut out = String::new();
    out.push_str(&format!(
        "SoundCloud Downloader {}\n",
        env!("CARGO_PKG_VERSION")
    ));
    out.push_str(&format!(
        "ОС: {} {}\n",
        std::env::consts::OS,
        std::env::consts::ARCH
    ));
    out.push_str(&format!("Папка приложения: {}\n", crate::config::base_dir().display()));
    out.push_str(&format!("Папка данных: {}\n", crate::config::data_dir().display()));
    out.push_str(&format!("Папка загрузок: {}\n", settings.download_dir.display()));
    out.push_str(&format!(
        "Python: {}\nFFmpeg: {}\n",
        crate::config::python_exe().exists(),
        crate::config::ffmpeg_exe().exists()
    ));
    out.push_str(&format!(
        "Настройки: {}\n",
        settings.public_json()
    ));
    out.push_str(&format!("Очередь: {}\n", crate::downloads::engine().summary()));
    out.push_str("\n--- app.log (последние строки) ---\n");
    out.push_str(&tail(200));
    out
}

fn timestamp() -> String {
    let ms = crate::util::now_ms();
    let secs = (ms / 1000) as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    format!(
        "{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} UTC"
    )
}

/// Дата из числа дней с 1970-01-01 (алгоритм Говарда Хиннанта).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}
