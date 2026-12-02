//! Мелкие помощники: имена файлов, время, ANSI, URL.

use std::time::{SystemTime, UNIX_EPOCH};

/// `Date.now()` из JS.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Убирает символы, недопустимые в именах файлов Windows.
pub fn safe_name(value: &str, max: usize) -> String {
    let mut cleaned = String::with_capacity(value.len());
    let mut last_space = false;
    for ch in value.chars() {
        if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
            continue;
        }
        if ch == ' ' || ch == '\t' || ch == '\n' || ch == '\r' {
            if last_space {
                continue;
            }
            last_space = true;
            cleaned.push(' ');
            continue;
        }
        last_space = false;
        cleaned.push(ch);
    }
    let trimmed = cleaned.trim();
    let trimmed = trimmed.trim_end_matches(['.', ' ']);
    let result: String = trimmed.chars().take(max).collect();
    let mut result = result.trim().trim_end_matches(['.', ' ']).to_string();
    if result.is_empty() {
        result = "Без названия".to_string();
    }
    // Имена устройств Windows (CON, NUL, COM1…) нельзя использовать даже с расширением.
    if is_reserved_name(&result) {
        result = format!("_{result}");
    }
    result
}

/// Зарезервированные имена Windows.
pub fn is_reserved_name(value: &str) -> bool {
    let upper = value.trim().to_ascii_uppercase();
    let base = upper.split('.').next().unwrap_or("").trim();
    matches!(
        base,
        "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$" | "CONIN$" | "CONOUT$"
    ) || (base.len() == 4
        && (base.starts_with("COM") || base.starts_with("LPT"))
        && base.as_bytes()[3].is_ascii_digit()
        && base.as_bytes()[3] != b'0')
}

/// Подбирает свободное имя: `Song.mp3`, `Song (1).mp3`, `Song (2).mp3`.
///
/// `reserved` — пути, которые уже заняты заданиями в очереди, но ещё не
/// созданы на диске. Длина полного пути ограничена, чтобы Windows не отказала.
pub fn unique_path(dir: &std::path::Path, stem: &str, ext: &str, reserved: &[std::path::PathBuf]) -> std::path::PathBuf {
    let ext = ext.trim_start_matches('.');
    let dir_text = path_string(dir);
    let budget = 240usize.saturating_sub(dir_text.chars().count() + 1 + ext.len() + 1);
    let base: String = safe_name(stem, 110).chars().take(budget.max(8)).collect();
    let base = base.trim().trim_end_matches(['.', ' ']).to_string();
    let base = if base.is_empty() { "Без названия".to_string() } else { base };

    let mut index = 0usize;
    loop {
        let name = if index == 0 {
            format!("{base}.{ext}")
        } else {
            format!("{base} ({index}).{ext}")
        };
        let candidate = dir.join(name);
        if !candidate.exists() && !reserved.iter().any(|path| path == &candidate) {
            return candidate;
        }
        index += 1;
        if index > 9999 {
            // Крайний случай: гарантированно уникальное имя.
            return dir.join(format!("{base} ({}).{ext}", now_ms()));
        }
    }
}

/// Подставляет {index} {artist} {title} {playlist} в шаблон имени файла.
pub fn format_filename(template: &str, number: usize, artist: &str, title: &str, playlist: &str) -> String {
    let index = format!("{number:02}");
    let artist = safe_name(artist, 60);
    let title = safe_name(title, 80);
    let playlist = safe_name(playlist, 60);

    let mut out = String::with_capacity(template.len() + 32);
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let after = &rest[start..];
        let replacement = if after.starts_with("{index}") {
            Some((index.as_str(), 7))
        } else if after.starts_with("{artist}") {
            Some((artist.as_str(), 8))
        } else if after.starts_with("{title}") {
            Some((title.as_str(), 7))
        } else if after.starts_with("{playlist}") {
            Some((playlist.as_str(), 10))
        } else {
            None
        };
        match replacement {
            Some((value, len)) => {
                out.push_str(value);
                rest = &after[len..];
            }
            None => {
                out.push('{');
                rest = &after[1..];
            }
        }
    }
    out.push_str(rest);

    // «Артист - » без названия превращалось в мусорное имя.
    let trimmed = out.trim();
    let trimmed = trimmed.trim_end_matches('-').trim_end();
    safe_name(trimmed, 110)
}

/// Убирает ANSI-последовательности из прогресса yt-dlp.
pub fn strip_ansi(text: &str) -> String {
    let bytes: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == '\u{1b}' && i + 1 < bytes.len() && bytes[i + 1] == '[' {
            i += 2;
            while i < bytes.len() && !bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

/// Похоже ли на ссылку http(s).
pub fn is_http_url(value: &str) -> bool {
    let lower = value.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// Обрезает строку до `max` символов, добавляя многоточие.
pub fn truncate(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        return value.to_string();
    }
    let cut: String = value.chars().take(max.saturating_sub(1)).collect();
    format!("{cut}…")
}

/// Приводит путь к строке для JSON.
pub fn path_string(path: &std::path::Path) -> String {
    path.to_string_lossy().to_string()
}
