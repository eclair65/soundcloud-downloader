//! Авторизация SoundCloud — порт `resources/app/app/auth.js`.
//!
//! Разбирает вставленный `oauth_token` / cookie / cURL, пишет `cookies.txt`
//! в формате Netscape для yt-dlp, импортирует cookie из установленного
//! браузера через встроенный Python (`python -m yt_dlp`) и отдаёт статус
//! подключения с кэшем профиля.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::RwLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{json, Value};
use tokio::process::Command;

use crate::config;
use crate::error::{AppError, AppResult};

const COOKIE_HEADER: &str = "# Netscape HTTP Cookie File\n# Created by SoundCloud Downloader\n";
const FAR_FUTURE: u64 = 1_893_456_000; // 2030-01-01
const COOKIE_WAIT: Duration = Duration::from_secs(90);
const ALLOWED_BROWSERS: [&str; 7] = [
    "chrome", "edge", "firefox", "brave", "opera", "chromium", "vivaldi",
];

#[cfg(windows)]
const HIDE_WINDOW: u32 = 0x0800_0000; // CREATE_NO_WINDOW

/* ------------------------------------------------------------------ */
/* Разбор вставленного токена                                          */
/* ------------------------------------------------------------------ */

/// `TOKEN_RE` из auth.js: `oauth_token` в JSON, cURL или заголовке.
static TOKEN_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?i)oauth_token["']?\s*[:=]\s*["']?([A-Za-z0-9._%-]{10,})"#)
        .expect("корректный regex oauth_token")
});

/// `s.replace(/^(?:authorization:\s*)?OAuth\s+/i, '')`.
static OAUTH_PREFIX_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)^(?:authorization:\s*)?OAuth\s+").expect("корректный regex OAuth")
});

static COOKIE_TOKEN_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?:^|;\s*)oauth_token=([^;\s]+)").expect("корректный regex cookie"));

static BARE_TOKEN_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^[A-Za-z0-9._-]{20,}$").expect("корректный regex токена"));

fn decode_uri(value: &str) -> String {
    // decodeURIComponent: при ошибке JS оставляет исходное значение.
    urlencoding::decode(value)
        .map(|decoded| decoded.into_owned())
        .unwrap_or_else(|_| value.to_string())
}

/// JS-истинность значения (пустые строки, 0, false и null — ложь).
fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().map(|n| n != 0.0).unwrap_or(false),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `String(value)` для простых JSON-значений.
fn value_to_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        Value::Null => "null".to_string(),
        Value::Array(items) => items
            .iter()
            .map(value_to_string)
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// Достаёт `oauth_token` из чего угодно: cURL, Cookie-заголовок, JSON, просто токен.
pub fn extract_token(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let value = OAUTH_PREFIX_RE.replace(trimmed, "").to_string();

    if let Some(caps) = TOKEN_RE.captures(&value) {
        if let Some(found) = caps.get(1) {
            return Some(decode_uri(found.as_str()));
        }
    }

    if let Ok(json) = serde_json::from_str::<Value>(&value) {
        let from_json = json
            .get("oauth_token")
            .filter(|item| is_truthy(item))
            .or_else(|| json.get("token").filter(|item| is_truthy(item)))
            .or_else(|| {
                json.get("session")
                    .and_then(|session| session.get("access_token"))
                    .filter(|item| is_truthy(item))
            });
        if let Some(found) = from_json {
            return Some(value_to_string(found));
        }
    }

    if let Some(caps) = COOKIE_TOKEN_RE.captures(&value) {
        if let Some(found) = caps.get(1) {
            return Some(decode_uri(found.as_str()));
        }
    }

    if BARE_TOKEN_RE.is_match(&value) {
        return Some(value);
    }

    None
}

/* ------------------------------------------------------------------ */
/* cookies.txt                                                        */
/* ------------------------------------------------------------------ */

/// `writeCookiesFile`: при `None` удаляет файл, иначе пишет Netscape-строку.
pub(crate) fn write_cookies_file(token: Option<&str>) -> AppResult<Option<PathBuf>> {
    let path = config::cookies_path();
    let Some(token) = token.filter(|value| !value.is_empty()) else {
        let _ = std::fs::remove_file(&path);
        return Ok(None);
    };

    config::ensure_dir(&config::data_dir());
    let line = format!(".soundcloud.com\tTRUE\t/\tTRUE\t{FAR_FUTURE}\toauth_token\t{token}\n");
    std::fs::write(&path, format!("{COOKIE_HEADER}{line}"))?;
    Ok(Some(path))
}

/* ------------------------------------------------------------------ */
/* Подключение                                                        */
/* ------------------------------------------------------------------ */

/// Сохраняет токен, проверяет его и возвращает профиль.
pub async fn connect_with_token(text: &str) -> AppResult<Value> {
    let token = extract_token(text).ok_or_else(|| {
        AppError::bad_request(
            "Не удалось найти oauth_token во вставленном тексте. \
             Скопируйте значение cookie oauth_token или строку Cookie целиком.",
        )
    })?;

    let (verified, user) = crate::sc::verify_token(&token).await?;
    config::save_settings(&json!({ "oauthToken": verified.clone() }))?;
    // Постоянный cookies.txt больше не нужен: файл создаётся только на время
    // загрузки из токена в защищённом хранилище.
    Ok(user)
}

/// POST /api/auth/logout
pub fn disconnect() {
    let _ = config::save_settings(&json!({ "oauthToken": null }));
    let _ = std::fs::remove_file(config::cookies_path());
    clear_cache();
}

/* ------------------------------------------------------------------ */
/* Браузеры                                                           */
/* ------------------------------------------------------------------ */

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn join_path(base: &str, rest: &str) -> PathBuf {
    Path::new(base).join(rest)
}

fn browser_exe_name(id: &str) -> Option<&'static str> {
    match id {
        "chrome" => Some("chrome.exe"),
        "chromium" => Some("chromium.exe"),
        "edge" => Some("msedge.exe"),
        "firefox" => Some("firefox.exe"),
        "brave" => Some("brave.exe"),
        "opera" => Some("opera.exe"),
        "vivaldi" => Some("vivaldi.exe"),
        _ => None,
    }
}

/// Firefox из Microsoft Store: профили лежат в `LocalCache` пакета,
/// а сам exe — внутри `WindowsApps` (туда обычный поиск по путям не смотрит).
fn firefox_store_dirs(local: &str) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut exes = Vec::new();
    let mut profiles = Vec::new();

    let packages = join_path(local, "Packages");
    if let Ok(entries) = std::fs::read_dir(&packages) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !name.starts_with("Mozilla.Firefox") {
                continue;
            }
            let root = entry.path();
            let dir = root.join("LocalCache/Roaming/Mozilla/Firefox/Profiles");
            if dir.is_dir() {
                profiles.push(dir);
            }
            let exe = root.join("VFS/ProgramFiles/Firefox Package Root/firefox.exe");
            if exe.is_file() {
                exes.push(exe);
            }
        }
    }

    (exes, profiles)
}

/// Какие браузеры вообще установлены — чтобы не показывать лишние кнопки.
pub fn detect_browsers() -> Value {
    let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
    let program_files = env_or("ProgramFiles", r"C:\Program Files");
    let program_files_x86 = env_or("ProgramFiles(x86)", r"C:\Program Files (x86)");
    let appdata = std::env::var("APPDATA").unwrap_or_default();

    let (firefox_store_exes, firefox_store_profiles) = firefox_store_dirs(&local);
    let mut firefox_exes = vec![
        join_path(&program_files, "Mozilla Firefox/firefox.exe"),
        join_path(&program_files_x86, "Mozilla Firefox/firefox.exe"),
        join_path(&local, "Mozilla Firefox/firefox.exe"),
        // Псевдоним приложения из Microsoft Store.
        join_path(&local, "Microsoft/WindowsApps/firefox.exe"),
    ];
    firefox_exes.extend(firefox_store_exes);

    let mut firefox_profiles = vec![join_path(&appdata, "Mozilla/Firefox/Profiles")];
    firefox_profiles.extend(firefox_store_profiles);

    let mut candidates: Vec<(&str, &str, Vec<PathBuf>, Vec<PathBuf>)> = vec![
        (
            "chrome",
            "Chrome",
            vec![
                join_path(&program_files, "Google/Chrome/Application/chrome.exe"),
                join_path(&program_files_x86, "Google/Chrome/Application/chrome.exe"),
                join_path(&local, "Google/Chrome/Application/chrome.exe"),
            ],
            vec![join_path(&local, "Google/Chrome/User Data")],
        ),
        (
            "edge",
            "Edge",
            vec![
                join_path(&program_files_x86, "Microsoft/Edge/Application/msedge.exe"),
                join_path(&program_files, "Microsoft/Edge/Application/msedge.exe"),
                join_path(&local, "Microsoft/Edge/Application/msedge.exe"),
            ],
            vec![join_path(&local, "Microsoft/Edge/User Data")],
        ),
        ("firefox", "Firefox", firefox_exes, firefox_profiles),
        (
            "brave",
            "Brave",
            vec![
                join_path(
                    &program_files,
                    "BraveSoftware/Brave-Browser/Application/brave.exe",
                ),
                join_path(&local, "BraveSoftware/Brave-Browser/Application/brave.exe"),
            ],
            vec![join_path(&local, "BraveSoftware/Brave-Browser/User Data")],
        ),
        (
            "opera",
            "Opera",
            vec![
                join_path(&appdata, "Opera/Opera/opera.exe"),
                join_path(&local, "Programs/Opera/opera.exe"),
            ],
            vec![
                join_path(&appdata, "Opera Software/Opera Stable"),
                join_path(&local, "Opera Software/Opera Stable"),
            ],
        ),
        (
            "vivaldi",
            "Vivaldi",
            vec![
                join_path(&program_files, "Vivaldi/Application/vivaldi.exe"),
                join_path(&local, "Vivaldi/Application/vivaldi.exe"),
            ],
            vec![join_path(&local, "Vivaldi/User Data")],
        ),
        (
            "chromium",
            "Chromium",
            vec![
                join_path(&program_files, "Chromium/Application/chrome.exe"),
                join_path(&local, "Chromium/Application/chrome.exe"),
            ],
            vec![join_path(&local, "Chromium/User Data")],
        ),
    ];

    // Пути из реестра (`App Paths`): так находятся браузеры, установленные
    // для пользователя или как MSIX-пакет (например, Firefox из Store).
    for (id, _, exes, _) in candidates.iter_mut() {
        let Some(exe) = browser_exe_name(id) else {
            continue;
        };
        if let Some(path) = crate::winenv::app_path(exe) {
            if !exes.contains(&path) {
                exes.insert(0, path);
            }
        }
    }

    let browsers: Vec<Value> = candidates
        .into_iter()
        .filter(|(_, _, exes, data_dirs)| {
            exes.iter().any(|path| path.is_file()) || data_dirs.iter().any(|path| path.is_dir())
        })
        .map(|(id, name, _, _)| json!({ "id": id, "name": name }))
        .collect();

    Value::Array(browsers)
}

fn ensure_browser(browser: &str) -> AppResult<()> {
    if ALLOWED_BROWSERS.contains(&browser) {
        Ok(())
    } else {
        Err(AppError::bad_request("Неизвестный браузер."))
    }
}

/* ------------------------------------------------------------------ */
/* yt-dlp                                                             */
/* ------------------------------------------------------------------ */

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// Результат запуска yt-dlp: код возврата и содержимое лога.
pub(crate) struct CookieExport {
    pub jar: PathBuf,
    pub code: i32,
    pub log: String,
}

fn browser_args(browser: &str, jar: &Path) -> Vec<String> {
    vec![
        "--cookies-from-browser".to_string(),
        browser.to_string(),
        "--cookies".to_string(),
        jar.to_string_lossy().into_owned(),
        "--simulate".to_string(),
        "--skip-download".to_string(),
        "--no-warnings".to_string(),
        "--no-progress".to_string(),
        "--socket-timeout".to_string(),
        "20".to_string(),
        "--ffmpeg-location".to_string(),
        config::ffmpeg_dir().to_string_lossy().into_owned(),
        "https://soundcloud.com/forss/flickermood".to_string(),
    ]
}

/// Папка для временных файлов импорта: `data`, а если она недоступна
/// на запись — системный TEMP (портативная сборка может лежать на диске
/// только для чтения).
fn import_dir() -> PathBuf {
    let data = config::data_dir();
    config::ensure_dir(&data);
    let probe = data.join(".scd-cookie-probe");
    match std::fs::write(&probe, b"ok") {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            data
        }
        Err(_) => std::env::temp_dir(),
    }
}

/// Запускает `python -m yt_dlp …` с таймаутом 90 секунд и логом в `data`.
async fn run_ytdlp(args: &[String]) -> AppResult<(i32, String)> {
    let log_path = import_dir().join(format!("cookie-import-{}.log", now_ms()));

    let log_file = std::fs::File::create(&log_path)?;
    let log_err = log_file.try_clone()?;

    let mut command = Command::new(config::python_exe());
    command.arg("-m").arg("yt_dlp");
    for arg in args {
        command.arg(arg);
    }
    command.current_dir(config::resources_dir());
    command.stdin(Stdio::null());
    command.stdout(Stdio::from(log_file));
    command.stderr(Stdio::from(log_err));
    command.env("PYTHONUTF8", "1");
    command.env("PYTHONIOENCODING", "utf-8");
    command.kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(HIDE_WINDOW);

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) => return Ok((-1, err.to_string())),
    };

    // Отдельная переменная важна: future не должен держать `&mut child`
    // до конца `match` (иначе нельзя снова обратиться к `child`).
    let outcome = tokio::time::timeout(COOKIE_WAIT, child.wait()).await;
    match outcome {
        Ok(Ok(status)) => {
            let code = status.code().unwrap_or(-1);
            let log = std::fs::read_to_string(&log_path).unwrap_or_default();
            Ok((code, log))
        }
        Ok(Err(err)) => Ok((-1, err.to_string())),
        Err(_) => {
            if let Some(pid) = child.id() {
                let pid_text = pid.to_string();
                let mut killer = Command::new("taskkill");
                killer.args(["/pid", pid_text.as_str(), "/T", "/F"]);
                killer.stdout(Stdio::null());
                killer.stderr(Stdio::null());
                #[cfg(windows)]
                killer.creation_flags(HIDE_WINDOW);
                let _ = killer.status().await;
            }
            let _ = child.wait().await;
            Ok((-2, "Превышено время ожидания импорта cookie.".to_string()))
        }
    }
}

/// Экспортирует cookie из браузера в отдельный jar-файл.
/// Нужен и SoundCloud (`oauth_token`), и Spotify (`sp_dc`).
pub(crate) async fn export_cookies_from_browser(browser: &str) -> AppResult<CookieExport> {
    ensure_browser(browser)?;
    let jar = import_dir().join(format!("browser-{browser}-{}.txt", now_ms()));
    let _ = std::fs::remove_file(&jar);

    let args = browser_args(browser, &jar);
    let (code, log) = run_ytdlp(&args).await?;
    Ok(CookieExport { jar, code, log })
}

/// Читает значение cookie по имени из Netscape-jar.
pub(crate) fn read_cookie_from_jar(jar_path: &Path, name: &str) -> Option<String> {
    let text = std::fs::read_to_string(jar_path).ok()?;
    for line in text.lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() >= 7 && cols[5] == name {
            return Some(cols[6].to_string());
        }
    }
    None
}

pub(crate) fn read_token_from_jar(jar_path: &Path) -> Option<String> {
    read_cookie_from_jar(jar_path, "oauth_token")
}

/* ------------------------------------------------------------------ */
/* Подсказки при неудачном импорте cookie                             */
/* ------------------------------------------------------------------ */

static DECRYPT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)decrypt|DPAPI|app.?bound|v20").expect("корректный regex decrypt")
});
static BUSY_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)Could not copy|WinError 5|Permission denied|locked")
        .expect("корректный regex busy")
});
static MISSING_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)could not be found|No such file|not found|Profile")
        .expect("корректный regex profile")
});
static NETWORK_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)Unable to download|timed out|timeout|Connection|network|10054")
        .expect("корректный regex network")
});

/// Понятная подсказка, если cookie из браузера вытащить не удалось.
pub(crate) fn browser_cookie_hint(code: i32, log: &str) -> String {
    if code == -1 {
        return "Не удалось запустить импорт cookie.".to_string();
    }
    if DECRYPT_RE.is_match(log) {
        return "Chrome и Edge защищают cookie новым шифрованием, автоматический импорт из них \
                недоступен. Попробуйте Firefox или вставьте cookie вручную."
            .to_string();
    }
    if BUSY_RE.is_match(log) {
        return "Не удалось прочитать базу cookie: браузер занят. Закройте браузер и попробуйте снова, \
                либо вставьте cookie вручную."
            .to_string();
    }
    if MISSING_RE.is_match(log) {
        return "Профиль браузера не найден. Войдите в нужный сервис в этом браузере и повторите."
            .to_string();
    }
    if NETWORK_RE.is_match(log) {
        return "Не удалось проверить cookie из-за сетевой ошибки. Повторите через минуту."
            .to_string();
    }
    "В этом браузере нет активной сессии. Войдите в сервис и повторите.".to_string()
}

/// Подсказка для SoundCloud (тексты из `importFromBrowser` в auth.js).
fn soundcloud_browser_hint(code: i32, log: &str) -> String {
    if code == -1 {
        return "Не удалось запустить импорт cookie.".to_string();
    }
    if DECRYPT_RE.is_match(log) {
        return "Chrome и Edge защищают cookie новым шифрованием, автоматический импорт из них \
                недоступен. Попробуйте Firefox или вкладку «Вставить токен»."
            .to_string();
    }
    if BUSY_RE.is_match(log) {
        return "Не удалось прочитать базу cookie: браузер занят. Закройте браузер и попробуйте снова, \
                либо вставьте токен вручную."
            .to_string();
    }
    if MISSING_RE.is_match(log) {
        return "Профиль с SoundCloud не найден. Войдите на soundcloud.com в этом браузере и повторите."
            .to_string();
    }
    if NETWORK_RE.is_match(log) {
        return "Не удалось проверить сессию из-за сетевой ошибки. Повторите через минуту."
            .to_string();
    }
    "В этом браузере нет активной сессии SoundCloud. Войдите на soundcloud.com и повторите."
        .to_string()
}

/* ------------------------------------------------------------------ */
/* Импорт из браузера                                                 */
/* ------------------------------------------------------------------ */

/// Пытается вытащить cookie SoundCloud из браузера через yt-dlp.
pub async fn import_from_browser(browser: &str) -> AppResult<Value> {
    ensure_browser(browser)?;
    let jar = config::data_dir().join(format!("browser-{browser}.txt"));
    let _ = std::fs::remove_file(&jar);

    let args = browser_args(browser, &jar);
    let (code, log) = run_ytdlp(&args).await?;
    let token = read_token_from_jar(&jar);
    let _ = std::fs::remove_file(&jar);

    let Some(token) = token else {
        return Err(AppError::unauthorized(soundcloud_browser_hint(code, &log)));
    };
    connect_with_token(&token).await
}

/* ------------------------------------------------------------------ */
/* Статус с кэшем профиля                                             */
/* ------------------------------------------------------------------ */

#[derive(Default)]
struct AuthCache {
    user: Option<Value>,
    token: Option<String>,
}

static CACHE: Lazy<RwLock<AuthCache>> = Lazy::new(|| RwLock::new(AuthCache::default()));

fn clear_cache() {
    if let Ok(mut cache) = CACHE.write() {
        cache.user = None;
        cache.token = None;
    }
}

/// GET /api/auth/status. `deep = true` — сходить в сеть и проверить токен.
pub async fn get_status(deep: bool) -> Value {
    let Some(token) = config::settings().oauth_token else {
        clear_cache();
        return json!({ "connected": false, "user": null });
    };

    if !deep {
        if let Ok(cache) = CACHE.read() {
            if cache.token.as_deref() == Some(token.as_str()) {
                if let Some(user) = cache.user.as_ref() {
                    return json!({ "connected": true, "user": user.clone() });
                }
            }
        }
    }

    // sc.me(token) в JS ловит любую ошибку и отдаёт null -> `expired`.
    match crate::sc::get_me().await {
        Ok(user) => {
            if let Ok(mut cache) = CACHE.write() {
                cache.user = Some(user.clone());
                cache.token = Some(token);
            }
            json!({ "connected": true, "user": user })
        }
        Err(_) => json!({ "connected": false, "user": null, "expired": true }),
    }
}
