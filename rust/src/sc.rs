//! Клиент SoundCloud API v2 — порт `resources/app/app/sc.js`.
//!
//! Умеет: получать `client_id` со страницы soundcloud.com, разрешать ссылки,
//! листать треки/лайки/плейлисты пользователя, искать, проверять OAuth-токен.
//! Все публичные функции возвращают JSON той же формы, что собирает JS-модуль.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use once_cell::sync::Lazy;
use regex::Regex;
use reqwest::{Method, Response, Url};
use serde_json::{json, Map, Value};
use tokio::sync::Mutex;

use crate::config::settings;
use crate::error::{AppError, AppResult};
use crate::http::USER_AGENT;

pub const AUTH_ERROR: &str =
    "Сессия SoundCloud недействительна. Подключите аккаунт заново (кнопка «Подключить»).";

const API_BASE: &str = "https://api-v2.soundcloud.com/";
const SITE_BASE: &str = "https://soundcloud.com";
const AUTH_API_BASE: &str = "https://api-auth.soundcloud.com";

const ACCEPT_LANGUAGE: &str = "ru-RU,ru;q=0.9,en-US;q=0.8,en;q=0.7";
const ACCEPT_JSON: &str = "application/json, text/plain, */*";
const ACCEPT_JSON_ONLY: &str = "application/json";

const ALLOWED_HOSTS: [&str; 6] = [
    "soundcloud.com",
    "www.soundcloud.com",
    "m.soundcloud.com",
    "api.soundcloud.com",
    "on.soundcloud.com",
    "snd.sc",
];

/// Заглушка «значения нет» — чтобы не тащить `Option` через всю нормализацию.
static NULL_VALUE: Value = Value::Null;

/* ------------------------------------------------------------------ */
/* Клиент, повторы, client_id                                         */
/* ------------------------------------------------------------------ */

/// Общий HTTP-клиент приложения (одно соединение, общий пул).
///
/// В crate единый клиент живёт в `crate::http::http()`; держим обращение
/// к нему в одном месте, чтобы точка замены была одна.
fn http_client() -> Arc<reqwest::Client> {
    crate::http::http()
}

async fn sleep_ms(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

/// `http()` из sc.js: 3 попытки (retries = 2) при сетевых ошибках,
/// заголовки user-agent/accept-language на каждом запросе.
async fn send(
    method: Method,
    url: Url,
    headers: Vec<(&'static str, String)>,
    body: Option<String>,
    retries: u32,
) -> Result<Response, reqwest::Error> {
    let client = http_client();
    let mut attempt: u32 = 0;
    loop {
        let mut request = client
            .request(method.clone(), url.clone())
            .header("user-agent", USER_AGENT)
            .header("accept-language", ACCEPT_LANGUAGE);
        for (name, value) in &headers {
            request = request.header(*name, value.as_str());
        }
        if let Some(payload) = body.as_deref() {
            request = request.body(payload.to_string());
        }
        match request.send().await {
            Ok(response) => return Ok(response),
            Err(err) => {
                if attempt >= retries {
                    return Err(err);
                }
                sleep_ms(400 * (u64::from(attempt) + 1)).await;
                attempt += 1;
            }
        }
    }
}

async fn json_body(response: Response) -> AppResult<Value> {
    let text = response.text().await.map_err(AppError::from)?;
    serde_json::from_str::<Value>(&text).map_err(AppError::from)
}

static CLIENT_ID: Lazy<Mutex<Option<String>>> = Lazy::new(|| Mutex::new(None));

static SCRIPT_SRC_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"<script[^>]+src="([^"]+)""#).expect("корректный regex script src"));

static CLIENT_ID_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"client_id\s*:\s*"([0-9a-zA-Z]{32})""#).expect("корректный regex client_id")
});

/// `fetchClientId`: ищет `client_id` в скриптах главной страницы SoundCloud.
async fn fetch_client_id(force: bool) -> AppResult<String> {
    let mut cached = CLIENT_ID.lock().await;
    if !force {
        if let Some(value) = cached.as_deref() {
            return Ok(value.to_string());
        }
    }

    let home_url = Url::parse("https://soundcloud.com/")
        .map_err(|_| AppError::new(502, "SoundCloud недоступен. Проверьте интернет-соединение."))?;
    let home = send(Method::GET, home_url, Vec::new(), None, 2)
        .await
        .map_err(AppError::from)?;
    if !home.status().is_success() {
        return Err(AppError::new(
            502,
            "SoundCloud недоступен. Проверьте интернет-соединение.",
        ));
    }
    let html = home.text().await.map_err(AppError::from)?;

    let mut scripts: Vec<String> = SCRIPT_SRC_RE
        .captures_iter(&html)
        .filter_map(|caps| caps.get(1).map(|m| m.as_str().to_string()))
        .collect();
    scripts.reverse();

    for src in scripts {
        let target = if src.starts_with("http") {
            src
        } else {
            format!("{SITE_BASE}{src}")
        };
        let Ok(url) = Url::parse(&target) else {
            continue;
        };
        let Ok(response) = send(Method::GET, url, Vec::new(), None, 2).await else {
            continue;
        };
        if !response.status().is_success() {
            continue;
        }
        let Ok(js) = response.text().await else {
            continue;
        };
        if let Some(found) = CLIENT_ID_RE
            .captures(&js)
            .and_then(|caps| caps.get(1))
            .map(|m| m.as_str().to_string())
        {
            *cached = Some(found.clone());
            return Ok(found);
        }
    }

    Err(AppError::new(
        502,
        "Не удалось получить ключ доступа SoundCloud. Обычно помогает повторить попытку через минуту.",
    ))
}

/* ------------------------------------------------------------------ */
/* api-v2                                                             */
/* ------------------------------------------------------------------ */

fn is_soundcloud_host(url: &Url) -> bool {
    match url.host_str() {
        Some(host) => host.to_ascii_lowercase().ends_with("soundcloud.com"),
        None => false,
    }
}

/// `new URL(pathname, API_BASE)` + проверка хоста из `apiCall`.
fn api_url(pathname: &str) -> AppResult<Url> {
    let parsed = if pathname.starts_with("http") {
        Url::parse(pathname)
    } else {
        Url::parse(API_BASE).and_then(|base| base.join(pathname))
    };
    let url = parsed.map_err(|_| AppError::bad_request("Недопустимый адрес запроса."))?;
    if !is_soundcloud_host(&url) {
        return Err(AppError::bad_request("Недопустимый адрес запроса."));
    }
    Ok(url)
}

/// `url.searchParams.set(...)`: порядок существующих параметров сохраняется,
/// значение существующего ключа заменяется (дубликаты убираются).
fn set_query(url: &mut Url, params: &[(&str, String)]) {
    let mut pairs: Vec<(String, String)> = url
        .query_pairs()
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();

    for (key, value) in params {
        let mut replaced = false;
        let mut next: Vec<(String, String)> = Vec::with_capacity(pairs.len() + 1);
        for (existing_key, existing_value) in pairs.drain(..) {
            if existing_key == *key {
                if replaced {
                    continue;
                }
                replaced = true;
                next.push((existing_key, value.clone()));
            } else {
                next.push((existing_key, existing_value));
            }
        }
        if !replaced {
            next.push(((*key).to_string(), value.clone()));
        }
        pairs = next;
    }

    let mut query = String::new();
    for (key, value) in &pairs {
        if !query.is_empty() {
            query.push('&');
        }
        query.push_str(&urlencoding::encode(key));
        query.push('=');
        query.push_str(&urlencoding::encode(value));
    }
    if query.is_empty() {
        url.set_query(None);
    } else {
        url.set_query(Some(&query));
    }
}

/// Запрос к api-v2 (`apiCall` в sc.js).
///
/// При 401/403 сначала одна повторная попытка с принудительно обновлённым
/// `client_id`, затем — ошибка (как двухшаговая рекурсия в JS).
async fn api_get(pathname: &str, query: &[(&str, String)], auth: bool) -> AppResult<Value> {
    let mut attempt: u8 = 0;
    loop {
        let client_id = fetch_client_id(attempt > 0).await?;

        let mut url = api_url(pathname)?;
        let mut params: Vec<(&str, String)> = vec![("client_id", client_id)];
        for (key, value) in query {
            params.push((*key, value.clone()));
        }
        set_query(&mut url, &params);

        let mut headers: Vec<(&'static str, String)> = vec![("accept", ACCEPT_JSON.to_string())];
        if auth {
            let token = settings().oauth_token.filter(|value| !value.is_empty());
            match token {
                Some(token) => headers.push(("authorization", format!("OAuth {token}"))),
                None => return Err(AppError::unauthorized(AUTH_ERROR)),
            }
        }

        let response = send(Method::GET, url, headers, None, 2)
            .await
            .map_err(|err| {
                AppError::new(
                    502,
                    format!("Сетевая ошибка при обращении к SoundCloud: {err}"),
                )
            })?;

        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            if attempt == 0 {
                attempt = 1;
                sleep_ms(150).await;
                continue;
            }
            let message = if auth {
                AUTH_ERROR
            } else {
                "SoundCloud отклонил запрос. Попробуйте ещё раз через минуту."
            };
            return Err(AppError::new(status.as_u16(), message));
        }
        if status == reqwest::StatusCode::NOT_FOUND {
            return Err(AppError::not_found(
                "Ничего не найдено по этой ссылке. Проверьте, что трек не удалён.",
            ));
        }
        if !status.is_success() {
            return Err(AppError::new(
                status.as_u16(),
                format!("SoundCloud вернул ошибку {}. Попробуйте позже.", status.as_u16()),
            ));
        }
        return json_body(response).await;
    }
}

/* ------------------------------------------------------------------ */
/* Нормализация                                                       */
/* ------------------------------------------------------------------ */

/// `null`, `false`, `0`, `""` — «ложь» по правилам JS.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number
            .as_f64()
            .map(|parsed| parsed != 0.0 && !parsed.is_nan())
            .unwrap_or(true),
        Value::String(text) => !text.is_empty(),
        _ => true,
    }
}

fn get<'a>(value: &'a Value, key: &str) -> &'a Value {
    value.get(key).unwrap_or(&NULL_VALUE)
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

/// `Number(value)` в терминах JS: `null` → 0, `""` → 0, мусор → NaN (`None`).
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

/// `Number(...)` в JSON. Нечисловое значение превращается в `null`
/// (так `JSON.stringify` печатает `NaN`).
fn number_value(value: &Value) -> Value {
    match js_number(value) {
        Some(parsed) if parsed.is_finite() => {
            if parsed.fract() == 0.0 && parsed.abs() < 9_007_199_254_740_992.0 {
                Value::from(parsed as i64)
            } else {
                serde_json::Number::from_f64(parsed)
                    .map(Value::Number)
                    .unwrap_or(Value::Null)
            }
        }
        _ => Value::Null,
    }
}

/// `(value || default).trim()`.
fn text_or(value: Option<&Value>, default: &str) -> String {
    match value {
        Some(item) if truthy(item) => js_display(item).trim().to_string(),
        _ => default.to_string(),
    }
}

/// `value || null`.
fn opt_truthy(value: Option<&Value>) -> Value {
    match value {
        Some(item) if truthy(item) => item.clone(),
        _ => Value::Null,
    }
}

static ARTWORK_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)-(large|t\d+x\d+|crop|badge|mini|tiny|small|original|t67x67)\.(jpg|jpeg|png)$")
        .expect("корректный regex обложки")
});

/// Подменяет размер обложки в ссылке CDN.
fn artwork(url: Option<&Value>, size: &str) -> Value {
    let Some(link) = url.and_then(Value::as_str) else {
        return Value::Null;
    };
    if link.is_empty() {
        return Value::Null;
    }
    let replacement = format!("-{size}.$2");
    Value::String(ARTWORK_RE.replace(link, replacement.as_str()).into_owned())
}

fn track_url(track: &Value) -> Value {
    let permalink_url = get(track, "permalink_url");
    if truthy(permalink_url) {
        return permalink_url.clone();
    }
    let user = get(track, "user");
    let user_permalink = get(user, "permalink");
    if truthy(user_permalink) {
        return Value::String(format!(
            "{SITE_BASE}/{}/{}",
            js_display(user_permalink),
            js_display(get(track, "permalink"))
        ));
    }
    Value::Null
}

fn normalize_track(track: &Value) -> Value {
    if !truthy(track) {
        return Value::Null;
    }
    let user = get(track, "user");
    let policy = get(track, "policy").as_str().unwrap_or("");

    let duration_source = {
        let duration = get(track, "duration");
        if truthy(duration) {
            duration
        } else {
            let full_duration = get(track, "full_duration");
            if truthy(full_duration) {
                full_duration
            } else {
                &NULL_VALUE
            }
        }
    };

    let streamable = !matches!(get(track, "streamable"), Value::Bool(false));

    let id = get(track, "id").clone();
    let title = text_or(track.get("title"), "Без названия");
    let artist = text_or(user.get("username"), "Неизвестный автор");
    let artist_url = opt_truthy(user.get("permalink_url"));
    let cover = artwork(track.get("artwork_url"), "t500x500");
    let cover_full = artwork(track.get("artwork_url"), "original");
    let duration = number_value(duration_source);
    let url = track_url(track);
    let genre = opt_truthy(track.get("genre"));
    let created_at = opt_truthy(track.get("created_at"));
    let premium = policy == "SNIP" || policy == "BLOCK";
    let downloadable = truthy(get(track, "downloadable"));

    json!({
        "type": "track",
        "source": "soundcloud",
        "id": id,
        "title": title,
        "artist": artist,
        "artistUrl": artist_url,
        "artwork": cover,
        "artworkFull": cover_full,
        "duration": duration,
        "url": url,
        "genre": genre,
        "createdAt": created_at,
        "premium": premium,
        "downloadable": downloadable,
        "streamable": streamable
    })
}

fn normalize_playlist(playlist: &Value) -> Value {
    if !truthy(playlist) {
        return Value::Null;
    }
    let user = get(playlist, "user");
    let artist = {
        let username = get(user, "username");
        if truthy(username) {
            username.clone()
        } else {
            Value::String("SoundCloud".to_string())
        }
    };
    let track_count = {
        let raw = get(playlist, "track_count");
        if truthy(raw) {
            number_value(raw)
        } else {
            let length = playlist
                .get("tracks")
                .and_then(Value::as_array)
                .map(|items| items.len())
                .unwrap_or(0);
            if length > 0 {
                Value::from(length)
            } else {
                Value::from(0)
            }
        }
    };
    let duration = {
        let raw = get(playlist, "duration");
        if truthy(raw) {
            number_value(raw)
        } else {
            Value::from(0)
        }
    };

    let id = get(playlist, "id").clone();
    let title = text_or(playlist.get("title"), "Плейлист");
    let artist_url = opt_truthy(user.get("permalink_url"));
    let cover = artwork(playlist.get("artwork_url"), "t500x500");
    let cover_full = artwork(playlist.get("artwork_url"), "original");
    let url = opt_truthy(playlist.get("permalink_url"));
    let is_album = truthy(get(playlist, "is_album"));

    json!({
        "type": "playlist",
        "id": id,
        "title": title,
        "artist": artist,
        "artistUrl": artist_url,
        "artwork": cover,
        "artworkFull": cover_full,
        "trackCount": track_count,
        "duration": duration,
        "url": url,
        "isAlbum": is_album
    })
}

/// Элемент ленты лайков может быть обёрткой `{kind:'like', track|playlist}`.
fn normalize_feed_item(item: &Value) -> Value {
    if !truthy(item) {
        return Value::Null;
    }
    let kind = get(item, "kind").as_str().unwrap_or("");
    if kind == "like" {
        if truthy(get(item, "track")) {
            return normalize_track(get(item, "track"));
        }
        if truthy(get(item, "playlist")) {
            return normalize_playlist(get(item, "playlist"));
        }
        return Value::Null;
    }
    if kind == "track" || truthy(get(item, "track")) {
        let source = get(item, "track");
        return normalize_track(if truthy(source) { source } else { item });
    }
    if kind == "playlist" || truthy(get(item, "playlist")) {
        let source = get(item, "playlist");
        return normalize_playlist(if truthy(source) { source } else { item });
    }
    if kind == "user" {
        return Value::Null;
    }
    normalize_track(item)
}

/* ------------------------------------------------------------------ */
/* Ссылки                                                             */
/* ------------------------------------------------------------------ */

/// Ключ для дедупликации/склейки id — сравниваем по JSON-представлению.
fn id_key(value: &Value) -> String {
    value.to_string()
}

fn merge_objects(base: &Value, over: &Value) -> Value {
    let mut merged: Map<String, Value> = match base {
        Value::Object(map) => map.clone(),
        _ => Map::new(),
    };
    if let Value::Object(map) = over {
        for (key, value) in map {
            merged.insert(key.clone(), value.clone());
        }
    }
    Value::Object(merged)
}

/// В плейлистах часть треков приходит без permalink_url — добираем пачками по 50.
async fn hydrate_tracks(raw_tracks: Vec<Value>) -> Vec<Value> {
    let tracks: Vec<Value> = raw_tracks
        .into_iter()
        .filter(|item| truthy(item))
        .collect();

    let mut ids: Vec<Value> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for track in &tracks {
        let id = get(track, "id");
        if truthy(id) && seen.insert(id_key(id)) {
            ids.push(id.clone());
        }
    }
    if ids.is_empty() {
        return tracks;
    }

    let mut by_id: HashMap<String, Value> = HashMap::new();
    for chunk in ids.chunks(50) {
        let joined = chunk
            .iter()
            .map(js_display)
            .collect::<Vec<String>>()
            .join(",");
        let Ok(data) = api_get("tracks", &[("ids", joined)], false).await else {
            continue;
        };
        let Some(items) = data.as_array() else {
            continue;
        };
        for track in items {
            let id = get(track, "id");
            if truthy(id) {
                by_id.insert(id_key(id), track.clone());
            }
        }
    }

    tracks
        .into_iter()
        .map(|track| {
            let id = get(&track, "id");
            match by_id.get(&id_key(id)) {
                Some(fetched) => merge_objects(&track, fetched),
                None => track,
            }
        })
        .collect()
}

/// `(tracks || []).map(item => (item && item.track) || item)`.
fn playlist_raw_tracks(data: &Value) -> Vec<Value> {
    data.get("tracks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|item| {
            let inner = item.get("track").cloned().unwrap_or(Value::Null);
            if truthy(&inner) {
                inner
            } else {
                item
            }
        })
        .collect()
}

fn playlist_entries(hydrated: Vec<Value>) -> Vec<Value> {
    let mut entries: Vec<Value> = Vec::new();
    for item in &hydrated {
        let track = normalize_track(item);
        if truthy(&track) && truthy(get(&track, "url")) {
            entries.push(track);
        }
    }
    entries
}

/// `validNext`: отдаём `next_href` как есть, если это ссылка на soundcloud.com.
fn valid_next(href: &Value) -> Value {
    let Some(raw) = href.as_str() else {
        return Value::Null;
    };
    if raw.is_empty() {
        return Value::Null;
    }
    match Url::parse(raw) {
        Ok(parsed) if is_soundcloud_host(&parsed) => Value::String(raw.to_string()),
        _ => Value::Null,
    }
}

static URL_IN_TEXT_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"(?i)https?://[^\s"'<>]+"#).expect("корректный regex url"));

static BARE_URL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?i)^(?:www\.|m\.)?(?:soundcloud\.com|on\.soundcloud\.com|snd\.sc)/[^\s"'<>]*$"#)
        .expect("корректный regex ссылки")
});

fn extract_url(raw: &str) -> Option<String> {
    if let Some(found) = URL_IN_TEXT_RE.find(raw) {
        return Some(found.as_str().to_string());
    }
    let trimmed = raw.trim();
    if BARE_URL_RE.is_match(trimmed) {
        return Some(format!("https://{trimmed}"));
    }
    None
}

/// Короткие ссылки on.soundcloud.com редиректят на канонический адрес.
async fn shorten_to_canonical(url: &str) -> String {
    let Ok(parsed) = Url::parse(url) else {
        return url.to_string();
    };
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    if host != "on.soundcloud.com" && host != "snd.sc" {
        return url.to_string();
    }
    match send(Method::GET, parsed, Vec::new(), None, 2).await {
        Ok(response) => {
            let final_url = response.url().clone();
            if final_url.as_str().contains("soundcloud.com") {
                final_url.to_string()
            } else {
                url.to_string()
            }
        }
        Err(_) => url.to_string(),
    }
}

async fn normalize_input(raw: &str) -> AppResult<String> {
    let Some(found) = extract_url(raw) else {
        return Err(AppError::bad_request(
            "Это не похоже на ссылку SoundCloud. Вставьте адрес трека, плейлиста или профиля.",
        ));
    };
    let url = shorten_to_canonical(&found).await;
    let parsed = Url::parse(&url).map_err(|_| AppError::bad_request("Некорректная ссылка."))?;

    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    if !ALLOWED_HOSTS.contains(&host.as_str()) {
        return Err(AppError::bad_request(
            "Поддерживаются только ссылки soundcloud.com.",
        ));
    }

    let path = parsed.path().trim_end_matches('/');
    if path.is_empty() {
        return Err(AppError::bad_request("В ссылке нет пути."));
    }
    Ok(format!("{SITE_BASE}{path}"))
}

/// `detectResource`: какой раздел профиля открывать по ссылке.
fn detect_resource(url: &str) -> String {
    let path = url.replace(SITE_BASE, "");
    let mut parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    if parts.first().map(|part| *part == "api.soundcloud.com").unwrap_or(false) {
        parts.remove(0);
    }
    let last = parts.last().copied().unwrap_or("");
    if matches!(
        last,
        "likes" | "tracks" | "sets" | "playlists" | "albums" | "reposts" | "spotlight"
    ) {
        if last == "sets" {
            "playlists".to_string()
        } else {
            last.to_string()
        }
    } else {
        "tracks".to_string()
    }
}

fn resource_label(resource: &str) -> &'static str {
    match resource {
        "likes" => "Лайки",
        "playlists" => "Плейлисты",
        "reposts" => "Репосты",
        _ => "Треки",
    }
}

/* ------------------------------------------------------------------ */
/* Публичные методы                                                   */
/* ------------------------------------------------------------------ */

/// GET /api/resolve для SoundCloud: трек, плейлист, профиль/лайки.
#[allow(dead_code)]
pub async fn resolve(url: &str) -> AppResult<Value> {
    let normalized = normalize_input(url).await?;
    let data = api_get("resolve", &[("url", normalized.clone())], false).await?;
    let kind = get(&data, "kind").as_str().unwrap_or("");

    match kind {
        "track" => {
            let track = normalize_track(&data);
            let title = get(&track, "artist").clone();
            let subtitle = get(&track, "title").clone();
            let cover = get(&track, "artwork").clone();
            let entries = vec![track.clone()];
            Ok(json!({
                "type": "track",
                "title": title,
                "subtitle": subtitle,
                "artwork": cover,
                "entries": entries,
                "next": Value::Null,
                "track": track
            }))
        }
        "playlist" => {
            // resolve отдаёт только первые ~5 треков — догружаем полный плейлист.
            let mut full = data.clone();
            let tracks_is_array = data.get("tracks").map(Value::is_array).unwrap_or(false);
            let tracks_length = data
                .get("tracks")
                .and_then(Value::as_array)
                .map(|items| items.len())
                .unwrap_or(0);
            let track_count = {
                let raw = get(&data, "track_count");
                if truthy(raw) {
                    js_number(raw).unwrap_or(0.0)
                } else {
                    0.0
                }
            };
            if !tracks_is_array || (tracks_length as f64) < track_count {
                let playlist_id = js_display(&data.get("id").cloned().unwrap_or(Value::Null));
                if let Ok(full_playlist) =
                    api_get(&format!("playlists/{playlist_id}"), &[], false).await
                {
                    full = full_playlist;
                }
            }

            let playlist = normalize_playlist(&full);
            let is_album = get(&playlist, "isAlbum").as_bool().unwrap_or(false);
            let hydrated = hydrate_tracks(playlist_raw_tracks(&full)).await;
            let entries = playlist_entries(hydrated);
            let subtitle = format!(
                "{}{}",
                js_display(get(&playlist, "artist")),
                if is_album { " · альбом" } else { " · плейлист" }
            );
            let playlist_title = get(&playlist, "title").clone();
            let cover = get(&playlist, "artwork").clone();
            let cover_full = get(&playlist, "artworkFull").clone();
            let total = get(&playlist, "trackCount").clone();

            Ok(json!({
                "type": "playlist",
                "title": playlist_title,
                "subtitle": subtitle,
                "artwork": cover,
                "artworkFull": cover_full,
                "entries": entries,
                "total": total,
                "next": Value::Null,
                "playlist": playlist
            }))
        }
        "user" => {
            let resource = detect_resource(&normalized);
            let avatar = artwork(data.get("avatar_url"), "t500x500");
            let user_id_value = get(&data, "id").clone();
            let username = get(&data, "username").clone();
            let permalink = get(&data, "permalink").clone();
            let followers = get(&data, "followers_count").clone();
            let user_track_count = get(&data, "track_count").clone();
            let user_url = get(&data, "permalink_url").clone();
            let user = json!({
                "id": user_id_value,
                "username": username,
                "permalink": permalink,
                "avatar": avatar,
                "followers": followers,
                "trackCount": user_track_count,
                "url": user_url
            });
            let list_resource = if resource == "albums" {
                "playlists"
            } else {
                resource.as_str()
            };
            let user_id = js_display(get(&data, "id"));
            let page = list_user(&user_id, list_resource, None).await?;
            let title = get(&user, "username").clone();
            let subtitle = resource_label(&resource);
            let cover = get(&user, "avatar").clone();
            let entries = get(&page, "entries").clone();
            let next = get(&page, "next").clone();
            Ok(json!({
                "type": "user",
                "title": title,
                "subtitle": subtitle,
                "artwork": cover,
                "entries": entries,
                "next": next,
                "user": user,
                "resource": resource
            }))
        }
        _ => Err(AppError::bad_request(
            "Не удалось распознать ссылку. Поддерживаются треки, плейлисты и профили.",
        )),
    }
}

/// GET /api/search?source=soundcloud
#[allow(dead_code)]
pub async fn search_tracks(query: &str, cursor: Option<&str>) -> AppResult<Value> {
    let data = match cursor.filter(|value| !value.is_empty()) {
        Some(cursor) => api_get(cursor, &[], false).await?,
        None => {
            let params = [
                ("q", query.to_string()),
                ("limit", "30".to_string()),
                ("linked_partitioning", "1".to_string()),
                ("app_version", "1750000000".to_string()),
            ];
            api_get("search/tracks", &params, false).await?
        }
    };

    let collection = data
        .get("collection")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut entries: Vec<Value> = Vec::new();
    for item in &collection {
        let track = normalize_track(item);
        if truthy(&track) && truthy(get(&track, "url")) {
            entries.push(track);
        }
    }

    let next = valid_next(get(&data, "next_href"));

    Ok(json!({
        "entries": entries,
        "next": next
    }))
}

/// GET /api/user — resource: "tracks" | "likes" | "playlists"
#[allow(dead_code)]
pub async fn list_user(user_id: &str, resource: &str, cursor: Option<&str>) -> AppResult<Value> {
    let endpoint = match resource {
        "likes" => format!("users/{user_id}/likes"),
        "playlists" => format!("users/{user_id}/playlists"),
        "reposts" => format!("stream/users/{user_id}/reposts"),
        _ => format!("users/{user_id}/tracks"),
    };

    let data = match cursor.filter(|value| !value.is_empty()) {
        Some(cursor) => api_get(cursor, &[], false).await?,
        None => {
            let params = [
                ("limit", "50".to_string()),
                ("linked_partitioning", "1".to_string()),
            ];
            api_get(&endpoint, &params, false).await?
        }
    };

    let collection = data
        .get("collection")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut entries: Vec<Value> = Vec::new();
    for item in &collection {
        let entry = if resource == "likes" {
            normalize_feed_item(item)
        } else if get(item, "kind").as_str() == Some("playlist") || resource == "playlists" {
            normalize_playlist(item)
        } else {
            normalize_track(item)
        };
        if truthy(&entry) {
            entries.push(entry);
        }
    }

    let next = valid_next(get(&data, "next_href"));

    Ok(json!({
        "entries": entries,
        "next": next,
        "resource": resource
    }))
}

/// GET /api/playlist/:id
#[allow(dead_code)]
pub async fn list_playlist_tracks(playlist_id: &str, cursor: Option<&str>) -> AppResult<Value> {
    let data = match cursor.filter(|value| !value.is_empty()) {
        Some(cursor) => api_get(cursor, &[], false).await?,
        None => api_get(&format!("playlists/{playlist_id}"), &[], false).await?,
    };

    let hydrated = hydrate_tracks(playlist_raw_tracks(&data)).await;
    let entries = playlist_entries(hydrated);

    let next = valid_next(get(&data, "next_href"));
    let playlist = normalize_playlist(&data);

    Ok(json!({
        "entries": entries,
        "next": next,
        "playlist": playlist
    }))
}

/// `me()` из sc.js: `Ok(None)`, если токена нет или SoundCloud ответил не-2xx.
async fn me_optional(token_override: Option<&str>) -> AppResult<Option<Value>> {
    let token = match token_override.filter(|value| !value.is_empty()) {
        Some(token) => token.to_string(),
        None => {
            let saved = settings().oauth_token;
            match saved.filter(|value| !value.is_empty()) {
                Some(token) => token,
                None => return Ok(None),
            }
        }
    };

    let client_id = fetch_client_id(false).await?;
    let mut url = Url::parse(API_BASE)
        .and_then(|base| base.join("me"))
        .map_err(|_| AppError::bad_request("Недопустимый адрес запроса."))?;
    set_query(&mut url, &[("client_id", client_id)]);

    let headers: Vec<(&'static str, String)> = vec![
        ("accept", ACCEPT_JSON_ONLY.to_string()),
        ("authorization", format!("OAuth {token}")),
    ];
    let response = send(Method::GET, url, headers, None, 2)
        .await
        .map_err(AppError::from)?;
    if !response.status().is_success() {
        return Ok(None);
    }
    let data = json_body(response).await?;

    let id = get(&data, "id").clone();
    let username = get(&data, "username").clone();
    let permalink = get(&data, "permalink").clone();
    let avatar = artwork(data.get("avatar_url"), "t200x200");
    let followers = get(&data, "followers_count").clone();
    let track_count = get(&data, "track_count").clone();
    let url = get(&data, "permalink_url").clone();

    Ok(Some(json!({
        "id": id,
        "username": username,
        "permalink": permalink,
        "avatar": avatar,
        "followers": followers,
        "trackCount": track_count,
        "url": url
    })))
}

/// Проверка oauth_token: возвращает (рабочий_токен, объект пользователя).
///
/// Как и `verifyToken` в sc.js, токен проверяется через api-auth (тот же способ,
/// что использует yt-dlp).
#[allow(dead_code)]
pub async fn verify_token(token: &str) -> AppResult<(String, Value)> {
    if token.is_empty() {
        return Err(AppError::bad_request("Пустой токен."));
    }
    static OAUTH_PREFIX_RE: Lazy<Regex> =
        Lazy::new(|| Regex::new(r"(?i)^OAuth\s+").expect("корректный regex OAuth"));
    let normalized = OAUTH_PREFIX_RE.replace(token.trim(), "").to_string();

    let client_id = fetch_client_id(false).await?;
    let mut url = Url::parse(&format!("{AUTH_API_BASE}/connect/session"))
        .map_err(|_| AppError::bad_request("Недопустимый адрес запроса."))?;
    set_query(&mut url, &[("client_id", client_id)]);

    let body = json!({ "session": { "access_token": normalized.clone() } }).to_string();
    let headers: Vec<(&'static str, String)> =
        vec![("content-type", ACCEPT_JSON_ONLY.to_string())];
    let response = send(Method::POST, url, headers, Some(body), 2)
        .await
        .map_err(|err| {
            AppError::new(
                502,
                format!("Не удалось связаться с SoundCloud: {err}"),
            )
        })?;

    if !response.status().is_success() {
        return Err(AppError::unauthorized(
            "Токен недействителен или устарел. Скопируйте oauth_token заново.",
        ));
    }

    let user = me_optional(Some(normalized.as_str())).await?;
    match user {
        Some(user) => Ok((normalized, user)),
        None => Err(AppError::unauthorized(
            "Токен принят, но профиль не получен. Попробуйте ещё раз.",
        )),
    }
}

/// Текущий пользователь по сохранённому токену.
#[allow(dead_code)]
pub async fn get_me() -> AppResult<Value> {
    match me_optional(None).await? {
        Some(user) => Ok(user),
        None => Err(AppError::unauthorized(AUTH_ERROR)),
    }
}
