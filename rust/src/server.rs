//! Локальный HTTP-сервер: отдаёт интерфейс и API.
//!
//! Интерфейс остался прежним (public/app.js ждёт те же адреса), поэтому
//! переезд с Node.js на Rust незаметен для пользователя.

use std::collections::HashMap;
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use axum::extract::{Path as AxumPath, Query};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{Stream, StreamExt};
use serde_json::{json, Value};
use tokio::sync::broadcast;

use crate::auth;
use crate::components;
use crate::config;
use crate::downloads::{self, engine};
use crate::error::AppError;
use crate::events;
use crate::logging;
use crate::platforms;
use crate::sc;
use crate::shell;
use crate::spotify;
use crate::updater;
use crate::util;

static STARTED_AT: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
static REQUEST_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone)]
pub struct AppState {
    #[allow(dead_code)]
    pub port: u16,
}

/* ------------------------------- ошибки ------------------------------- */

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        if self.status >= 500 {
            crate::logging::error("api", &format!("{}: {}", self.status, self.message));
        } else if self.status >= 400 {
            crate::logging::warn("api", &format!("{}: {}", self.status, self.message));
        }
        let status = StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        (status, Json(json!({ "error": self.message }))).into_response()
    }
}

type ApiResult = Result<Json<Value>, AppError>;

/* ------------------------------ маршруты ------------------------------ */

pub fn router(port: u16) -> Router {
    STARTED_AT.get_or_init(Instant::now);
    Router::new()
        .route("/api/health", get(health))
        .route("/api/settings", get(get_settings).put(put_settings))
        .route("/api/auth/status", get(auth_status))
        .route("/api/auth/browsers", get(auth_browsers))
        .route("/api/auth/token", post(auth_token))
        .route("/api/auth/browser", post(auth_browser))
        .route("/api/auth/logout", post(auth_logout))
        .route("/api/spotify/status", get(spotify_status))
        .route("/api/spotify/browsers", get(auth_browsers))
        .route("/api/spotify/connect", post(spotify_connect))
        .route("/api/spotify/browser", post(spotify_browser))
        .route("/api/spotify/logout", post(spotify_logout))
        .route("/api/spotify/me", get(spotify_me))
        .route("/api/spotify/user", get(spotify_user))
        .route("/api/resolve", post(resolve))
        .route("/api/user", get(user_view))
        .route("/api/playlist/{id}", get(playlist_view))
        .route("/api/me/{resource}", get(me_view))
        .route("/api/search", get(search))
        .route("/api/resolve-stream", post(resolve_stream))
        .route("/api/downloads", get(downloads_state).post(downloads_enqueue))
        .route("/api/downloads/{id}/cancel", post(downloads_cancel))
        .route("/api/downloads/{id}/retry", post(downloads_retry))
        .route("/api/downloads/{id}", axum::routing::delete(downloads_remove))
        .route("/api/downloads/clear", post(downloads_clear))
        .route("/api/downloads/clear-all", post(downloads_clear_all))
        .route("/api/downloads/cancel-all", post(downloads_cancel_all))
        .route("/api/history", get(history_list).delete(history_clear))
        .route("/api/history/{id}", axum::routing::delete(history_remove))
        .route("/api/history/{id}/retry", post(history_retry))
        .route("/api/history/{id}/file", axum::routing::delete(history_delete_file))
        .route("/api/update/check", get(update_check))
        .route("/api/update/download", post(update_download))
        .route("/api/update/install", post(update_install))
        .route("/api/components", get(components_info))
        .route("/api/components/check", post(components_check))
        .route("/api/components/update", post(components_update))
        .route("/api/components/rollback", post(components_rollback))
        .route("/api/diagnostics", get(diagnostics))
        .route("/api/logs/open", post(logs_open))
        .route("/api/open-folder", post(open_folder))
        .route("/api/pick-folder", post(pick_folder))
        .route("/api/events", get(sse))
        .fallback(static_file)
        .with_state(AppState { port })
}

/* ------------------------------- хендлеры ------------------------------ */

async fn health() -> ApiResult {
    let uptime = STARTED_AT
        .get()
        .map(|start| start.elapsed().as_secs())
        .unwrap_or(0);
    Ok(Json(json!({
        "ok": true,
        "version": config::app_version(),
        "python": config::python_exe().exists(),
        "ffmpeg": config::ffmpeg_exe().exists(),
        "uptime": uptime,
        "engine": "rust",
    })))
}

async fn get_settings() -> ApiResult {
    Ok(Json(json!({ "settings": config::settings().public_json() })))
}

async fn put_settings(Json(body): Json<Value>) -> ApiResult {
    let saved = config::save_settings(&body)?;
    Ok(Json(json!({ "settings": saved.public_json() })))
}

async fn auth_status() -> ApiResult {
    Ok(Json(auth::get_status(true).await))
}

async fn auth_browsers() -> ApiResult {
    Ok(Json(json!({ "browsers": auth::detect_browsers() })))
}

async fn auth_token(Json(body): Json<Value>) -> ApiResult {
    let text = body
        .get("text")
        .and_then(Value::as_str)
        .or_else(|| body.get("token").and_then(Value::as_str))
        .unwrap_or_default();
    let user = auth::connect_with_token(text).await?;
    let status = auth::get_status(true).await;
    events::emit("auth", status);
    Ok(Json(json!({ "ok": true, "user": user })))
}

async fn auth_browser(Json(body): Json<Value>) -> ApiResult {
    let browser = body
        .get("browser")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let user = auth::import_from_browser(&browser).await?;
    let status = auth::get_status(true).await;
    events::emit("auth", status);
    Ok(Json(json!({ "ok": true, "user": user })))
}

async fn auth_logout() -> ApiResult {
    auth::disconnect();
    let status = json!({ "connected": false, "user": Value::Null });
    events::emit("auth", status);
    Ok(Json(json!({ "ok": true })))
}

async fn spotify_status() -> ApiResult {
    Ok(Json(spotify::get_status(true).await))
}

async fn spotify_connect(Json(body): Json<Value>) -> ApiResult {
    let text = body
        .get("text")
        .and_then(Value::as_str)
        .or_else(|| body.get("cookie").and_then(Value::as_str))
        .or_else(|| body.get("token").and_then(Value::as_str))
        .unwrap_or_default();
    let user = spotify::connect_with_dc(text).await?;
    let status = spotify::get_status(true).await;
    events::emit("spotify", status);
    Ok(Json(json!({ "ok": true, "user": user })))
}

async fn spotify_browser(Json(body): Json<Value>) -> ApiResult {
    let browser = body
        .get("browser")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let user = spotify::import_from_browser(&browser).await?;
    let status = spotify::get_status(true).await;
    events::emit("spotify", status);
    Ok(Json(json!({ "ok": true, "user": user })))
}

async fn spotify_logout() -> ApiResult {
    spotify::disconnect();
    let status = json!({ "connected": false, "user": Value::Null });
    events::emit("spotify", status);
    Ok(Json(json!({ "ok": true })))
}

async fn spotify_me(Query(query): Query<HashMap<String, String>>) -> ApiResult {
    let resource = match query.get("resource").map(String::as_str) {
        Some("likes") => "likes",
        _ => "playlists",
    };
    let offset = query
        .get("cursor")
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(0);
    Ok(Json(spotify::profile(resource, offset).await?))
}

async fn spotify_user(Query(query): Query<HashMap<String, String>>) -> ApiResult {
    let id = query.get("id").cloned().unwrap_or_default();
    if id.is_empty() {
        return Err(AppError::bad_request("Не указан профиль Spotify."));
    }
    let resource = match query.get("resource").map(String::as_str) {
        Some("likes") => "likes",
        _ => "playlists",
    };
    let offset = query
        .get("cursor")
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(0);
    Ok(Json(spotify::user_view(&id, resource, offset).await?))
}

fn detect_source(text: &str) -> &'static str {
    let lower = text.to_ascii_lowercase();
    if lower.contains("spotify.com") || lower.contains("spotify:") {
        return "spotify";
    }
    if lower.contains("youtube.com") || lower.contains("youtu.be") {
        return "youtube";
    }
    "soundcloud"
}

async fn resolve(Json(body): Json<Value>) -> ApiResult {
    let url = body
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if url.is_empty() {
        return Err(AppError::bad_request(
            "Вставьте ссылку на трек, плейлист или видео.",
        ));
    }
    let source = body
        .get("source")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| detect_source(&url).to_string());

    let view = match source.as_str() {
        "youtube" => {
            let view = platforms::youtube_resolve(&url).await?;
            // Запоминаем канал: его используют кнопки «Мой профиль» и «Мои плейлисты».
            if view.get("type").and_then(Value::as_str) == Some("user") {
                if let Some(user_url) = view
                    .get("user")
                    .and_then(|user| user.get("url"))
                    .and_then(Value::as_str)
                {
                    config::set_setting("youtubeProfileUrl", json!(user_url));
                }
            }
            view
        }
        "spotify" => {
            let Some((kind, id)) = platforms::spotify_kind(&url) else {
                return Err(AppError::bad_request("Не удалось разобрать ссылку Spotify."));
            };
            platforms::spotify_resolve(&kind, &id).await?
        }
        _ => sc::resolve(&url).await?,
    };
    Ok(Json(view))
}

async fn user_view(Query(query): Query<HashMap<String, String>>) -> ApiResult {
    let id = query.get("id").cloned().unwrap_or_default();
    if id.is_empty() {
        return Err(AppError::bad_request("Не указан пользователь."));
    }
    let resource = query
        .get("resource")
        .cloned()
        .unwrap_or_else(|| "tracks".to_string());
    let cursor = query.get("cursor").cloned();
    Ok(Json(sc::list_user(&id, &resource, cursor.as_deref()).await?))
}

async fn playlist_view(AxumPath(id): AxumPath<String>, Query(query): Query<HashMap<String, String>>) -> ApiResult {
    let cursor = query.get("cursor").cloned();
    Ok(Json(
        sc::list_playlist_tracks(&id, cursor.as_deref()).await?,
    ))
}

async fn me_view(AxumPath(resource): AxumPath<String>, Query(query): Query<HashMap<String, String>>) -> ApiResult {
    let status = auth::get_status(false).await;
    let connected = status.get("connected").and_then(Value::as_bool).unwrap_or(false);
    let user = status.get("user").cloned().unwrap_or(Value::Null);
    if !connected || user.is_null() {
        return Err(AppError::unauthorized(sc::AUTH_ERROR));
    }
    let id = user
        .get("id")
        .map(|value| match value {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        })
        .unwrap_or_default();
    let cursor = query.get("cursor").cloned();
    Ok(Json(sc::list_user(&id, &resource, cursor.as_deref()).await?))
}

async fn search(Query(query): Query<HashMap<String, String>>) -> ApiResult {
    let text = query.get("q").cloned().unwrap_or_default().trim().to_string();
    if text.is_empty() {
        return Err(AppError::bad_request("Введите поисковый запрос."));
    }
    let source = query
        .get("source")
        .cloned()
        .unwrap_or_else(|| "soundcloud".to_string());
    let result = match source.as_str() {
        "youtube" => platforms::youtube_search(&text).await?,
        "spotify" => json!({
            "entries": [],
            "next": Value::Null,
            "notice": "Spotify не даёт искать без входа. Вставьте ссылку Spotify на трек, альбом или плейлист — треки найдутся на YouTube и скачаются как MP3.",
        }),
        _ => {
            let cursor = query.get("cursor").cloned();
            sc::search_tracks(&text, cursor.as_deref()).await?
        }
    };
    Ok(Json(result))
}

async fn resolve_stream(Json(body): Json<Value>) -> ApiResult {
    let track = body.get("track").cloned().unwrap_or(Value::Null);
    if track.get("title").and_then(Value::as_str).is_none() {
        return Err(AppError::bad_request("Нет данных о треке."));
    }
    Ok(Json(platforms::resolve_spotify_stream(&track).await?))
}

async fn downloads_state() -> ApiResult {
    Ok(Json(engine().state()))
}

/// Превращает элементы списка в задания: Spotify-треки сначала находятся
/// на YouTube. Общая функция для обычной загрузки и повтора из истории.
async fn resolve_for_download(items: &[Value]) -> Result<Vec<Value>, AppError> {
    let mut resolved: Vec<Value> = Vec::new();
    for item in items.iter().take(500) {
        if item.get("source").and_then(Value::as_str) == Some("spotify") {
            let found = platforms::resolve_spotify_stream(item).await.map_err(|err| {
                let artist = item.get("artist").and_then(Value::as_str).unwrap_or("");
                let title = item.get("title").and_then(Value::as_str).unwrap_or("");
                AppError::new(
                    err.status,
                    format!("«{artist} — {title}»: {}", err.message),
                )
            })?;
            let mut updated = item.clone();
            if let Some(map) = updated.as_object_mut() {
                map.insert("source".into(), json!("youtube"));
                map.insert(
                    "url".into(),
                    found.get("streamUrl").cloned().unwrap_or(Value::Null),
                );
                if map.get("artwork").map(Value::is_null).unwrap_or(true) {
                    if let Some(artwork) = found.get("artwork") {
                        map.insert("artwork".into(), artwork.clone());
                    }
                }
                if map.get("duration").and_then(Value::as_f64).unwrap_or(0.0) == 0.0 {
                    if let Some(duration) = found.get("duration") {
                        map.insert("duration".into(), duration.clone());
                    }
                }
            }
            resolved.push(updated);
        } else {
            resolved.push(item.clone());
        }
    }
    Ok(resolved)
}

async fn downloads_enqueue(Json(body): Json<Value>) -> ApiResult {
    let items = body
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let resolved = resolve_for_download(&items).await?;
    let result = engine().enqueue(&resolved, &body)?;
    let mut payload = result;
    if let Some(map) = payload.as_object_mut() {
        map.insert("ok".into(), json!(true));
    }
    Ok(Json(payload))
}

async fn downloads_cancel(AxumPath(id): AxumPath<String>) -> ApiResult {
    Ok(Json(json!({ "ok": engine().cancel(&id) })))
}

async fn downloads_retry(AxumPath(id): AxumPath<String>) -> ApiResult {
    Ok(Json(json!({ "ok": engine().retry(&id) })))
}

async fn downloads_clear() -> ApiResult {
    engine().clear_finished();
    Ok(Json(json!({ "ok": true })))
}

async fn downloads_cancel_all() -> ApiResult {
    engine().cancel_all();
    Ok(Json(json!({ "ok": true })))
}

async fn downloads_remove(AxumPath(id): AxumPath<String>) -> ApiResult {
    if !engine().remove(&id) {
        return Err(AppError::bad_request(
            "Не удалось удалить задание: возможно, оно ещё загружается. Сначала отмените загрузку.",
        ));
    }
    Ok(Json(json!({ "ok": true })))
}

async fn downloads_clear_all() -> ApiResult {
    engine().clear_all();
    Ok(Json(json!({ "ok": true })))
}

/* ------------------------------- история ------------------------------ */

async fn history_list() -> ApiResult {
    let mut items = engine().history_list();
    items.reverse();
    Ok(Json(json!({ "items": items })))
}

async fn history_remove(AxumPath(id): AxumPath<String>) -> ApiResult {
    // Удаляется только запись. Сам музыкальный файл остаётся на диске.
    let removed = engine().history_remove(&id);
    Ok(Json(json!({ "ok": removed, "fileKept": true })))
}

async fn history_clear() -> ApiResult {
    engine().history_clear();
    Ok(Json(json!({ "ok": true, "filesKept": true })))
}

async fn history_retry(AxumPath(id): AxumPath<String>) -> ApiResult {
    let entry = engine()
        .history_get(&id)
        .ok_or_else(|| AppError::not_found("Запись истории не найдена."))?;
    let url = entry
        .get("url")
        .and_then(Value::as_str)
        .or_else(|| entry.get("sourceUrl").and_then(Value::as_str))
        .unwrap_or_default()
        .trim()
        .to_string();
    if url.is_empty() {
        return Err(AppError::bad_request(
            "В этой записи нет ссылки на источник — повторить загрузку нельзя.",
        ));
    }
    let title = entry
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("Без названия")
        .to_string();
    let artist = entry
        .get("artist")
        .and_then(Value::as_str)
        .unwrap_or("Неизвестный автор")
        .to_string();
    let source = entry
        .get("source")
        .and_then(Value::as_str)
        .unwrap_or_else(|| detect_source(&url))
        .to_string();
    let item = json!({
        "url": url,
        "title": title,
        "artist": artist,
        "source": source,
    });
    let resolved = resolve_for_download(&[item]).await?;
    let mut opts = json!({
        "playlistTitle": Value::Null,
        "folderPerPlaylist": false,
    });
    if let Some(dir) = entry.get("dir").and_then(Value::as_str) {
        opts["dir"] = json!(dir);
    }
    let result = engine().enqueue(&resolved, &opts)?;
    Ok(Json(result))
}

async fn history_delete_file(AxumPath(id): AxumPath<String>) -> ApiResult {
    let entry = engine()
        .history_get(&id)
        .ok_or_else(|| AppError::not_found("Запись истории не найдена."))?;
    let file = entry
        .get("file")
        .and_then(Value::as_str)
        .map(PathBuf::from);
    let mut deleted = false;
    if let Some(path) = file {
        if path.exists() {
            if !allowed_folders().iter().any(|folder| is_inside(folder, &path)) {
                return Err(AppError::bad_request("Файл находится вне папки загрузок."));
            }
            std::fs::remove_file(&path).map_err(|err| {
                AppError::internal(format!("Не удалось удалить файл: {err}"))
            })?;
            deleted = true;
            logging::info(
                "history",
                &format!("файл удалён по запросу пользователя: {}", path.display()),
            );
        }
    }
    engine().history_remove(&id);
    Ok(Json(json!({ "ok": true, "fileDeleted": deleted })))
}

/* --------------------------- обновления ------------------------------- */

async fn update_check() -> ApiResult {
    Ok(Json(updater::check().await))
}

async fn update_download() -> ApiResult {
    Ok(Json(updater::download().await?))
}

async fn update_install() -> ApiResult {
    Ok(Json(updater::install()?))
}

/* ---------------------------- компоненты ------------------------------ */

async fn components_info() -> ApiResult {
    Ok(Json(components::info()))
}

async fn components_check() -> ApiResult {
    Ok(Json(components::check().await))
}

async fn components_update(Json(body): Json<Value>) -> ApiResult {
    let component = body
        .get("component")
        .and_then(Value::as_str)
        .unwrap_or("ytdlp");
    match component {
        "ffmpeg" => Ok(Json(components::update_ffmpeg().await?)),
        "ytdlp" | "yt-dlp" => Ok(Json(components::update_ytdlp().await?)),
        other => Err(AppError::bad_request(format!(
            "Неизвестный компонент: {other}."
        ))),
    }
}

async fn components_rollback(Json(body): Json<Value>) -> ApiResult {
    let component = body
        .get("component")
        .and_then(Value::as_str)
        .unwrap_or("ytdlp");
    match component {
        "ffmpeg" => Ok(Json(components::rollback_ffmpeg()?)),
        "ytdlp" | "yt-dlp" => Ok(Json(components::rollback_ytdlp()?)),
        other => Err(AppError::bad_request(format!(
            "Неизвестный компонент: {other}."
        ))),
    }
}

/* ---------------------------- диагностика ----------------------------- */

async fn diagnostics() -> ApiResult {
    Ok(Json(json!({ "text": logging::diagnostics() })))
}

async fn logs_open() -> ApiResult {
    let dir = logging::log_dir();
    config::ensure_dir(&dir);
    tokio::task::spawn_blocking(move || shell::open_folder(&dir))
        .await
        .map_err(|err| AppError::internal(format!("Не удалось открыть журнал: {err}")))?
        .map_err(AppError::internal)?;
    Ok(Json(json!({ "ok": true, "path": util::path_string(&logging::log_dir()) })))
}

/// Папки, которые приложению разрешено открывать: текущая папка загрузок,
/// папки активных загрузок и всё, что встречается в истории.
fn allowed_folders() -> Vec<PathBuf> {
    let mut folders = vec![config::settings().download_dir];
    folders.extend(engine().folders());
    folders.extend(config::history_folders());
    folders
}

fn norm_path(path: &Path) -> String {
    // Проверка «папка внутри папки» должна переживать двойные слэши
    // (например, старый settings.json писал C:\\Users\\... после JSON-экранирования).
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = resolved.to_string_lossy().replace('/', "\\");
    let mut out = String::with_capacity(text.len());
    let mut prev_sep = false;
    for ch in text.chars() {
        if ch == '\\' {
            if !prev_sep {
                out.push(ch);
            }
            prev_sep = true;
        } else {
            out.push(ch);
            prev_sep = false;
        }
    }
    out.trim_end_matches('\\').to_lowercase()
}

fn is_inside(parent: &Path, child: &Path) -> bool {
    let parent = norm_path(parent);
    let child = norm_path(child);
    if parent.is_empty() || child.is_empty() {
        return false;
    }
    child == parent || child.starts_with(&format!("{parent}\\"))
}

async fn open_folder(Json(body): Json<Value>) -> ApiResult {
    let dir = body
        .get("path")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .unwrap_or_else(|| config::settings().download_dir);
    let file = body
        .get("file")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .filter(|path| path.exists());

    let target = file.clone().unwrap_or_else(|| dir.clone());
    if !allowed_folders().iter().any(|folder| is_inside(folder, &target)) {
        return Err(AppError::bad_request("Путь вне папки загрузок."));
    }

    let result = tokio::task::spawn_blocking(move || match file {
        Some(file) => shell::reveal_file(&file).map(|path| (path, "reveal")),
        None => shell::open_folder(&dir).map(|path| (path, "open")),
    })
    .await
    .map_err(|err| AppError::internal(format!("Не удалось открыть папку: {err}")))?;

    match result {
        Ok((path, method)) => Ok(Json(json!({
            "ok": true,
            "path": util::path_string(&path),
            "method": method,
        }))),
        Err(message) => Err(AppError::new(500, message)),
    }
}

async fn pick_folder() -> ApiResult {
    let initial = config::settings().download_dir;
    let selected = shell::pick_folder(&initial).await;
    Ok(Json(json!({
        "path": selected.map(|path| util::path_string(&path)),
    })))
}

/* --------------------------------- SSE --------------------------------- */

async fn sse() -> Sse<impl Stream<Item = Result<SseEvent, Infallible>>> {
    let receiver = events::subscribe();
    let initial = vec![Ok(SseEvent::default()
        .event("state")
        .data(engine().state().to_string()))];

    let live = futures_util::stream::unfold(receiver, |mut receiver| async move {
        loop {
            match receiver.recv().await {
                Ok((name, data)) => {
                    return Some((Ok(SseEvent::default().event(name).data(data)), receiver))
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    });

    Sse::new(futures_util::stream::iter(initial).chain(live))
        .keep_alive(KeepAlive::new().interval(std::time::Duration::from_secs(20)))
}

/* ------------------------------- статика ------------------------------- */

fn content_type(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "html" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    }
}

async fn static_file(uri: axum::http::Uri) -> Response {
    let path = uri.path();
    if path.starts_with("/api/") {
        return (StatusCode::NOT_FOUND, Json(json!({ "error": "Неизвестный метод API" }))).into_response();
    }
    REQUEST_COUNTER.fetch_add(1, Ordering::Relaxed);

    let relative = if path == "/" || path.is_empty() {
        "index.html".to_string()
    } else {
        path.trim_start_matches('/').to_string()
    };
    let root = config::public_dir();
    let target = root.join(&relative);

    let canonical_root = match std::fs::canonicalize(&root) {
        Ok(value) => value,
        Err(_) => return (StatusCode::NOT_FOUND, "Не найдено".to_string()).into_response(),
    };
    let canonical = match std::fs::canonicalize(&target) {
        Ok(value) => value,
        Err(_) => return (StatusCode::NOT_FOUND, "Не найдено".to_string()).into_response(),
    };
    if !canonical.starts_with(&canonical_root) || !canonical.is_file() {
        return (StatusCode::NOT_FOUND, "Не найдено".to_string()).into_response();
    }

    match tokio::fs::read(&canonical).await {
        Ok(bytes) => {
            let mime = content_type(&canonical);
            (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, HeaderValue::from_static(mime)),
                    (
                        header::CACHE_CONTROL,
                        HeaderValue::from_static("no-store, max-age=0"),
                    ),
                ],
                bytes,
            )
                .into_response()
        }
        Err(_) => (StatusCode::NOT_FOUND, "Не найдено".to_string()).into_response(),
    }
}

/// Запускает сервер на свободном порту и возвращает его номер.
pub async fn serve(preferred_port: u16) -> std::io::Result<u16> {
    STARTED_AT.get_or_init(Instant::now);
    let mut port = preferred_port;
    for _attempt in 0..25u16 {
        let listener = match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
            Ok(listener) => listener,
            Err(_) => {
                port = port.wrapping_add(1);
                if port == 0 {
                    port = 8765;
                }
                continue;
            }
        };
        let actual = listener.local_addr()?.port();
        let app = router(actual);
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        return Ok(actual);
    }
    // Последняя попытка: любой свободный порт.
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let actual = listener.local_addr()?.port();
    let app = router(actual);
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let _ = downloads::engine();
    Ok(actual)
}
