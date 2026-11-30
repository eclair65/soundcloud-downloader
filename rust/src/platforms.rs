//! Платформы: YouTube (метаданные и поиск через встроенный `yt-dlp`) и Spotify
//! (публичные embed-страницы без входа) — порт `resources/app/app/platforms.js`.
//!
//! - YouTube: `python -m yt_dlp -J …` отдаёт JSON с метаданными, аудио качает
//!   модуль `downloads`, здесь только разбор ссылок и поиск.
//! - Spotify: embed-страница `open.spotify.com/embed/…` содержит `__NEXT_DATA__`
//!   с названием, исполнителями, обложкой и списком треков. Аудио подбирается
//!   на YouTube (`resolve_spotify_stream`).
#![allow(dead_code)]

use std::path::Path;
use std::time::Duration;

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{json, Value};

use crate::config::{ffmpeg_dir, python_exe, resources_dir, settings};
use crate::error::{AppError, AppResult};
use crate::http::{get_text, USER_AGENT};
use crate::spotify;

/// Таймаут одного запуска yt-dlp (в JS — `ytDlpJson`).
const YT_DLP_TIMEOUT_MS: u64 = 120_000;

/// Таймаут по умолчанию у JS-обёртки `runProcess` (90 с) — оставлен для
/// единообразия с оригиналом; все вызовы в этом модуле идут с 120 с.
const RUN_PROCESS_TIMEOUT_MS: u64 = 90_000;

/* ------------------------------------------------------------------ */
/* Утилиты значений (семантика JS)                                    */
/* ------------------------------------------------------------------ */

/// Заглушка «значения нет» — чтобы не тащить `Option` через всю нормализацию.
static NULL_VALUE: Value = Value::Null;

fn get<'a>(value: &'a Value, key: &str) -> &'a Value {
    value.get(key).unwrap_or(&NULL_VALUE)
}

/// «Ложь» по правилам JS: `null`, `false`, `0`, `NaN`, `''`.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number
            .as_f64()
            .map(|parsed| parsed != 0.0 && !parsed.is_nan())
            .unwrap_or(true),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `Number(value)` в терминах JS: `null` → 0, `''` → 0, мусор → `None`.
fn js_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                Some(0.0)
            } else {
                trimmed.parse::<f64>().ok().filter(|parsed| !parsed.is_nan())
            }
        }
        Value::Bool(flag) => Some(if *flag { 1.0 } else { 0.0 }),
        Value::Null => Some(0.0),
        Value::Array(items) => match items.len() {
            0 => Some(0.0),
            1 => js_number(&items[0]),
            _ => None,
        },
        Value::Object(_) => None,
    }
}

/// Значение в виде строки, как его напечатал бы JS (`String(value)`).
fn js_display(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::String(text) => text.clone(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        other => other.to_string(),
    }
}

/// Число для JSON; `NaN`/`∞` превращаются в `null` (как `JSON.stringify`).
fn num_value(number: f64) -> Value {
    if !number.is_finite() {
        return Value::Null;
    }
    if number.fract() == 0.0 && number.abs() < 9_007_199_254_740_992.0 {
        return Value::from(number as i64);
    }
    serde_json::Number::from_f64(number)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

/// `value || default`, приведённое к строке.
fn text_or(value: &Value, default: &str) -> String {
    if truthy(value) {
        js_display(value)
    } else {
        default.to_string()
    }
}

/// Первое «истинное» значение из списка (`a || b || c`), иначе `default`.
fn first_text(values: &[&Value], default: &str) -> String {
    for value in values {
        if truthy(value) {
            return js_display(value);
        }
    }
    default.to_string()
}

/// Непустая строка (`value || …` для строк).
fn non_empty(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str).filter(|text| !text.is_empty())
}

/// `entry.duration ? Math.round(Number(entry.duration) * 1000) : null`.
fn duration_ms(value: &Value) -> Value {
    if !truthy(value) {
        return Value::Null;
    }
    match js_number(value) {
        Some(number) if number.is_finite() => num_value((number * 1000.0).round()),
        _ => Value::Null,
    }
}

/// Самая широкая картинка из массива `[{url, width|maxWidth}]`.
///
/// Аналог `[...items].filter(i => i && i.url).sort((a, b) => (b[key] || 0) - (a[key] || 0))[0].url`:
/// при равной ширине остаётся первый элемент (сортировка стабильна).
fn pick_widest(items: &[Value], width_key: &str) -> Value {
    let mut best: Option<(String, f64)> = None;
    for item in items {
        let Some(url) = item
            .get("url")
            .and_then(Value::as_str)
            .filter(|url| !url.is_empty())
        else {
            continue;
        };
        let width = js_number(item.get(width_key).unwrap_or(&NULL_VALUE))
            .filter(|parsed| parsed.is_finite())
            .unwrap_or(0.0);
        let better = match &best {
            Some((_, current)) => width > *current,
            None => true,
        };
        if better {
            best = Some((url.to_string(), width));
        }
    }
    best.map(|(url, _)| Value::String(url))
        .unwrap_or(Value::Null)
}

/// Обложка из массива Spotify (`{url, width}`).
fn api_pick_image(images: &Value) -> Value {
    match images.as_array() {
        Some(items) => pick_widest(items, "width"),
        None => Value::Null,
    }
}

/// `httpJson` из platforms.js: 2 повтора, тело отдаётся даже при ошибке статуса.
async fn fetch_text(url: &str) -> AppResult<(u16, String)> {
    match get_text(url, &[], 2).await {
        Some(result) => Ok(result),
        None => Err(AppError::new(
            502,
            "Нет связи со Spotify. Проверьте интернет.",
        )),
    }
}

/* ------------------------------------------------------------------ */
/* Внешние процессы (python -m yt_dlp …)                              */
/* ------------------------------------------------------------------ */

struct ProcessOutput {
    code: i32,
    stdout: String,
    stderr: String,
}

/// Готовит команду как `spawn(...)` в JS: рабочий каталог `resources\app`,
/// UTF-8 для Python и `CREATE_NO_WINDOW`, чтобы не мигало консольное окно.
#[cfg(windows)]
fn hide_console_window(command: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    // CREATE_NO_WINDOW: консольное окно python/yt-dlp не появляется.
    command.creation_flags(0x0800_0000);
}

#[cfg(not(windows))]
fn hide_console_window(_command: &mut std::process::Command) {}

fn build_command(executable: &Path, args: &[String]) -> tokio::process::Command {
    let mut command = std::process::Command::new(executable);
    command
        .args(args)
        .current_dir(resources_dir())
        .env("PYTHONUTF8", "1")
        .env("PYTHONIOENCODING", "utf-8")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    hide_console_window(&mut command);
    tokio::process::Command::from(command)
}

/// `runProcess` из platforms.js: собирает stdout/stderr, по таймауту убивает
/// процесс (`kill_on_drop`), коды как в JS: -1 — ошибка запуска, -2 — таймаут.
async fn run_process(executable: &Path, args: &[String], timeout_ms: u64) -> ProcessOutput {
    let mut command = build_command(executable, args);
    command.kill_on_drop(true);

    let child = match command.spawn() {
        Ok(child) => child,
        Err(err) => {
            return ProcessOutput {
                code: -1,
                stdout: String::new(),
                stderr: err.to_string(),
            }
        }
    };

    match tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait_with_output()).await {
        Ok(Ok(output)) => ProcessOutput {
            code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        },
        Ok(Err(err)) => ProcessOutput {
            code: -1,
            stdout: String::new(),
            stderr: err.to_string(),
        },
        Err(_) => ProcessOutput {
            code: -2,
            stdout: String::new(),
            stderr: String::new(),
        },
    }
}

/// Базовые аргументы `ytDlpJsonArgs` (без `-J` и без адреса/поиска).
fn yt_dlp_base_args() -> Vec<String> {
    let ffmpeg = ffmpeg_dir().to_string_lossy().into_owned();
    [
        "-m",
        "yt_dlp",
        "--no-warnings",
        "--no-playlist",
        "--skip-download",
        "--ignore-no-formats-error",
        "--socket-timeout",
        "20",
        "--user-agent",
        USER_AGENT,
        "--extractor-args",
        "youtube:player_client=android,web_music,tv_embedded",
        "--ffmpeg-location",
        ffmpeg.as_str(),
    ]
    .iter()
    .map(|value| (*value).to_string())
    .collect()
}

/// `shortError`: человеческая причина вместо полного stderr yt-dlp.
fn short_error(stderr: &str) -> String {
    let text = stderr;
    if REGION_RE.is_match(text) {
        return "Видео недоступно в вашем регионе.".to_string();
    }
    if PRIVATE_RE.is_match(text) {
        return "Видео приватное.".to_string();
    }
    if AGE_RE.is_match(text) {
        return "Видео с возрастным ограничением.".to_string();
    }
    if UNAVAILABLE_RE.is_match(text) {
        return "Видео недоступно или удалено.".to_string();
    }
    if NETWORK_RE.is_match(text) {
        return "Сеть недоступна. Повторите позже.".to_string();
    }
    let mut last_error: Option<&str> = None;
    for line in text.lines().map(str::trim) {
        if line.starts_with("ERROR") {
            last_error = Some(line);
        }
    }
    match last_error {
        Some(line) => {
            let stripped = line
                .strip_prefix("ERROR:")
                .map(str::trim_start)
                .unwrap_or(line);
            stripped.chars().take(240).collect()
        }
        None => String::new(),
    }
}

/// `ytDlpJson`: `python -m yt_dlp … -J <args>` → разобранный JSON.
async fn yt_dlp_json(extra: &[&str]) -> AppResult<Value> {
    let mut args = yt_dlp_base_args();
    args.push("-J".to_string());
    args.extend(extra.iter().map(|value| (*value).to_string()));

    let output = run_process(&python_exe(), &args, YT_DLP_TIMEOUT_MS).await;

    let stdout = output.stdout.trim();
    let mut payload: Option<&str> = None;
    for line in stdout.lines() {
        if line.trim_start().starts_with('{') {
            payload = Some(line);
            break;
        }
    }

    let Some(line) = payload else {
        let short = short_error(&output.stderr);
        let message = if short.is_empty() {
            "YouTube не ответил. Попробуйте ещё раз.".to_string()
        } else {
            short
        };
        return Err(AppError::new(502, message));
    };

    serde_json::from_str::<Value>(line.trim())
        .map_err(|_| AppError::new(502, "Не удалось разобрать ответ YouTube."))
}

/* ------------------------------------------------------------------ */
/* YouTube                                                            */
/* ------------------------------------------------------------------ */

static REGION_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)not available in your country|blocked in your country")
        .expect("корректный regex региона")
});

static PRIVATE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)private video|is private").expect("корректный regex приватности"));

static AGE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)age.?restricted|confirm your age|Sign in to confirm")
        .expect("корректный regex возраста")
});

static UNAVAILABLE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)unavailable").expect("корректный regex доступности"));

static NETWORK_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)timed out|timeout|ETIMEDOUT|10054|connection")
        .expect("корректный regex сети")
});

static SCHEME_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)^https?://").expect("корректный regex схемы"));

static YT_VIDEO_ID_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?:youtube\.com/(?:watch\?(?:.*&)?v=|shorts/|embed/|live/)|youtu\.be/)([A-Za-z0-9_-]{11})",
    )
    .expect("корректный regex id видео")
});

/// `\w` в JS — только ASCII, поэтому классы заданы явно.
static YT_CHANNEL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)youtube\.com/(@[0-9A-Za-z_.-]+|channel/[0-9A-Za-z_-]+|c/[0-9A-Za-z_-]+|user/[0-9A-Za-z_-]+)")
        .expect("корректный regex канала")
});

static YT_TAB_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)/(videos|playlists|streams|shorts)/?$").expect("корректный regex раздела")
});

static YT_TITLE_SUFFIX_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)\s*-\s*(Videos|Playlists|Shorts|Live|Streams)$")
        .expect("корректный regex заголовка канала")
});

static OFFICIAL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)official audio|official video|topic").expect("корректный regex официального")
});

static BANNED_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)cover|кавер|live|lyrics|текст|remix|ремикс|instrumental|karaoke|минус|tutorial|reaction|shorts",
    )
    .expect("корректный regex запрещённых слов")
});

static NORM_PUNCT_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"[^\p{L}\p{N}\s]").expect("корректный regex нормализации"));

/// `thumbnail`: самая широкая из `thumbnails`, иначе стандартная обложка YouTube.
fn thumbnail(entry: &Value) -> Value {
    if !truthy(entry) {
        return Value::Null;
    }
    match get(entry, "thumbnails")
        .as_array()
        .filter(|items| !items.is_empty())
    {
        Some(items) => pick_widest(items, "width"),
        None => {
            let id = get(entry, "id");
            if truthy(id) {
                Value::String(format!(
                    "https://i.ytimg.com/vi/{}/hqdefault.jpg",
                    js_display(id)
                ))
            } else {
                Value::Null
            }
        }
    }
}

/// `ytEntryToTrack`: элемент выдачи yt-dlp → трек для интерфейса.
fn yt_entry_to_track(entry: &Value) -> Value {
    let id = get(entry, "id").clone();
    let title = text_or(get(entry, "title"), "Без названия");
    let artist = first_text(
        &[get(entry, "uploader"), get(entry, "channel")],
        "YouTube",
    );
    let artist_url = {
        let direct = first_text(
            &[get(entry, "channel_url"), get(entry, "uploader_url")],
            "",
        );
        if direct.is_empty() {
            Value::Null
        } else {
            Value::String(direct)
        }
    };
    let artwork = thumbnail(entry);
    let duration = duration_ms(get(entry, "duration"));
    let url = {
        let direct = first_text(&[get(entry, "url"), get(entry, "webpage_url")], "");
        if direct.is_empty() {
            Value::String(format!(
                "https://www.youtube.com/watch?v={}",
                js_display(&id)
            ))
        } else {
            Value::String(direct)
        }
    };

    json!({
        "type": "track",
        "source": "youtube",
        "id": id,
        "title": title,
        "artist": artist,
        "artistUrl": artist_url,
        "artwork": artwork.clone(),
        "artworkFull": artwork,
        "duration": duration,
        "url": url,
        "streamUrl": null,
        "genre": null,
        "premium": false
    })
}

/// `ytPlaylistEntry`: элемент раздела «Плейлисты» канала.
fn yt_playlist_entry(entry: &Value, channel_name: &str) -> Value {
    let id_value = get(entry, "id");
    let id = if truthy(id_value) {
        id_value.clone()
    } else {
        Value::Null
    };
    let title = text_or(get(entry, "title"), "Плейлист YouTube");
    let artist = {
        if !channel_name.is_empty() {
            channel_name.to_string()
        } else {
            first_text(&[get(entry, "channel"), get(entry, "uploader")], "YouTube")
        }
    };
    let artwork = thumbnail(entry);
    let raw_count = {
        let playlist_count = get(entry, "playlist_count");
        if truthy(playlist_count) {
            playlist_count
        } else {
            get(entry, "video_count")
        }
    };
    let track_count = match js_number(raw_count) {
        Some(number) if number.is_finite() && number != 0.0 => num_value(number),
        _ => Value::from(0),
    };
    let url = {
        let direct = get(entry, "url");
        if truthy(direct) {
            direct.clone()
        } else if truthy(&id) {
            Value::String(format!(
                "https://www.youtube.com/playlist?list={}",
                js_display(&id)
            ))
        } else {
            Value::Null
        }
    };

    json!({
        "type": "playlist",
        "source": "youtube",
        "id": id,
        "title": title,
        "artist": artist,
        "artwork": artwork.clone(),
        "artworkFull": artwork,
        "trackCount": track_count,
        "duration": null,
        "url": url,
        "isAlbum": false
    })
}

/// `youtubeVideoId`: id видео из ссылки.
fn youtube_video_id(url: &str) -> Option<String> {
    YT_VIDEO_ID_RE
        .captures(url)
        .and_then(|caps| caps.get(1))
        .map(|matched| matched.as_str().to_string())
}

/// GET /api/resolve при source=youtube: видео, плейлист или канал.
pub async fn youtube_resolve(url: &str) -> AppResult<Value> {
    let raw = url.trim();
    let href = if SCHEME_RE.is_match(raw) {
        raw.to_string()
    } else {
        format!("https://{raw}")
    };

    // В JS невалидный адрес даёт исключение `new URL` — отдаём ту же 400-ошибку,
    // что и для нераспознанной ссылки.
    let parsed = reqwest::Url::parse(&href)
        .map_err(|_| AppError::bad_request("Не удалось распознать ссылку YouTube."))?;

    // `hostname.replace(/^www\./,'').replace(/^music\./,'')`
    let mut host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    if host.starts_with("www.") {
        host = host[4..].to_string();
    }
    if host.starts_with("music.") {
        host = host[6..].to_string();
    }
    let mut playlist_id: Option<String> = None;
    for (key, value) in parsed.query_pairs() {
        if key == "list" {
            playlist_id = Some(value.into_owned());
            break;
        }
    }
    let video_id = youtube_video_id(parsed.as_str());

    // Плейлист (в том числе video+list — берём весь список, если он передан).
    if let Some(playlist_id) = playlist_id {
        if host == "youtube.com" && parsed.path() == "/playlist" {
            let target = format!("https://www.youtube.com/playlist?list={playlist_id}");
            let data = yt_dlp_json(&[
                "--flat-playlist",
                "--playlist-end",
                "300",
                target.as_str(),
            ])
            .await?;

            let raw_entries: Vec<Value> = get(&data, "entries")
                .as_array()
                .cloned()
                .unwrap_or_default();
            let entries: Vec<Value> = raw_entries
                .iter()
                .filter(|entry| truthy(entry) && truthy(get(entry, "id")))
                .map(yt_entry_to_track)
                .collect();

            let title = first_text(&[get(&data, "title")], "Плейлист YouTube");
            let subtitle = first_text(
                &[get(&data, "uploader"), get(&data, "channel")],
                "YouTube",
            );
            let artwork = entries
                .first()
                .map(|entry| get(entry, "artwork").clone())
                .unwrap_or(Value::Null);

            return Ok(json!({
                "type": "playlist",
                "source": "youtube",
                "title": title,
                "subtitle": subtitle,
                "artwork": artwork,
                "entries": entries,
                "next": null
            }));
        }
    }

    if let Some(video_id) = video_id {
        let target = format!("https://www.youtube.com/watch?v={video_id}");
        let data = yt_dlp_json(&[target.as_str()]).await?;

        // `ytEntryToTrack({ ...data, id: data.id || videoId })`
        let mut object = data.as_object().cloned().unwrap_or_default();
        if !truthy(get(&data, "id")) {
            object.insert("id".to_string(), Value::String(video_id));
        }
        let track = yt_entry_to_track(&Value::Object(object));

        return Ok(json!({
            "type": "track",
            "source": "youtube",
            "title": get(&track, "title").clone(),
            "subtitle": get(&track, "artist").clone(),
            "artwork": get(&track, "artwork").clone(),
            "entries": [track],
            "next": null
        }));
    }

    if let Some(caps) = YT_CHANNEL_RE.captures(parsed.as_str()) {
        let Some(handle) = caps.get(1) else {
            return Err(AppError::bad_request(
                "Не удалось распознать ссылку YouTube.",
            ));
        };
        let base = format!("https://www.youtube.com/{}", handle.as_str());
        let tab = YT_TAB_RE
            .captures(parsed.path())
            .and_then(|tab_caps| tab_caps.get(1))
            .map(|matched| matched.as_str().to_ascii_lowercase())
            .unwrap_or_else(|| "videos".to_string());

        let target = format!("{base}/{tab}");
        let data = yt_dlp_json(&["--flat-playlist", "--playlist-end", "50", target.as_str()])
            .await?;

        let channel_name = {
            let direct = first_text(&[get(&data, "channel"), get(&data, "uploader")], "");
            if !direct.is_empty() {
                direct
            } else {
                let raw_title = text_or(get(&data, "title"), "");
                let trimmed = YT_TITLE_SUFFIX_RE
                    .replace(&raw_title, "")
                    .trim()
                    .to_string();
                if trimmed.is_empty() {
                    "Канал YouTube".to_string()
                } else {
                    trimmed
                }
            }
        };

        let raw_entries: Vec<Value> = get(&data, "entries")
            .as_array()
            .cloned()
            .unwrap_or_default();
        let candidates: Vec<&Value> = raw_entries
            .iter()
            .filter(|entry| {
                truthy(entry) && (truthy(get(entry, "id")) || truthy(get(entry, "url")))
            })
            .collect();

        let entries: Vec<Value> = if tab == "playlists" {
            candidates
                .iter()
                .map(|entry| yt_playlist_entry(entry, &channel_name))
                .filter(|entry| truthy(get(entry, "url")))
                .collect()
        } else {
            candidates
                .iter()
                .filter(|entry| truthy(get(entry, "id")))
                .map(|entry| yt_entry_to_track(entry))
                .collect()
        };

        let channel_url = {
            let direct = first_text(
                &[get(&data, "channel_url"), get(&data, "uploader_url")],
                "",
            );
            if direct.is_empty() {
                base.clone()
            } else {
                direct
            }
        };
        let user_id = {
            let channel_id = get(&data, "channel_id");
            if truthy(channel_id) {
                channel_id.clone()
            } else {
                Value::String(channel_url.clone())
            }
        };
        let is_playlists = tab == "playlists";
        let artwork = entries
            .first()
            .map(|entry| get(entry, "artwork").clone())
            .unwrap_or(Value::Null);
        let subtitle = if is_playlists { "Плейлисты" } else { "Видео" };
        let resource = if is_playlists { "playlists" } else { "tracks" };

        return Ok(json!({
            "type": "user",
            "source": "youtube",
            "title": channel_name.clone(),
            "subtitle": subtitle,
            "artwork": artwork,
            "entries": entries,
            "next": null,
            "user": {
                "id": user_id,
                "username": channel_name,
                "avatar": null,
                "url": channel_url
            },
            "resource": resource
        }));
    }

    Err(AppError::bad_request(
        "Не удалось распознать ссылку YouTube.",
    ))
}

/// GET /api/search?source=youtube
pub async fn youtube_search(query: &str) -> AppResult<Value> {
    let search = format!("ytsearch30:{query}");
    let data = yt_dlp_json(&["--flat-playlist", "--playlist-end", "30", search.as_str()]).await?;

    let raw_entries: Vec<Value> = get(&data, "entries")
        .as_array()
        .cloned()
        .unwrap_or_default();
    let entries: Vec<Value> = raw_entries
        .iter()
        .filter(|entry| truthy(entry) && truthy(get(entry, "id")))
        .map(yt_entry_to_track)
        .collect();

    Ok(json!({
        "entries": entries,
        "next": null
    }))
}

/// `norm` из `youtubeBestMatch`: нижний регистр, только буквы/цифры/пробелы.
fn norm(value: &str) -> String {
    let lowered = value.to_lowercase();
    let replaced = NORM_PUNCT_RE.replace_all(&lowered, " ");
    replaced.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Ищет на YouTube самый близкий к запросу трек (`youtubeBestMatch`).
async fn youtube_best_match(artists: &str, title: &str) -> AppResult<Option<Value>> {
    let query = format!("{artists} {title}").trim().to_string();
    if query.is_empty() {
        return Ok(None);
    }

    let search = format!("ytsearch14:{query}");
    let data = yt_dlp_json(&["--flat-playlist", "--playlist-end", "14", search.as_str()]).await?;

    let items: Vec<Value> = get(&data, "entries")
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|entry| truthy(entry) && truthy(get(entry, "id")))
        .collect();
    if items.is_empty() {
        return Ok(None);
    }

    let target_title = norm(title);
    let target_artist = norm(artists);
    let mut best: Option<Value> = None;
    let mut best_score = f64::NEG_INFINITY;

    for item in items {
        let item_title = norm(&text_or(get(&item, "title"), ""));
        let channel = norm(&first_text(
            &[get(&item, "uploader"), get(&item, "channel")],
            "",
        ));

        let mut score = 0.0_f64;
        if item_title == target_title {
            score += 6.0;
        } else if item_title.contains(&target_title) {
            score += 3.0;
        }
        if !target_artist.is_empty()
            && (channel.contains(&target_artist) || item_title.contains(&target_artist))
        {
            score += 4.0;
        }
        let combined = format!(
            "{} {}",
            text_or(get(&item, "title"), ""),
            text_or(get(&item, "uploader"), "")
        );
        if OFFICIAL_RE.is_match(&combined) {
            score += 2.0;
        }
        if BANNED_RE.is_match(&text_or(get(&item, "title"), "")) {
            score -= 4.0;
        }
        let duration_value = get(&item, "duration");
        if truthy(duration_value) {
            if let Some(duration) = js_number(duration_value) {
                if duration < 40.0 || duration > 900.0 {
                    score -= 3.0;
                }
            }
        }

        if score > best_score {
            best_score = score;
            best = Some(item);
        }
    }

    Ok(best)
}

/* ------------------------------------------------------------------ */
/* Spotify: разбор ссылок и embed-страницы                            */
/* ------------------------------------------------------------------ */

static SPOTIFY_COLLECTION_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)open\.spotify\.com/(?:intl-[a-z-]+/)?collection/tracks")
        .expect("корректный regex коллекции Spotify")
});

static SPOTIFY_URL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"open\.spotify\.com/(?:intl-[a-z-]+/)?(track|album|playlist|artist|user)/([A-Za-z0-9]+)")
        .expect("корректный regex ссылки Spotify")
});

static SPOTIFY_URI_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"spotify:(track|album|playlist|artist|user):([A-Za-z0-9]+)")
        .expect("корректный regex uri Spotify")
});

static NEXT_DATA_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"<script id="__NEXT_DATA__"[^>]*>([\s\S]*?)</script>"#)
        .expect("корректный regex __NEXT_DATA__")
});

/// `spotifyKind`: тип и id из ссылки или `spotify:`-uri.
///
/// Дополнительно к типам из «публичного» набора возвращает `user` и
/// `collection` (лайки) — как в JS, чтобы `/api/resolve` их понимал.
pub fn spotify_kind(url: &str) -> Option<(String, String)> {
    let value = url;
    if SPOTIFY_COLLECTION_RE.is_match(value) {
        return Some(("collection".to_string(), "tracks".to_string()));
    }
    if let Some(caps) = SPOTIFY_URL_RE.captures(value) {
        if let (Some(kind), Some(id)) = (caps.get(1), caps.get(2)) {
            return Some((kind.as_str().to_string(), id.as_str().to_string()));
        }
    }
    if let Some(caps) = SPOTIFY_URI_RE.captures(value) {
        if let (Some(kind), Some(id)) = (caps.get(1), caps.get(2)) {
            return Some((kind.as_str().to_string(), id.as_str().to_string()));
        }
    }
    None
}

/// `spotifyEntityFromHtml`: сущность из `<script id="__NEXT_DATA__">`.
fn spotify_entity_from_html(html: &str) -> Option<Value> {
    let caps = NEXT_DATA_RE.captures(html)?;
    let raw = caps.get(1)?.as_str();
    let data: Value = serde_json::from_str(raw).ok()?;
    let state = get(&data, "props").get("pageProps")?.get("state")?;
    let entity = state.get("data")?.get("entity")?;
    if truthy(entity) {
        Some(entity.clone())
    } else {
        None
    }
}

/// `spotifyEmbed`: публичная embed-страница Spotify.
async fn spotify_embed(kind: &str, id: &str) -> AppResult<Value> {
    let url = format!("https://open.spotify.com/embed/{kind}/{id}");
    let (status, text) = fetch_text(&url).await?;
    if !(200..300).contains(&status) {
        return Err(AppError::new(
            if status == 404 { 404 } else { 502 },
            "Ссылка Spotify не найдена.",
        ));
    }
    // Spotify отвечает 451-й страницей «недоступно в стране»: без понятного
    // текста пользователь не догадается, что дело в регионе, а не в ссылке.
    if text.contains("not currently available") || text.contains("\"status\":451") {
        return Err(AppError::new(
            451,
            "Spotify недоступен из вашей сети (региональное ограничение). \
             Подключите аккаунт Spotify в настройках — тогда метаданные берутся через API.",
        ));
    }
    spotify_entity_from_html(&text).ok_or_else(|| {
        AppError::not_found(
            "Не удалось прочитать страницу Spotify. Подключите аккаунт Spotify в настройках.",
        )
    })
}

/// `spotifyEntityCover`: обложка из `visualIdentity.image` или `coverArt.sources`.
fn spotify_entity_cover(entity: &Value) -> Value {
    if let Some(items) = get(get(entity, "visualIdentity"), "image")
        .as_array()
        .filter(|items| !items.is_empty())
    {
        let picked = pick_widest(items, "maxWidth");
        if truthy(&picked) {
            return picked;
        }
    }
    if let Some(items) = get(get(entity, "coverArt"), "sources")
        .as_array()
        .filter(|items| !items.is_empty())
    {
        if let Some(last) = items.last() {
            let url = get(last, "url");
            if truthy(url) {
                return url.clone();
            }
        }
    }
    Value::Null
}

/// `spotifyEntityTrack`: трек из embed-сущности.
fn spotify_entity_track(entity: &Value, fallback_artist: Option<&str>) -> Value {
    let uri_id = get(entity, "uri")
        .as_str()
        .map(|uri| uri.rsplit(':').next().unwrap_or("").to_string())
        .unwrap_or_default();

    let artists = match get(entity, "artists")
        .as_array()
        .filter(|items| !items.is_empty())
    {
        Some(items) => items
            .iter()
            .filter_map(|artist| non_empty(artist.get("name")))
            .collect::<Vec<&str>>()
            .join(", "),
        None => {
            let subtitle = get(entity, "subtitle");
            if truthy(subtitle) {
                js_display(subtitle)
            } else {
                fallback_artist
                    .filter(|text| !text.is_empty())
                    .unwrap_or("Spotify")
                    .to_string()
            }
        }
    };

    let id = if !uri_id.is_empty() {
        Value::String(uri_id)
    } else {
        let raw = get(entity, "id");
        if truthy(raw) {
            raw.clone()
        } else {
            Value::Null
        }
    };
    let title = first_text(
        &[get(entity, "name"), get(entity, "title")],
        "Без названия",
    );
    let cover = spotify_entity_cover(entity);
    let duration = match js_number(get(entity, "duration")) {
        Some(number) if number.is_finite() && number != 0.0 => num_value(number),
        _ => Value::Null,
    };
    let url = format!(
        "https://open.spotify.com/track/{}",
        js_display(&id)
    );

    json!({
        "type": "track",
        "source": "spotify",
        "id": id,
        "title": title,
        "artist": artists,
        "artwork": cover.clone(),
        "artworkFull": cover,
        "duration": duration,
        "url": url,
        "streamUrl": null,
        "genre": null,
        "premium": false,
        "needsResolve": true
    })
}

/* ------------------------------------------------------------------ */
/* Spotify: API-ветка (resolve для трека/альбома/плейлиста)           */
/* ------------------------------------------------------------------ */

/// `normalizeTrack` из spotify.js (локальная копия: в `spotify` она приватная).
fn spotify_track_from_api(track: &Value) -> Option<Value> {
    if !truthy(track) {
        return None;
    }
    if get(track, "type").as_str() == Some("episode") || truthy(get(track, "is_local")) {
        return None;
    }

    let linked_id = non_empty(Some(get(get(track, "linked_from"), "id")));
    let id = match non_empty(track.get("id")) {
        Some(text) => text.to_string(),
        None => linked_id?.to_string(),
    };

    let artist = match get(track, "artists")
        .as_array()
        .filter(|items| !items.is_empty())
    {
        Some(items) => items
            .iter()
            .filter_map(|item| non_empty(item.get("name")))
            .collect::<Vec<&str>>()
            .join(", "),
        None => "Spotify".to_string(),
    };

    let cover = api_pick_image(get(get(track, "album"), "images"));
    let title = first_text(&[get(track, "name")], "Без названия");
    let duration = match js_number(get(track, "duration_ms")) {
        Some(number) if number.is_finite() && number > 0.0 => num_value(number),
        _ => Value::Null,
    };
    let url = {
        let external = get(get(track, "external_urls"), "spotify");
        if truthy(external) {
            external.clone()
        } else {
            Value::String(format!("https://open.spotify.com/track/{id}"))
        }
    };

    Some(json!({
        "type": "track",
        "source": "spotify",
        "id": id,
        "title": title,
        "artist": artist,
        "artwork": cover.clone(),
        "artworkFull": cover,
        "duration": duration,
        "url": url,
        "streamUrl": null,
        "genre": null,
        "premium": false,
        "needsResolve": true
    }))
}

/// `normalizePlaylistTrack`: элемент списка треков плейлиста (с подменой обложки).
fn spotify_playlist_track_from_api(item: &Value, cover: &Value) -> Option<Value> {
    if !truthy(item) {
        return None;
    }
    let source = {
        let inner = get(item, "track");
        if truthy(inner) {
            inner
        } else {
            item
        }
    };
    let mut track = spotify_track_from_api(source)?;

    let has_artwork = get(&track, "artwork").clone();
    if !truthy(&has_artwork) && truthy(cover) {
        if let Some(object) = track.as_object_mut() {
            object.insert("artwork".to_string(), cover.clone());
            object.insert("artworkFull".to_string(), cover.clone());
        }
    }
    Some(track)
}

async fn spotify_api_track_view(id: &str) -> AppResult<Value> {
    let path = format!("tracks/{}", urlencoding::encode(id));
    let data = spotify::api_get(&path).await?;
    let Some(track) = spotify_track_from_api(&data) else {
        return Err(AppError::not_found("Трек Spotify не найден."));
    };

    Ok(json!({
        "type": "track",
        "source": "spotify",
        "title": get(&track, "title").clone(),
        "subtitle": get(&track, "artist").clone(),
        "artwork": get(&track, "artwork").clone(),
        "entries": [track],
        "next": null
    }))
}

async fn spotify_album_tracks(id: &str, meta: &Value) -> AppResult<Vec<Value>> {
    let mut entries: Vec<Value> = Vec::new();
    let mut offset: usize = 0;
    while offset < 500 {
        let path = format!(
            "albums/{}/tracks?limit=50&offset={offset}",
            urlencoding::encode(id)
        );
        let page = spotify::api_get(&path).await?;
        let items: Vec<Value> = page
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        for item in &items {
            let mut object = item.as_object().cloned().unwrap_or_default();
            object.insert("album".to_string(), meta.clone());
            if let Some(track) = spotify_track_from_api(&Value::Object(object)) {
                entries.push(track);
            }
        }

        if !truthy(get(&page, "next")) || items.is_empty() {
            break;
        }
        offset += items.len();
    }
    Ok(entries)
}

async fn spotify_api_album_view(id: &str) -> AppResult<Value> {
    let path = format!("albums/{}", urlencoding::encode(id));
    let meta = spotify::api_get(&path).await?;
    let cover = api_pick_image(get(&meta, "images"));
    let entries = spotify_album_tracks(id, &meta).await?;

    let artist = match get(&meta, "artists")
        .as_array()
        .filter(|items| !items.is_empty())
    {
        Some(items) => {
            let names = items
                .iter()
                .filter_map(|item| non_empty(item.get("name")))
                .collect::<Vec<&str>>()
                .join(", ");
            if names.is_empty() {
                "Spotify".to_string()
            } else {
                names
            }
        }
        None => "Spotify".to_string(),
    };
    let title = first_text(&[get(&meta, "name")], "Альбом Spotify");
    let url = {
        let external = get(get(&meta, "external_urls"), "spotify");
        if truthy(external) {
            external.clone()
        } else {
            Value::String(format!("https://open.spotify.com/album/{id}"))
        }
    };

    Ok(json!({
        "type": "playlist",
        "source": "spotify",
        "title": title.clone(),
        "subtitle": format!("{artist} · альбом"),
        "artwork": cover.clone(),
        "artworkFull": cover.clone(),
        "entries": entries,
        "next": null,
        "playlist": {
            "title": title,
            "url": url,
            "artist": artist,
            "isAlbum": true
        }
    }))
}

async fn spotify_playlist_tracks(id: &str, cover: &Value) -> AppResult<Vec<Value>> {
    let mut entries: Vec<Value> = Vec::new();
    let mut offset: usize = 0;
    while offset < 500 {
        let path = format!(
            "playlists/{}/tracks?limit=100&offset={offset}",
            urlencoding::encode(id)
        );
        let page = spotify::api_get(&path).await?;
        let items: Vec<Value> = page
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        for item in &items {
            if let Some(track) = spotify_playlist_track_from_api(item, cover) {
                entries.push(track);
            }
        }

        if !truthy(get(&page, "next")) || items.is_empty() {
            break;
        }
        offset += items.len();
    }
    Ok(entries)
}

async fn spotify_api_playlist_view(id: &str) -> AppResult<Value> {
    let path = format!("playlists/{}", urlencoding::encode(id));
    let meta = spotify::api_get(&path).await?;
    let cover = api_pick_image(get(&meta, "images"));
    let entries = spotify_playlist_tracks(id, &cover).await?;

    let title = first_text(&[get(&meta, "name")], "Плейлист Spotify");
    let owner = first_text(
        &[get(get(&meta, "owner"), "display_name")],
        "Spotify",
    );
    let url = {
        let external = get(get(&meta, "external_urls"), "spotify");
        if truthy(external) {
            external.clone()
        } else {
            Value::String(format!("https://open.spotify.com/playlist/{id}"))
        }
    };

    Ok(json!({
        "type": "playlist",
        "source": "spotify",
        "title": title.clone(),
        "subtitle": format!("{owner} · плейлист"),
        "artwork": cover.clone(),
        "artworkFull": cover.clone(),
        "entries": entries,
        "next": null,
        "playlist": {
            "title": title,
            "url": url,
            "artist": owner,
            "isAlbum": false
        }
    }))
}

/// `spotify.isConnected()`: сохранена ли cookie `sp_dc`.
fn spotify_connected() -> bool {
    settings().spotify_dc.is_some()
}

/// `spotify.resolve(ref)` — только типы, доступные через API.
async fn spotify_api_resolve(kind: &str, id: &str) -> AppResult<Value> {
    match kind {
        "track" => spotify_api_track_view(id).await,
        "album" => spotify_api_album_view(id).await,
        "playlist" => spotify_api_playlist_view(id).await,
        "user" => spotify::user_view(id, "playlists", 0).await,
        "collection" => spotify::profile("likes", 0).await,
        _ => Err(AppError::bad_request(
            "Неподдерживаемый тип ссылки Spotify.",
        )),
    }
}

/// GET /api/resolve при source=spotify: трек, альбом, плейлист, артист,
/// профиль или лайки. При подключённом Spotify сначала пробуем API,
/// при 401/403/404 — публичную embed-страницу.
pub async fn spotify_resolve(kind: &str, id: &str) -> AppResult<Value> {
    // Личные данные (профиль, лайки, свои плейлисты) доступны только через аккаунт.
    if kind == "user" {
        return spotify::user_view(id, "playlists", 0).await;
    }
    if kind == "collection" {
        return spotify::profile("likes", 0).await;
    }

    // Для треков, альбомов и плейлистов при подключённом Spotify сначала API:
    // так работают и приватные/свои плейлисты. Если не вышло — публичный embed.
    if spotify_connected() && matches!(kind, "track" | "album" | "playlist") {
        match spotify_api_resolve(kind, id).await {
            Ok(view) => return Ok(view),
            Err(err) if matches!(err.status, 401 | 403 | 404) => {}
            Err(err) => return Err(err),
        }
    }

    let entity = spotify_embed(kind, id).await?;

    if kind == "track" {
        let track = spotify_entity_track(&entity, None);
        return Ok(json!({
            "type": "track",
            "source": "spotify",
            "title": get(&track, "title").clone(),
            "subtitle": get(&track, "artist").clone(),
            "artwork": get(&track, "artwork").clone(),
            "entries": [track],
            "next": null
        }));
    }

    if kind == "album" || kind == "playlist" {
        let cover = spotify_entity_cover(&entity);
        let subtitle_raw = {
            let subtitle = get(&entity, "subtitle");
            if truthy(subtitle) {
                js_display(subtitle)
            } else {
                String::new()
            }
        };
        // `entity.subtitle || entity.name` — запасной исполнитель для треков.
        let artist_fallback = if subtitle_raw.is_empty() {
            first_text(&[get(&entity, "name")], "")
        } else {
            subtitle_raw.clone()
        };
        let list: Vec<Value> = get(&entity, "trackList")
            .as_array()
            .cloned()
            .unwrap_or_default();
        let entries: Vec<Value> = list
            .iter()
            .map(|item| {
                let mut object = item.as_object().cloned().unwrap_or_default();
                if !truthy(get(item, "visualIdentity")) {
                    object.insert(
                        "visualIdentity".to_string(),
                        get(&entity, "visualIdentity").clone(),
                    );
                }
                spotify_entity_track(&Value::Object(object), Some(artist_fallback.as_str()))
            })
            .collect();

        let title = first_text(&[get(&entity, "name"), get(&entity, "title")], "Spotify");
        let subtitle_prefix = if subtitle_raw.is_empty() {
            "Spotify".to_string()
        } else {
            subtitle_raw
        };
        let kind_label = if kind == "album" { "альбом" } else { "плейлист" };

        return Ok(json!({
            "type": "playlist",
            "source": "spotify",
            "title": title,
            "subtitle": format!("{subtitle_prefix} · {kind_label}"),
            "artwork": cover.clone(),
            "artworkFull": cover,
            "entries": entries,
            "next": null
        }));
    }

    if kind == "artist" {
        let artist_name = first_text(&[get(&entity, "name")], "");
        let fallback = if artist_name.is_empty() {
            None
        } else {
            Some(artist_name.as_str())
        };
        let list: Vec<Value> = get(&entity, "trackList")
            .as_array()
            .cloned()
            .unwrap_or_default();
        let entries: Vec<Value> = list
            .iter()
            .map(|item| spotify_entity_track(item, fallback))
            .collect();
        let title = if artist_name.is_empty() {
            "Артист".to_string()
        } else {
            artist_name
        };

        return Ok(json!({
            "type": "user",
            "source": "spotify",
            "title": title,
            "subtitle": "Топ треки",
            "artwork": spotify_entity_cover(&entity),
            "entries": entries,
            "next": null
        }));
    }

    Err(AppError::bad_request(
        "Неподдерживаемый тип ссылки Spotify.",
    ))
}

/* ------------------------------------------------------------------ */
/* Spotify-трек → источник на YouTube                                 */
/* ------------------------------------------------------------------ */

/// POST /api/resolve-stream: подбирает аудиоисточник для Spotify-трека.
///
/// Возвращает `streamUrl` (ссылка на YouTube), `artwork`, `duration` (мс),
/// а также `title`/`artist` найденного ролика — сервер берёт из ответа
/// `streamUrl`, `artwork` и `duration`.
pub async fn resolve_spotify_stream(track: &Value) -> AppResult<Value> {
    let artist = text_or(get(track, "artist"), "");
    let title = text_or(get(track, "title"), "");

    let Some(found) = youtube_best_match(&artist, &title).await? else {
        return Err(AppError::not_found(
            "Не нашёл этот трек на YouTube — попробуйте открыть его через поиск.",
        ));
    };

    let id = get(&found, "id");
    let stream_url = format!("https://www.youtube.com/watch?v={}", js_display(id));

    let found_title = text_or(get(&found, "title"), "");
    let out_title = if found_title.is_empty() {
        title
    } else {
        found_title
    };
    let found_artist = first_text(&[get(&found, "uploader"), get(&found, "channel")], "");
    let out_artist = if found_artist.is_empty() {
        artist
    } else {
        found_artist
    };

    Ok(json!({
        "source": "youtube",
        "streamUrl": stream_url.clone(),
        "url": stream_url,
        "id": id.clone(),
        "title": out_title,
        "artist": out_artist,
        "artwork": thumbnail(&found),
        "duration": duration_ms(get(&found, "duration"))
    }))
}
