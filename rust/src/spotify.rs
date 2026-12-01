//! Spotify: личный аккаунт через cookie `sp_dc` — порт
//! `resources/app/app/spotify.js`.
//!
//! Даёт доступ к `/me`, лайкам, профилю и плейлистам без OAuth-приложения.
//! Аудио по-прежнему берётся с YouTube (см. `platforms.resolveSpotifyStream`).

#![allow(dead_code)]

use std::sync::RwLock;
use std::time::{SystemTime, UNIX_EPOCH};

use once_cell::sync::Lazy;
use regex::Regex;
use reqwest::Url;
use serde_json::{json, Value};

use crate::error::{AppError, AppResult};
use crate::http::{http, ACCEPT_LANGUAGE, USER_AGENT};

const API_BASE: &str = "https://api.spotify.com/v1/";
const TOKEN_URL: &str =
    "https://open.spotify.com/get_access_token?reason=transport&productType=web_player";
const TOKEN_LIFETIME_MS: u64 = 30 * 60 * 1000;
/// DPI и VPN иногда рвут TLS-соединение, поэтому советуем проверить сеть.
const CONNECT_ERROR: &str = "Не удалось соединиться со Spotify. Проверьте интернет и включите \
     VPN или системный прокси — Spotify недоступен в некоторых регионах.";

/// Заглушка «значения нет» — чтобы не тащить `Option` через всю нормализацию.
static NULL_VALUE: Value = Value::Null;

fn get<'a>(value: &'a Value, key: &str) -> &'a Value {
    value.get(key).unwrap_or(&NULL_VALUE)
}

fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().map(|n| n != 0.0).unwrap_or(false),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn non_empty(value: Option<&Value>) -> Option<&str> {
    // Как `value || fallback` в JS: пустая строка — «нет значения», остальное не трогаем.
    value
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

/// `Number(value)` для неотрицательных целых.
fn number_u64(value: &Value) -> Option<u64> {
    if let Some(number) = value.as_u64() {
        return Some(number);
    }
    if let Some(number) = value.as_i64() {
        return u64::try_from(number).ok();
    }
    if let Some(number) = value.as_f64() {
        if number.is_finite() && number >= 0.0 {
            return Some(number as u64);
        }
        return None;
    }
    if let Some(text) = value.as_str() {
        if let Ok(number) = text.trim().parse::<f64>() {
            if number.is_finite() && number >= 0.0 {
                return Some(number as u64);
            }
        }
    }
    None
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/* ------------------------------------------------------------------ */
/* Кэш токена и профиля                                               */
/* ------------------------------------------------------------------ */

#[derive(Default)]
struct SpotifyState {
    token: Option<String>,
    expires_at_ms: u64,
    user: Option<Value>,
    dc: Option<String>,
}

static STATE: Lazy<RwLock<SpotifyState>> = Lazy::new(|| RwLock::new(SpotifyState::default()));

fn cached_token() -> Option<(String, u64)> {
    STATE.read().ok().and_then(|state| {
        state
            .token
            .clone()
            .map(|token| (token, state.expires_at_ms))
    })
}

fn store_token(token: String, expires_at_ms: u64) {
    if let Ok(mut state) = STATE.write() {
        state.token = Some(token);
        state.expires_at_ms = expires_at_ms;
    }
}

fn clear_token() {
    if let Ok(mut state) = STATE.write() {
        state.token = None;
        state.expires_at_ms = 0;
    }
}

fn cached_user(dc: Option<&str>) -> Option<Value> {
    STATE.read().ok().and_then(|state| {
        if state.dc.as_deref() == dc {
            state.user.clone()
        } else {
            None
        }
    })
}

fn store_user(user: Value, dc: Option<String>) {
    if let Ok(mut state) = STATE.write() {
        state.user = Some(user);
        state.dc = dc;
    }
}

fn clear_user() {
    if let Ok(mut state) = STATE.write() {
        state.user = None;
        state.dc = None;
    }
}

fn clear_all() {
    if let Ok(mut state) = STATE.write() {
        state.token = None;
        state.expires_at_ms = 0;
        state.user = None;
        state.dc = None;
    }
}

/* ------------------------------------------------------------------ */
/* Cookie и токен                                                     */
/* ------------------------------------------------------------------ */

/// `sp_dc=…` в cookie, cURL, JSON или просто значение.
static DC_VALUE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?i)(?:^|[^A-Za-z0-9_]+)sp_dc=([^;\s"']+)"#).expect("корректный regex sp_dc")
});

/// Вложенный `sp_dc=…` внутри JSON-поля (`extractDc`, ветка JSON).
static NESTED_DC_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)sp_dc=([^;\s]+)").expect("корректный regex sp_dc nested"));

static COOKIE_PREFIX_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)^cookie:\s*").expect("корректный regex cookie:"));

static BARE_DC_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^[A-Za-z0-9._%+-]{20,}$").expect("корректный regex sp_dc"));

fn decode_uri(value: &str) -> String {
    urlencoding::decode(value)
        .map(|decoded| decoded.into_owned())
        .unwrap_or_else(|_| value.to_string())
}

/// Достаёт `sp_dc` из строки cookie, JSON или просто значения.
pub fn extract_dc(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let value = COOKIE_PREFIX_RE.replace(trimmed, "").to_string();

    if let Some(caps) = DC_VALUE_RE.captures(&value) {
        if let Some(found) = caps.get(1) {
            return Some(decode_uri(found.as_str()));
        }
    }

    if let Ok(json) = serde_json::from_str::<Value>(&value) {
        let field = ["sp_dc", "spDc", "cookie"]
            .iter()
            .find_map(|key| json.get(*key).filter(|item| is_truthy(item)));
        if let Some(field) = field {
            if let Some(text) = field.as_str() {
                if !text.trim().is_empty() {
                    if let Some(caps) = NESTED_DC_RE.captures(text) {
                        if let Some(found) = caps.get(1) {
                            return Some(found.as_str().to_string());
                        }
                    }
                    return Some(text.trim().to_string());
                }
            }
        }
    }

    if BARE_DC_RE.is_match(&value) {
        return Some(value);
    }

    None
}

struct TokenInfo {
    token: String,
    expires_at_ms: u64,
}

/// Отправляет запрос токена с повторами: сеть (особенно через VPN/DPI)
/// иногда рвёт TLS-соединение, и одна неудачная попытка ещё не приговор.
async fn send_token_request(dc: &str) -> Result<reqwest::Response, reqwest::Error> {
    let mut last_error = None;
    for attempt in 0..3u64 {
        let result = http()
            .get(TOKEN_URL)
            .header("user-agent", USER_AGENT)
            .header("accept", "application/json")
            .header("accept-language", ACCEPT_LANGUAGE)
            .header("app-platform", "WebPlayer")
            .header("origin", "https://open.spotify.com")
            .header("referer", "https://open.spotify.com/")
            .header("cookie", format!("sp_dc={dc}"))
            .send()
            .await;

        match result {
            Ok(response) => return Ok(response),
            Err(err) => {
                last_error = Some(err);
                if attempt < 2 {
                    let delay = 600 * (attempt + 1);
                    tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                }
            }
        }
    }
    Err(last_error.expect("цикл всегда выполняет хотя бы одну попытку"))
}

async fn request_access_token(dc: &str) -> AppResult<TokenInfo> {
    let response = send_token_request(dc)
        .await
        .map_err(|_| AppError::new(502, CONNECT_ERROR))?;

    let status = response.status().as_u16();
    let text = response
        .text()
        .await
        .map_err(|_| AppError::new(502, CONNECT_ERROR))?;

    // Varnish отдаёт такую страницу, когда Spotify недоступен в регионе.
    if status == 451 || (status == 403 && (text.contains("URL Blocked") || text.contains("54113"))) {
        return Err(AppError::new(
            403,
            "Spotify недоступен в вашем регионе. Включите VPN или системный прокси \
             и повторите — cookie sp_dc останется рабочей.",
        ));
    }

    if !(200..300).contains(&status) {
        let code = if status == 401 || status == 403 {
            401
        } else {
            502
        };
        return Err(AppError::new(
            code,
            "Spotify не принял cookie sp_dc. Войдите на open.spotify.com и скопируйте cookie заново.",
        ));
    }

    let data: Value = serde_json::from_str(&text)
        .map_err(|_| AppError::new(502, "Spotify вернул неожиданный ответ. Попробуйте ещё раз."))?;

    let token = data
        .get("accessToken")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty());
    let anonymous = data.get("isAnonymous").map(is_truthy).unwrap_or(false);

    let Some(token) = token else {
        return Err(AppError::new(
            401,
            "Cookie sp_dc не дала доступ к аккаунту. Войдите на open.spotify.com и повторите.",
        ));
    };
    if anonymous {
        return Err(AppError::new(
            401,
            "Cookie sp_dc не дала доступ к аккаунту. Войдите на open.spotify.com и повторите.",
        ));
    }

    let expires_at_ms = data
        .get("accessTokenExpirationTimestampMs")
        .and_then(number_u64)
        .filter(|value| *value > 0)
        .unwrap_or_else(|| now_ms() + TOKEN_LIFETIME_MS);

    Ok(TokenInfo {
        token: token.to_string(),
        expires_at_ms,
    })
}

/// Рабочий access token: из кэша или новый по сохранённому `sp_dc`.
async fn get_token(force: bool) -> AppResult<String> {
    let settings = crate::config::settings();
    let Some(dc) = settings.spotify_dc.filter(|value| !value.trim().is_empty()) else {
        return Err(AppError::new(
            401,
            "Spotify не подключён. Нажмите «Мои лайки» и подключите аккаунт Spotify.",
        ));
    };

    if !force {
        if let Some((token, expires_at_ms)) = cached_token() {
            if now_ms() < expires_at_ms.saturating_sub(60_000) {
                return Ok(token);
            }
        }
    }

    let info = request_access_token(&dc).await?;
    store_token(info.token.clone(), info.expires_at_ms);
    Ok(info.token)
}

/* ------------------------------------------------------------------ */
/* api.spotify.com                                                    */
/* ------------------------------------------------------------------ */

fn build_url(path: &str, query: &[(&str, String)]) -> AppResult<Url> {
    let mut url = if path.starts_with("http://") || path.starts_with("https://") {
        Url::parse(path)
    } else {
        Url::parse(API_BASE).and_then(|base| base.join(path))
    }
    .map_err(|_| AppError::bad_request("Недопустимый адрес запроса."))?;

    if !query.is_empty() {
        let mut pairs = url.query_pairs_mut();
        for (key, value) in query {
            pairs.append_pair(key, value.as_str());
        }
    }
    Ok(url)
}

/// `apiCall`: GET к API Spotify с текущим (или переданным) токеном,
/// повтором после 401 и русскими текстами ошибок.
async fn api_call(
    path: &str,
    query: &[(&str, String)],
    token: Option<&str>,
    attempt: u8,
) -> AppResult<Value> {
    let client = http();
    let mut attempt = attempt;
    let mut net_retries = 0u8;

    loop {
        let bearer = match token {
            Some(value) => value.to_string(),
            None => get_token(attempt > 0).await?,
        };
        let url = build_url(path, query)?;

        let response = match client
            .get(url)
            .header("authorization", format!("Bearer {bearer}"))
            .header("accept", "application/json")
            .send()
            .await
        {
            Ok(response) => response,
            Err(_) if net_retries < 2 => {
                net_retries += 1;
                let delay = 600 * net_retries as u64;
                tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                continue;
            }
            Err(_) => return Err(AppError::new(502, CONNECT_ERROR)),
        };

        let status = response.status().as_u16();

        if status == 401 && attempt == 0 && token.is_none() {
            clear_token();
            attempt = 1;
            continue;
        }
        if status == 204 {
            return Ok(Value::Null);
        }
        if !(200..300).contains(&status) {
            return Err(match status {
                401 => AppError::new(401, "Сессия Spotify истекла. Подключите Spotify заново."),
                403 => AppError::new(
                    403,
                    "Spotify запретил доступ к этим данным. Если Spotify недоступен в вашем \
                     регионе, включите VPN или системный прокси.",
                ),
                451 => AppError::new(
                    451,
                    "Spotify недоступен в вашем регионе. Включите VPN или системный прокси \
                     и повторите.",
                ),
                429 => AppError::new(
                    429,
                    "Spotify временно ограничил запросы. Попробуйте через минуту.",
                ),
                other => AppError::new(
                    502,
                    format!("Spotify вернул ошибку {other}. Попробуйте позже."),
                ),
            });
        }

        let text = response.text().await.map_err(|err| {
            AppError::new(
                502,
                format!("Сетевая ошибка при обращении к Spotify: {err}"),
            )
        })?;
        return serde_json::from_str(&text).map_err(|_| {
            AppError::new(502, "Spotify вернул неожиданный ответ. Попробуйте ещё раз.")
        });
    }
}

/* ------------------------------------------------------------------ */
/* Нормализация                                                       */
/* ------------------------------------------------------------------ */

/// Самая широкая картинка из массива Spotify (`pickImage`).
fn pick_image(images: &Value) -> Option<String> {
    let list = images.as_array()?;
    let mut best: Option<(u64, &str)> = None;
    for image in list {
        let Some(url) = image
            .get("url")
            .and_then(Value::as_str)
            .filter(|url| !url.is_empty())
        else {
            continue;
        };
        let width = image.get("width").and_then(Value::as_u64).unwrap_or(0);
        match best {
            // Сортировка по убыванию ширины; при равенстве остаётся первый.
            Some((best_width, _)) if width <= best_width => {}
            _ => best = Some((width, url)),
        }
    }
    best.map(|(_, url)| url.to_string())
}

fn normalize_user(user: &Value) -> Option<Value> {
    if !user.is_object() {
        return None;
    }
    let id = non_empty(user.get("id"));
    let username = non_empty(user.get("display_name"))
        .or(id)
        .unwrap_or("Spotify");
    let avatar = pick_image(get(user, "images"));
    let followers = user
        .get("followers")
        .and_then(|followers| followers.get("total"))
        .and_then(number_u64)
        .filter(|count| *count != 0);
    let url = non_empty(
        user.get("external_urls")
            .and_then(|urls| urls.get("spotify")),
    )
    .map(str::to_string)
    .unwrap_or_else(|| {
        format!(
            "https://open.spotify.com/user/{}",
            id.unwrap_or("undefined")
        )
    });

    Some(json!({
        "id": id.map(|text| json!(text)).unwrap_or(Value::Null),
        "username": username,
        "avatar": avatar,
        "followers": followers,
        "url": url,
    }))
}

fn normalize_track(track: &Value) -> Option<Value> {
    if track.is_null() {
        return None;
    }
    if track.get("type").and_then(Value::as_str) == Some("episode") {
        return None;
    }
    if track.get("is_local").map(is_truthy).unwrap_or(false) {
        return None;
    }

    let id = non_empty(track.get("id"))
        .or_else(|| non_empty(track.get("linked_from").and_then(|linked| linked.get("id"))))?;

    let artist = match track.get("artists").and_then(Value::as_array) {
        Some(artists) if !artists.is_empty() => {
            let names: Vec<&str> = artists
                .iter()
                .filter_map(|artist| artist.get("name").and_then(Value::as_str))
                .filter(|name| !name.is_empty())
                .collect();
            names.join(", ")
        }
        _ => "Spotify".to_string(),
    };

    let cover = pick_image(get(get(track, "album"), "images"));
    let title = non_empty(track.get("name")).unwrap_or("Без названия");
    let duration = track
        .get("duration_ms")
        .and_then(number_u64)
        .filter(|value| *value != 0);
    let url = non_empty(
        track
            .get("external_urls")
            .and_then(|urls| urls.get("spotify")),
    )
    .map(str::to_string)
    .unwrap_or_else(|| format!("https://open.spotify.com/track/{id}"));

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
        "needsResolve": true,
    }))
}

fn normalize_playlist(playlist: &Value) -> Option<Value> {
    if !playlist.is_object() {
        return None;
    }
    let id = playlist.get("id").cloned().unwrap_or(Value::Null);
    let id_text = id
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| id.to_string());
    let cover = pick_image(get(playlist, "images"));
    let title = non_empty(playlist.get("name")).unwrap_or("Плейлист Spotify");
    let artist = non_empty(
        playlist
            .get("owner")
            .and_then(|owner| owner.get("display_name")),
    )
    .unwrap_or("Spotify");
    let track_count = playlist
        .get("tracks")
        .and_then(|tracks| tracks.get("total"))
        .and_then(number_u64)
        .unwrap_or(0);
    let url = non_empty(
        playlist
            .get("external_urls")
            .and_then(|urls| urls.get("spotify")),
    )
    .map(str::to_string)
    .unwrap_or_else(|| format!("https://open.spotify.com/playlist/{id_text}"));
    let is_album = playlist.get("type").and_then(Value::as_str) == Some("album");

    Some(json!({
        "type": "playlist",
        "source": "spotify",
        "id": id,
        "title": title,
        "artist": artist,
        "artwork": cover.clone(),
        "artworkFull": cover,
        "trackCount": track_count,
        "duration": null,
        "url": url,
        "isAlbum": is_album,
    }))
}

fn normalize_playlist_track(item: &Value, cover: Option<&str>) -> Option<Value> {
    if item.is_null() {
        return None;
    }
    let source = match item.get("track") {
        Some(track) if is_truthy(track) => track,
        _ => item,
    };
    let mut track = normalize_track(source)?;

    let has_artwork = track.get("artwork").map(is_truthy).unwrap_or(false);
    if !has_artwork {
        if let Some(cover) = cover {
            if let Some(object) = track.as_object_mut() {
                object.insert("artwork".to_string(), Value::String(cover.to_string()));
                object.insert("artworkFull".to_string(), Value::String(cover.to_string()));
            }
        }
    }
    Some(track)
}

/* ------------------------------------------------------------------ */
/* Страницы                                                           */
/* ------------------------------------------------------------------ */

fn page_next(data: &Value, offset: u32, item_count: usize) -> Value {
    if data.get("next").map(is_truthy).unwrap_or(false) {
        Value::String((u64::from(offset) + item_count as u64).to_string())
    } else {
        Value::Null
    }
}

async fn my_tracks(offset: u32, limit: u32) -> AppResult<Value> {
    let data = api_call(
        "me/tracks",
        &[("limit", limit.to_string()), ("offset", offset.to_string())],
        None,
        0,
    )
    .await?;

    let items: &[Value] = match data.get("items").and_then(Value::as_array) {
        Some(items) => items,
        None => &[],
    };
    let mut entries = Vec::new();
    for item in items {
        if let Some(track) = normalize_track(get(item, "track")) {
            entries.push(track);
        }
    }
    let next = page_next(&data, offset, items.len());
    let total = data.get("total").and_then(number_u64).unwrap_or(0);

    Ok(json!({
        "entries": entries,
        "next": next,
        "total": total,
    }))
}

async fn my_playlists(offset: u32, limit: u32) -> AppResult<Value> {
    let data = api_call(
        "me/playlists",
        &[("limit", limit.to_string()), ("offset", offset.to_string())],
        None,
        0,
    )
    .await?;

    let items: &[Value] = match data.get("items").and_then(Value::as_array) {
        Some(items) => items,
        None => &[],
    };
    let entries: Vec<Value> = items.iter().filter_map(normalize_playlist).collect();
    let next = page_next(&data, offset, items.len());
    let total = data.get("total").and_then(number_u64).unwrap_or(0);

    Ok(json!({
        "entries": entries,
        "next": next,
        "total": total,
    }))
}

async fn user_playlists(id: &str, offset: u32, limit: u32) -> AppResult<Value> {
    let path = format!("users/{}/playlists", urlencoding::encode(id));
    let data = api_call(
        &path,
        &[("limit", limit.to_string()), ("offset", offset.to_string())],
        None,
        0,
    )
    .await?;

    let items: &[Value] = match data.get("items").and_then(Value::as_array) {
        Some(items) => items,
        None => &[],
    };
    let entries: Vec<Value> = items.iter().filter_map(normalize_playlist).collect();
    let next = page_next(&data, offset, items.len());
    let total = data.get("total").and_then(number_u64).unwrap_or(0);

    Ok(json!({
        "entries": entries,
        "next": next,
        "total": total,
    }))
}

fn profile_view(user: &Value, resource: &str, page: &Value) -> Value {
    let id = user.get("id").and_then(Value::as_str).unwrap_or("");
    json!({
        "type": "user",
        "source": "spotify",
        "title": get(user, "username").clone(),
        "subtitle": if resource == "likes" { "Лайки" } else { "Плейлисты" },
        "artwork": get(user, "avatar").clone(),
        "entries": get(page, "entries").clone(),
        "next": get(page, "next").clone(),
        "user": user.clone(),
        "resource": resource,
        "more": format!(
            "/api/spotify/user?id={}&resource={}",
            urlencoding::encode(id),
            resource
        ),
    })
}

/* ------------------------------------------------------------------ */
/* Личные данные                                                      */
/* ------------------------------------------------------------------ */

async fn me(force: bool) -> AppResult<Value> {
    let dc = crate::config::settings().spotify_dc;
    if !force {
        if let Some(user) = cached_user(dc.as_deref()) {
            return Ok(user);
        }
    }

    let data = api_call("me", &[], None, 0).await?;
    let Some(user) = normalize_user(&data) else {
        return Err(AppError::new(502, "Spotify не вернул профиль."));
    };
    store_user(user.clone(), dc);
    Ok(user)
}

/// GET /api/spotify/me?resource=likes|playlists&cursor=N
pub async fn profile(resource: &str, offset: u32) -> AppResult<Value> {
    let user = me(false).await?;
    let page = if resource == "likes" {
        my_tracks(offset, 50).await?
    } else {
        my_playlists(offset, 50).await?
    };
    Ok(profile_view(&user, resource, &page))
}

/// GET /api/spotify/user?id=…&resource=likes|playlists&cursor=N
pub async fn user_view(id: &str, resource: &str, offset: u32) -> AppResult<Value> {
    if let Ok(current) = me(false).await {
        if current.get("id").and_then(Value::as_str) == Some(id) {
            return profile(resource, offset).await;
        }
    }

    let path = format!("users/{}", urlencoding::encode(id));
    let data = api_call(&path, &[], None, 0).await?;
    let Some(user) = normalize_user(&data) else {
        return Err(AppError::new(404, "Профиль Spotify не найден."));
    };

    if resource == "likes" {
        return Err(AppError::new(
            403,
            "Лайки другого пользователя Spotify недоступны.",
        ));
    }

    let page = user_playlists(id, offset, 50).await?;
    Ok(profile_view(&user, "playlists", &page))
}

/* ------------------------------------------------------------------ */
/* Подключение                                                        */
/* ------------------------------------------------------------------ */

/// POST /api/spotify/connect — принимает `sp_dc`, строку Cookie или cURL.
pub async fn connect_with_dc(text: &str) -> AppResult<Value> {
    let dc = extract_dc(text).ok_or_else(|| {
        AppError::bad_request(
            "Не удалось найти cookie sp_dc. Скопируйте значение cookie sp_dc \
             или строку Cookie целиком.",
        )
    })?;

    let info = request_access_token(&dc).await?;
    let data = match api_call("me", &[], Some(info.token.as_str()), 0).await {
        Ok(data) => data,
        Err(err) if err.status == 401 => {
            return Err(AppError::new(
                401,
                "Cookie sp_dc не подошла. Войдите на open.spotify.com и повторите.",
            ));
        }
        Err(err) => return Err(err),
    };

    let Some(user) = normalize_user(&data) else {
        return Err(AppError::new(502, "Spotify не вернул профиль."));
    };

    crate::config::save_settings(&json!({ "spotifyDc": dc.clone() }))?;
    store_token(info.token, info.expires_at_ms);
    store_user(user.clone(), Some(dc));
    Ok(user)
}

/// POST /api/spotify/browser — cookie `sp_dc` из установленного браузера.
pub async fn import_from_browser(browser: &str) -> AppResult<Value> {
    let export = crate::auth::export_cookies_from_browser(browser).await?;
    let dc = crate::auth::read_cookie_from_jar(&export.jar, "sp_dc");
    let _ = std::fs::remove_file(&export.jar);

    let Some(dc) = dc else {
        return Err(AppError::unauthorized(crate::auth::browser_cookie_hint(
            export.code,
            &export.log,
        )));
    };
    connect_with_dc(&dc).await
}

/// POST /api/spotify/logout
pub fn disconnect() {
    let _ = crate::config::save_settings(&json!({ "spotifyDc": null }));
    clear_all();
}

/// GET /api/spotify/status
pub async fn get_status(deep: bool) -> Value {
    let settings = crate::config::settings();
    if settings.spotify_dc.is_none() {
        clear_user();
        return json!({ "connected": false, "user": null });
    }

    match me(deep).await {
        Ok(user) => json!({ "connected": true, "user": user }),
        Err(err) => {
            clear_user();
            if err.status == 401 {
                json!({ "connected": false, "user": null, "expired": true })
            } else {
                // Сигнатура требует JSON, поэтому сетевую ошибку отдаём полем `error`.
                json!({ "connected": false, "user": null, "error": err.message })
            }
        }
    }
}

/* ------------------------------------------------------------------ */
/* Помощники для platforms.rs                                         */
/* ------------------------------------------------------------------ */

/// Внутренний помощник для platforms.rs: GET к api.spotify.com с текущим токеном.
pub async fn api_get(path_and_query: &str) -> AppResult<Value> {
    api_call(path_and_query, &[], None, 0).await
}

/// Внутренний помощник для platforms.rs: получить рабочий access token.
pub async fn access_token() -> AppResult<String> {
    get_token(false).await
}

/// Объект «пользователь Spotify» или `None`, если не подключён.
pub async fn current_user() -> Option<Value> {
    if crate::config::settings().spotify_dc.is_none() {
        return None;
    }
    me(false).await.ok()
}
