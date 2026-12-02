//! Очередь загрузок: yt-dlp → mp3 + встроенная обложка.
//!
//! Одна загрузка за раз (как в прежней версии): меньше шансов, что SoundCloud
//! начнёт отдавать 403, и процессор не занят декодированием нескольких треков.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use once_cell::sync::Lazy;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::Notify;

use crate::config::{self, settings};
use crate::error::{AppError, AppResult};
use crate::events;
use crate::util;

const LOG_DIR_NAME: &str = "logs";
const MAX_HISTORY: usize = 1000;
const HISTORY_IN_STATE: usize = 30;
const STALL_AFTER_MS: u64 = 120_000;
const JOB_TIMEOUT_SECS: u64 = 45 * 60;
const QUEUE_VERSION: u32 = 1;
const QUEUE_SAVE_INTERVAL_MS: u64 = 1_500;

#[derive(Debug, Clone)]
pub struct Job {
    pub id: String,
    pub batch_id: String,
    pub url: String,
    pub source: String,
    pub source_url: String,
    pub title: String,
    pub artist: String,
    pub artwork: Option<String>,
    pub artwork_full: Option<String>,
    pub duration: f64,
    pub playlist_title: Option<String>,
    pub number: usize,
    pub total: usize,
    pub dir: PathBuf,
    pub quality: String,
    pub embed_cover: bool,
    pub status: String,
    pub progress: f64,
    pub speed: Option<String>,
    pub eta: Option<String>,
    pub error: Option<String>,
    pub file: Option<PathBuf>,
    pub file_size: Option<u64>,
    pub created_at: u64,
    pub filename: String,
    pub file_path: PathBuf,
    pub attempts: u32,
    pub cancel_requested: bool,
    pub already_downloaded: bool,
    pub error_text: Option<String>,
    pub output_tail: String,
    pub stalled: bool,
    pub timed_out: bool,
    pub pid: Option<u32>,
}

impl Job {
    fn serialize(&self) -> Value {
        json!({
            "id": self.id,
            "batchId": self.batch_id,
            "title": self.title,
            "artist": self.artist,
            "artwork": self.artwork,
            "duration": self.duration,
            "url": self.url,
            "source": self.source,
            "sourceUrl": self.source_url,
            "playlistTitle": self.playlist_title,
            "number": self.number,
            "total": self.total,
            "status": self.status,
            "progress": self.progress.round() as i64,
            "speed": self.speed,
            "eta": self.eta,
            "error": self.error,
            "file": self.file.as_ref().map(|p| util::path_string(p)),
            "fileSize": self.file_size,
            "dir": util::path_string(&self.dir),
            "createdAt": self.created_at,
        })
    }

    /// Полная запись для `data/queue.json`.
    fn queue_json(&self) -> Value {
        json!({
            "id": self.id,
            "batchId": self.batch_id,
            "url": self.url,
            "source": self.source,
            "sourceUrl": self.source_url,
            "title": self.title,
            "artist": self.artist,
            "artwork": self.artwork,
            "artworkFull": self.artwork_full,
            "duration": self.duration,
            "playlistTitle": self.playlist_title,
            "number": self.number,
            "total": self.total,
            "dir": util::path_string(&self.dir),
            "quality": self.quality,
            "embedCover": self.embed_cover,
            "status": self.status,
            "progress": self.progress.round() as i64,
            "error": self.error,
            "file": self.file.as_ref().map(|p| util::path_string(p)),
            "fileSize": self.file_size,
            "createdAt": self.created_at,
            "fileName": self.filename,
            "attempts": self.attempts,
        })
    }

    fn from_queue(value: &Value) -> Option<Job> {
        let url = get_str(value, "url");
        if url.is_empty() {
            return None;
        }
        let dir = get_str(value, "dir");
        let dir = if dir.is_empty() {
            config::settings().download_dir
        } else {
            PathBuf::from(dir)
        };
        let title = {
            let text = get_str(value, "title");
            if text.is_empty() { "Без названия".to_string() } else { text }
        };
        let artist = {
            let text = get_str(value, "artist");
            if text.is_empty() { "Неизвестный автор".to_string() } else { text }
        };
        let number = get_u64(value, "number").max(1) as usize;
        let playlist_title = get_str(value, "playlistTitle");
        let playlist_title = if playlist_title.is_empty() {
            None
        } else {
            Some(playlist_title)
        };
        let mut filename = get_str(value, "fileName");
        if filename.is_empty() {
            filename = util::format_filename(
                "{artist} - {title}",
                number,
                &artist,
                &title,
                playlist_title.as_deref().unwrap_or(""),
            );
        }
        let status = match get_str(value, "status").as_str() {
            "done" => "done",
            "skipped" => "skipped",
            "error" => "error",
            "canceled" => "canceled",
            // Загрузка прервалась — после запуска ждёт продолжения.
            _ => "queued",
        }
        .to_string();
        let source = {
            let text = get_str(value, "source");
            if text.is_empty() {
                detect_source(&url).to_string()
            } else {
                text
            }
        };
        let source_url = {
            let text = get_str(value, "sourceUrl");
            if text.is_empty() { url.clone() } else { text }
        };
        let file = {
            let text = get_str(value, "file");
            if text.is_empty() { None } else { Some(PathBuf::from(text)) }
        };
        Some(Job {
            id: get_str(value, "id"),
            batch_id: get_str(value, "batchId"),
            url,
            source,
            source_url,
            title,
            artist,
            artwork: opt_str(value, "artwork"),
            artwork_full: opt_str(value, "artworkFull"),
            duration: value.get("duration").and_then(Value::as_f64).unwrap_or(0.0),
            playlist_title,
            number,
            total: get_u64(value, "total").max(1) as usize,
            dir: dir.clone(),
            quality: {
                let text = get_str(value, "quality");
                if text.is_empty() { "320K".to_string() } else { text }
            },
            embed_cover: value.get("embedCover").and_then(Value::as_bool).unwrap_or(true),
            status,
            progress: 0.0,
            speed: None,
            eta: None,
            error: opt_str(value, "error"),
            file,
            file_size: value.get("fileSize").and_then(Value::as_u64),
            created_at: get_u64(value, "createdAt"),
            filename: filename.clone(),
            file_path: dir.join(format!("{filename}.mp3")),
            attempts: get_u64(value, "attempts") as u32,
            cancel_requested: false,
            already_downloaded: false,
            error_text: None,
            output_tail: String::new(),
            stalled: false,
            timed_out: false,
            pid: None,
        })
    }
}

fn get_str(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn opt_str(value: &Value, key: &str) -> Option<String> {
    let text = get_str(value, key);
    if text.is_empty() { None } else { Some(text) }
}

fn get_u64(value: &Value, key: &str) -> u64 {
    value.get(key).and_then(Value::as_u64).unwrap_or(0)
}

fn detect_source(url: &str) -> &'static str {
    let lower = url.to_ascii_lowercase();
    if lower.contains("spotify.com") || lower.contains("spotify:") {
        return "spotify";
    }
    if lower.contains("youtube.com") || lower.contains("youtu.be") {
        return "youtube";
    }
    "soundcloud"
}

struct Inner {
    jobs: Vec<Job>,
    active: Option<String>,
}

pub struct Engine {
    inner: Mutex<Inner>,
    history: Mutex<Vec<Value>>,
    notify: Notify,
    last_activity_ms: AtomicU64,
    last_queue_save_ms: AtomicU64,
    queue_lock: Mutex<()>,
}

static ENGINE: Lazy<Arc<Engine>> = Lazy::new(|| Engine::start());

pub fn engine() -> Arc<Engine> {
    ENGINE.clone()
}

fn log_dir() -> PathBuf {
    config::data_dir().join(LOG_DIR_NAME)
}

/// Копия cookies для одного задания: yt-dlp переписывает файл cookies при
/// выходе и падает с PermissionError, если оригинал занят или только для чтения.
/// Постоянный `cookies.txt` нужен только для совместимости со старой версией;
/// в 2.1 файл создаётся на время загрузки из токена в защищённом хранилище.
fn make_cookies_copy(job_id: &str) -> Option<PathBuf> {
    let target = config::data_dir().join(format!("cookies-{job_id}.txt"));
    let source = config::cookies_path();
    if source.is_file() {
        std::fs::copy(&source, &target).ok()?;
        return Some(target);
    }
    let token = settings().oauth_token?;
    if token.trim().is_empty() {
        return None;
    }
    let text = format!(
        "# Netscape HTTP Cookie File\n# Created by SoundCloud Downloader\n\
         .soundcloud.com\tTRUE\t/\tTRUE\t1893456000\toauth_token\t{token}\n"
    );
    std::fs::write(&target, text).ok()?;
    Some(target)
}

fn quality_for(value: &str) -> &'static str {
    match value {
        "256" => "256K",
        "192" => "192K",
        "vbr" => "0",
        _ => "320K",
    }
}

impl Engine {
    fn start() -> Arc<Engine> {
        config::ensure_dir(&log_dir());
        let history = load_history();
        let restored = load_queue();
        let has_queued = restored.iter().any(|job| job.status == "queued");
        let engine = Arc::new(Engine {
            inner: Mutex::new(Inner {
                jobs: restored,
                active: None,
            }),
            history: Mutex::new(history),
            notify: Notify::new(),
            last_activity_ms: AtomicU64::new(util::now_ms()),
            last_queue_save_ms: AtomicU64::new(0),
            queue_lock: Mutex::new(()),
        });
        if has_queued {
            crate::logging::info("queue", "очередь восстановлена, продолжаем загрузки");
            engine.notify.notify_one();
        } else if !engine.inner.lock().unwrap().jobs.is_empty() {
            crate::logging::info("queue", "очередь восстановлена");
        }

        let worker = engine.clone();
        tokio::spawn(async move { worker.pump_loop().await });
        engine
    }

    async fn pump_loop(self: Arc<Self>) {
        loop {
            self.notify.notified().await;
            loop {
                let next_id = {
                    let inner = self.inner.lock().unwrap();
                    if inner.active.is_some() {
                        None
                    } else {
                        inner
                            .jobs
                            .iter()
                            .find(|job| job.status == "queued")
                            .map(|job| job.id.clone())
                    }
                };
                let Some(id) = next_id else { break };
                self.run(&id).await;
            }
        }
    }

    /* ----------------------------- запросы ----------------------------- */

    pub fn state(&self) -> Value {
        let inner = self.inner.lock().unwrap();
        let jobs: Vec<Value> = inner.jobs.iter().map(Job::serialize).collect();
        let active = inner.active.clone();
        drop(inner);
        let history = self.history.lock().unwrap();
        let count = history.len();
        let start = count.saturating_sub(HISTORY_IN_STATE);
        let recent: Vec<Value> = history[start..].iter().rev().cloned().collect();
        json!({ "jobs": jobs, "active": active, "history": recent })
    }

    fn emit_job(&self, job_id: &str) {
        let payload = {
            let inner = self.inner.lock().unwrap();
            inner
                .jobs
                .iter()
                .find(|job| job.id == job_id)
                .map(Job::serialize)
        };
        if let Some(payload) = payload {
            events::emit("job", payload);
        }
    }

    fn emit_state(&self) {
        events::emit("state", self.state());
    }

    /* ------------------------------ очередь ----------------------------- */

    /// Сохраняет очередь на диск. progress обновляется часто, поэтому без
    /// `force` запись выполняется не чаще раза в 1,5 секунды.
    fn save_queue(&self, force: bool) {
        let now = util::now_ms();
        if !force {
            let last = self.last_queue_save_ms.load(Ordering::Relaxed);
            if now.saturating_sub(last) < QUEUE_SAVE_INTERVAL_MS {
                return;
            }
            if self
                .last_queue_save_ms
                .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_err()
            {
                return;
            }
        } else {
            self.last_queue_save_ms.store(now, Ordering::Relaxed);
        }

        let _guard = self.queue_lock.lock().unwrap();
        let jobs: Vec<Value> = {
            let inner = self.inner.lock().unwrap();
            inner.jobs.iter().map(Job::queue_json).collect()
        };
        let value = json!({
            "version": QUEUE_VERSION,
            "savedAt": now,
            "jobs": jobs,
        });
        if let Err(err) = crate::store::write_json(&config::queue_path(), &value) {
            crate::logging::error("queue", &format!("не удалось сохранить очередь: {err}"));
        }
    }

    pub fn save_now(&self) {
        self.save_queue(true);
    }

    pub fn is_busy(&self) -> bool {
        let inner = self.inner.lock().unwrap();
        inner.active.is_some()
            || inner.jobs.iter().any(|job| {
                matches!(job.status.as_str(), "queued" | "downloading" | "processing")
            })
    }

    pub fn summary(&self) -> String {
        let inner = self.inner.lock().unwrap();
        let total = inner.jobs.len();
        let active = inner
            .jobs
            .iter()
            .filter(|job| matches!(job.status.as_str(), "downloading" | "processing"))
            .count();
        let queued = inner.jobs.iter().filter(|job| job.status == "queued").count();
        format!("{total} заданий, {queued} в очереди, {active} выполняется")
    }

    /* ------------------------------ история ----------------------------- */

    pub fn history_list(&self) -> Vec<Value> {
        self.history.lock().map(|items| items.clone()).unwrap_or_default()
    }

    pub fn history_get(&self, id: &str) -> Option<Value> {
        self.history
            .lock()
            .ok()?
            .iter()
            .find(|item| item.get("id").and_then(Value::as_str) == Some(id))
            .cloned()
    }

    pub fn history_remove(&self, id: &str) -> bool {
        let removed = {
            let Ok(mut history) = self.history.lock() else {
                return false;
            };
            let before = history.len();
            history.retain(|item| item.get("id").and_then(Value::as_str) != Some(id));
            let changed = history.len() != before;
            if changed {
                save_history(&history);
            }
            changed
        };
        if removed {
            self.emit_state();
        }
        removed
    }

    pub fn history_clear(&self) {
        if let Ok(mut history) = self.history.lock() {
            history.clear();
            save_history(&history);
        }
        self.emit_state();
    }

    fn record_history(&self, job: &Job, status: &str, file: Option<&Path>, error: Option<&str>, size: Option<u64>) {
        let entry = json!({
            "id": job.id,
            "url": job.source_url,
            "source": job.source,
            "title": job.title,
            "artist": job.artist,
            "file": file.map(util::path_string)
                .or_else(|| job.file.as_ref().map(|path| util::path_string(path))),
            "dir": util::path_string(&job.dir),
            "playlistTitle": job.playlist_title,
            "status": status,
            "error": error,
            "fileSize": size.or(job.file_size),
            "finishedAt": util::now_ms(),
        });
        if let Ok(mut history) = self.history.lock() {
            if let Some(existing) = history
                .iter_mut()
                .find(|item| item.get("id").and_then(Value::as_str) == Some(job.id.as_str()))
            {
                *existing = entry;
            } else {
                history.push(entry);
            }
            let excess = history.len().saturating_sub(MAX_HISTORY);
            if excess > 0 {
                history.drain(0..excess);
            }
            save_history(&history);
        }
    }

    pub fn enqueue(&self, items: &[Value], opts: &Value) -> AppResult<Value> {
        let list: Vec<&Value> = items
            .iter()
            .filter(|item| {
                item.get("url")
                    .and_then(Value::as_str)
                    .map(util::is_http_url)
                    .unwrap_or(false)
            })
            .take(500)
            .collect();
        if list.is_empty() {
            return Err(AppError::bad_request("Не выбрано ни одного трека."));
        }

        let current = settings();
        let quality = quality_for(
            opts.get("quality")
                .and_then(Value::as_str)
                .unwrap_or(&current.quality),
        );
        let embed_cover = opts.get("embedCover").and_then(Value::as_bool).unwrap_or(true)
            && current.embed_cover;
        let playlist_title = opts
            .get("playlistTitle")
            .and_then(Value::as_str)
            .map(|text| util::safe_name(text, 80))
            .filter(|text| !text.is_empty());
        let folder_per_playlist = opts
            .get("folderPerPlaylist")
            .and_then(Value::as_bool)
            .unwrap_or(true)
            && current.folder_per_playlist;

        // Повтор из истории скачивает в ту же папку, где лежал файл.
        let root = opts
            .get("dir")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| current.download_dir.clone());
        let dir = match (&playlist_title, folder_per_playlist) {
            (Some(title), true) => root.join(title),
            _ => root,
        };
        config::ensure_dir(&dir);

        // Проверяем запись сразу — иначе yt-dlp упадёт с невнятным WinError 5.
        let probe = dir.join(format!(".sc-write-test-{}", util::now_ms()));
        if std::fs::write(&probe, b"ok").is_err() {
            return Err(AppError::bad_request(format!(
                "Нет прав на запись в папку «{}». Выберите другую папку в настройках.",
                util::path_string(&dir)
            )));
        }
        let _ = std::fs::remove_file(&probe);

        let batch_id = uuid::Uuid::new_v4().to_string();
        let total = list.len();
        let mut created = Vec::new();

        {
            let mut inner = self.inner.lock().unwrap();
            let mut reserved: Vec<PathBuf> = inner
                .jobs
                .iter()
                .map(|job| job.file_path.clone())
                .collect();
            for (index, item) in list.iter().enumerate() {
                let title = item
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("Без названия")
                    .trim()
                    .to_string();
                let artist = item
                    .get("artist")
                    .and_then(Value::as_str)
                    .unwrap_or("Неизвестный автор")
                    .trim()
                    .to_string();
                let template = if playlist_title.is_some() {
                    current.filename_template.clone()
                } else {
                    "{artist} - {title}".to_string()
                };
                let desired = util::format_filename(
                    &template,
                    index + 1,
                    &artist,
                    &title,
                    playlist_title.as_deref().unwrap_or(""),
                );
                // Свободное имя подбирается сразу: два разных трека с одинаковым
                // названием получат `…` и `… (1)`, а не перезапишут друг друга.
                let file_path = util::unique_path(&dir, &desired, "mp3", &reserved);
                reserved.push(file_path.clone());
                let filename = file_path
                    .file_stem()
                    .map(|value| value.to_string_lossy().to_string())
                    .unwrap_or(desired);
                let url = item
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let source = item
                    .get("source")
                    .and_then(Value::as_str)
                    .unwrap_or_else(|| detect_source(&url))
                    .to_string();
                let source_url = item
                    .get("sourceUrl")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| url.clone());
                let job = Job {
                    id: uuid::Uuid::new_v4().to_string(),
                    batch_id: batch_id.clone(),
                    url,
                    source,
                    source_url,
                    title: if title.is_empty() {
                        "Без названия".to_string()
                    } else {
                        title
                    },
                    artist: if artist.is_empty() {
                        "Неизвестный автор".to_string()
                    } else {
                        artist
                    },
                    artwork: item.get("artwork").and_then(Value::as_str).map(str::to_string),
                    artwork_full: item
                        .get("artworkFull")
                        .and_then(Value::as_str)
                        .or_else(|| item.get("artwork").and_then(Value::as_str))
                        .map(str::to_string),
                    duration: item.get("duration").and_then(Value::as_f64).unwrap_or(0.0),
                    playlist_title: playlist_title.clone(),
                    number: index + 1,
                    total,
                    dir: dir.clone(),
                    quality: quality.to_string(),
                    embed_cover,
                    status: "queued".to_string(),
                    progress: 0.0,
                    speed: None,
                    eta: None,
                    error: None,
                    file: None,
                    file_size: None,
                    created_at: util::now_ms(),
                    filename,
                    file_path,
                    attempts: 0,
                    cancel_requested: false,
                    already_downloaded: false,
                    error_text: None,
                    output_tail: String::new(),
                    stalled: false,
                    timed_out: false,
                    pid: None,
                };
                created.push(job.id.clone());
                inner.jobs.push(job);
            }
        }
        self.save_queue(true);
        crate::logging::info(
            "downloads",
            &format!("добавлено заданий: {total}, папка: {}", dir.display()),
        );

        // Обложка плейлиста — рядом с треками.
        if let Some(title) = &playlist_title {
            if current.save_playlist_cover {
                let mut urls: Vec<String> = Vec::new();
                if let Some(url) = opts.get("playlistArtwork").and_then(Value::as_str) {
                    urls.push(url.to_string());
                }
                let first_art = {
                    let inner = self.inner.lock().unwrap();
                    inner
                        .jobs
                        .iter()
                        .find(|job| job.batch_id == batch_id)
                        .and_then(|job| job.artwork_full.clone())
                };
                if let Some(url) = first_art {
                    if !urls.contains(&url) {
                        urls.push(url);
                    }
                }
                let cover_dir = dir.clone();
                let _ = title;
                tokio::spawn(async move {
                    if let Some(bytes) = fetch_image(&urls).await {
                        let _ = std::fs::write(cover_dir.join("cover.jpg"), bytes);
                    }
                });
            }
        }

        let state = self.state();
        events::emit("state", state);

        self.notify.notify_one();

        Ok(json!({ "batchId": batch_id, "jobIds": created, "dir": util::path_string(&dir), "total": total }))
    }

    pub fn cancel(&self, job_id: &str) -> bool {
        let (pid, queued) = {
            let mut inner = self.inner.lock().unwrap();
            let is_active = inner.active.as_deref() == Some(job_id);
            let Some(job) = inner.jobs.iter_mut().find(|job| job.id == job_id) else {
                return false;
            };
            if job.status == "queued" {
                job.status = "canceled".to_string();
                job.error = Some("Отменено".to_string());
                (None, true)
            } else if is_active {
                job.cancel_requested = true;
                job.status = "canceled".to_string();
                let pid = job.pid;
                (pid, false)
            } else {
                return false;
            }
        };

        if queued {
            self.emit_job(job_id);
            self.emit_state();
            self.save_queue(true);
            return true;
        }
        if let Some(pid) = pid {
            kill_tree(pid);
        }
        self.emit_job(job_id);
        self.save_queue(true);
        true
    }

    pub fn cancel_all(&self) {
        let ids: Vec<String> = {
            let inner = self.inner.lock().unwrap();
            inner
                .jobs
                .iter()
                .filter(|job| matches!(job.status.as_str(), "queued" | "downloading" | "processing"))
                .map(|job| job.id.clone())
                .collect()
        };
        for id in ids {
            self.cancel(&id);
        }
    }

    pub fn retry(&self, job_id: &str) -> bool {
        {
            let mut inner = self.inner.lock().unwrap();
            let Some(job) = inner.jobs.iter_mut().find(|job| job.id == job_id) else {
                return false;
            };
            if !matches!(job.status.as_str(), "error" | "canceled") {
                return false;
            }
            job.status = "queued".to_string();
            job.error = None;
            job.progress = 0.0;
            job.cancel_requested = false;
            job.already_downloaded = false;
            job.stalled = false;
            job.timed_out = false;
            job.error_text = None;
            job.output_tail.clear();
            job.pid = None;
            job.file = None;
            job.file_size = None;
        }
        self.emit_job(job_id);
        self.emit_state();
        self.save_queue(true);
        self.notify.notify_one();
        true
    }

    /// Удаляет задание из очереди. Активную загрузку сначала нужно отменить.
    pub fn remove(&self, job_id: &str) -> bool {
        let removed = {
            let mut inner = self.inner.lock().unwrap();
            if inner.active.as_deref() == Some(job_id) {
                return false;
            }
            let index = inner.jobs.iter().position(|job| job.id == job_id);
            index.map(|index| inner.jobs.remove(index))
        };
        let Some(job) = removed else {
            return false;
        };
        cleanup_job_temp(&job);
        let _ = std::fs::remove_file(config::data_dir().join(format!("cookies-{}.txt", job.id)));
        self.emit_state();
        self.save_queue(true);
        true
    }

    pub fn clear_finished(&self) {
        {
            let mut inner = self.inner.lock().unwrap();
            inner.jobs.retain(|job| {
                !matches!(job.status.as_str(), "done" | "error" | "canceled" | "skipped")
            });
        }
        self.emit_state();
        self.save_queue(true);
    }

    /// Полностью очищает очередь. Активные процессы останавливаются.
    pub fn clear_all(&self) {
        self.cancel_all();
        let jobs: Vec<Job> = {
            let mut inner = self.inner.lock().unwrap();
            inner.active = None;
            inner.jobs.drain(..).collect()
        };
        for job in &jobs {
            cleanup_job_temp(job);
            let _ = std::fs::remove_file(
                config::data_dir().join(format!("cookies-{}.txt", job.id)),
            );
        }
        self.emit_state();
        self.save_queue(true);
    }

    pub fn shutdown(&self) {
        let pids: Vec<u32> = {
            let inner = self.inner.lock().unwrap();
            inner.jobs.iter().filter_map(|job| job.pid).collect()
        };
        for pid in pids {
            kill_tree(pid);
        }
        {
            let mut inner = self.inner.lock().unwrap();
            for job in inner.jobs.iter_mut() {
                if matches!(job.status.as_str(), "downloading" | "processing") {
                    job.status = "queued".to_string();
                    job.progress = 0.0;
                    job.pid = None;
                    job.cancel_requested = false;
                }
            }
            inner.active = None;
        }
        self.save_queue(true);
        crate::logging::info("app", "приложение закрывается, очередь сохранена");
    }

    /// Папки, которые сейчас используются загрузками (для проверки «открыть папку»).
    pub fn folders(&self) -> Vec<PathBuf> {
        let inner = self.inner.lock().unwrap();
        inner.jobs.iter().map(|job| job.dir.clone()).collect()
    }

    /* --------------------------- сама загрузка -------------------------- */

    async fn run(self: &Arc<Self>, job_id: &str) {
        {
            let mut inner = self.inner.lock().unwrap();
            let Some(job) = inner.jobs.iter_mut().find(|job| job.id == job_id) else {
                return;
            };
            job.status = "downloading".to_string();
            job.progress = 0.0;
            job.cancel_requested = false;
            inner.active = Some(job_id.to_string());
        }
        self.emit_job(job_id);
        self.save_queue(true);
        self.last_activity_ms.store(util::now_ms(), Ordering::Relaxed);

        let snapshot = {
            let inner = self.inner.lock().unwrap();
            inner.jobs.iter().find(|job| job.id == job_id).cloned()
        };
        let Some(job) = snapshot else {
            self.release_active();
            return;
        };
        crate::logging::info(
            "downloads",
            &format!("старт загрузки «{} — {}» ({})", job.artist, job.title, job.url),
        );

        // Даём yt-dlp копию cookies: он перезаписывает файл на выходе, а оригинал
        // должен остаться нетронутым (и не занятым другим процессом).
        let cookies_copy = make_cookies_copy(&job.id);
        let args = self.build_args(&job, cookies_copy.as_deref());
        let log_path = log_dir().join(format!("{}.log", job.id));
        config::ensure_dir(&log_dir());
        let _ = std::fs::write(&log_path, b"");

        let mut command = Command::new(config::python_exe());
        command
            .args(&args)
            .current_dir(config::resources_dir())
            .env("PYTHONUTF8", "1")
            .env("PYTHONIOENCODING", "utf-8")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }

        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(err) => {
                self.finish(
                    &job,
                    "error",
                    None,
                    Some(&format!("Не удалось запустить yt-dlp: {err}")),
                    None,
                );
                return;
            }
        };

        let pid = child.id();
        {
            let mut inner = self.inner.lock().unwrap();
            if let Some(current) = inner.jobs.iter_mut().find(|j| j.id == job_id) {
                current.pid = pid;
            }
        }

        let mut readers = Vec::new();
        if let Some(stdout) = child.stdout.take() {
            readers.push(tokio::spawn(read_stream(self.clone(), job_id.to_string(), stdout, log_path.clone())));
        }
        if let Some(stderr) = child.stderr.take() {
            readers.push(tokio::spawn(read_stream(self.clone(), job_id.to_string(), stderr, log_path.clone())));
        }

        let engine = self.clone();
        let job_id_owned = job_id.to_string();
        let watchdog = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(5)).await;
                let last = engine.last_activity_ms.load(Ordering::Relaxed);
                if util::now_ms().saturating_sub(last) > STALL_AFTER_MS {
                    {
                        let mut inner = engine.inner.lock().unwrap();
                        if let Some(job) = inner.jobs.iter_mut().find(|j| j.id == job_id_owned) {
                            if job.pid.is_some() {
                                job.stalled = true;
                            }
                        }
                    }
                    engine.kill_active(&job_id_owned);
                    break;
                }
                let finished = {
                    let inner = engine.inner.lock().unwrap();
                    inner
                        .jobs
                        .iter()
                        .find(|j| j.id == job_id_owned)
                        .map(|j| j.pid.is_none())
                        .unwrap_or(true)
                };
                if finished {
                    break;
                }
            }
        });

        let status = match tokio::time::timeout(Duration::from_secs(JOB_TIMEOUT_SECS), child.wait()).await {
            Ok(result) => result.ok().and_then(|status| status.code()),
            Err(_) => {
                {
                    let mut inner = self.inner.lock().unwrap();
                    if let Some(job) = inner.jobs.iter_mut().find(|j| j.id == job_id) {
                        job.timed_out = true;
                    }
                }
                if let Some(pid) = pid {
                    kill_tree(pid);
                }
                let _ = child.wait().await;
                None
            }
        };

        watchdog.abort();
        for reader in readers {
            let _ = reader.await;
        }
        {
            let mut inner = self.inner.lock().unwrap();
            if let Some(job) = inner.jobs.iter_mut().find(|j| j.id == job_id) {
                job.pid = None;
            }
        }

        let latest = {
            let inner = self.inner.lock().unwrap();
            inner.jobs.iter().find(|job| job.id == job_id).cloned()
        };
        let Some(latest) = latest else {
            self.release_active();
            return;
        };
        if let Some(path) = cookies_copy.as_ref() {
            let _ = std::fs::remove_file(path);
        }
        // Лог удачного скачивания не нужен, а вот лог ошибки помогает разобраться.
        if let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(&log_path) {
            use std::io::Write;
            let _ = writeln!(file, "\n[scd] процесс завершён с кодом {:?}", status);
        }
        self.finalize(latest, status.unwrap_or(-1));
    }

    fn kill_active(&self, job_id: &str) {
        let pid = {
            let inner = self.inner.lock().unwrap();
            inner
                .jobs
                .iter()
                .find(|job| job.id == job_id)
                .and_then(|job| job.pid)
        };
        if let Some(pid) = pid {
            kill_tree(pid);
        }
    }

    fn release_active(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.active = None;
        drop(inner);
        self.emit_state();
        self.notify.notify_one();
    }

    fn build_args(&self, job: &Job, cookies: Option<&Path>) -> Vec<String> {
        let quality = job.quality.clone();
        let mut args: Vec<String> = vec![
            "-m".into(),
            "yt_dlp".into(),
            "--no-playlist".into(),
            "--no-warnings".into(),
            "--newline".into(),
            "--no-mtime".into(),
            "--socket-timeout".into(),
            "20".into(),
            "--retries".into(),
            "3".into(),
            "--extractor-retries".into(),
            "3".into(),
            "--fragment-retries".into(),
            "3".into(),
            "--ffmpeg-location".into(),
            util::path_string(&config::ffmpeg_dir()),
            "-x".into(),
            "--audio-format".into(),
            "mp3".into(),
            "--audio-quality".into(),
            quality,
            "--add-metadata".into(),
        ];
        if job.embed_cover {
            args.push("--embed-thumbnail".into());
            args.push("--convert-thumbnails".into());
            args.push("jpg".into());
        }
        args.push("--progress-template".into());
        args.push(
            "download:@P@%(progress._percent_str)s|%(progress._speed_str)s|%(progress._eta_str)s".into(),
        );
        args.push("-o".into());
        // Пишем во временное имя, уникальное для задания. Финальное имя
        // подбирается после успешной загрузки — см. `place_output`.
        let temp_stem = job.dir.join(format!(".scd-tmp-{}", job.id));
        args.push(format!("{}.%(ext)s", util::path_string(&temp_stem)));

        let is_youtube = {
            let lower = job.url.to_ascii_lowercase();
            lower.contains("youtube.com") || lower.contains("youtu.be")
        };
        if is_youtube {
            args.push("--format".into());
            args.push("18/bestaudio/best".into());
            args.push("--user-agent".into());
            args.push(crate::http::USER_AGENT.into());
            args.push("--extractor-args".into());
            args.push("youtube:player_client=android,web_music,tv_embedded".into());
        }
        args.push("--trim-filenames".into());
        args.push("90".into());
        args.push("--paths".into());
        args.push(format!("temp:{}", util::path_string(&job.dir)));
        if let Some(cookies) = cookies {
            args.push("--cookies".into());
            args.push(util::path_string(cookies));
        }
        args.push("--".into());
        args.push(job.url.clone());
        args
    }

    fn handle_line(&self, job_id: &str, raw: &str) {
        let line = util::strip_ansi(raw).trim().to_string();
        if line.is_empty() {
            return;
        }
        self.last_activity_ms.store(util::now_ms(), Ordering::Relaxed);

        let mut progress_event = false;
        let mut status_event: Option<String> = None;
        {
            let mut inner = self.inner.lock().unwrap();
            let Some(job) = inner.jobs.iter_mut().find(|job| job.id == job_id) else {
                return;
            };
            job.output_tail.push('\n');
            job.output_tail.push_str(&line);
            if job.output_tail.len() > 6000 {
                let cut = job.output_tail.len() - 6000;
                job.output_tail = job.output_tail[cut..].to_string();
            }

            if let Some(percent) = parse_progress(&line) {
                job.progress = percent.0.clamp(0.0, 100.0);
                job.speed = percent.1;
                job.eta = percent.2;
                progress_event = true;
            } else if line.starts_with("[ExtractAudio]")
                || line.starts_with("[EmbedThumbnail]")
                || line.starts_with("[Metadata]")
                || line.starts_with("[FixupM4a]")
                || line.starts_with("[Merger]")
            {
                job.status = "processing".to_string();
                job.progress = 100.0;
                status_event = Some("processing".to_string());
            } else if line.to_ascii_lowercase().contains("has already been downloaded") {
                job.already_downloaded = true;
            } else if let Some(rest) = line.strip_prefix("ERROR:") {
                job.error_text = Some(rest.trim().to_string());
            }
        }

        if progress_event || status_event.is_some() {
            self.emit_job(job_id);
            if progress_event {
                self.save_queue(false);
            } else {
                self.save_queue(true);
            }
        }
    }

    fn finalize(&self, job: Job, code: i32) {
        let canceled = job.status == "canceled" || job.cancel_requested;
        if canceled {
            cleanup_parts(&job);
            cleanup_temps(&job);
            self.finish(&job, "canceled", None, Some("Отменено"), None);
            return;
        }

        if code == 0 {
            // yt-dlp писал во временное имя; теперь переносим в свободное финальное.
            if let Some(produced) = find_temp_output(&job) {
                if file_size(&produced) > 1024 {
                    match place_output(&job, &produced) {
                        Ok(file) => {
                            let size = file_size(&file);
                            cleanup_job_temp(&job);
                            self.finish(&job, "done", Some(&file), None, Some(size));
                        }
                        Err(err) => {
                            crate::logging::error(
                                "files",
                                &format!("не удалось сохранить «{}»: {err}", job.file_path.display()),
                            );
                            cleanup_job_temp(&job);
                            self.finish(
                                &job,
                                "error",
                                None,
                                Some(
                                    "Не удалось сохранить файл. Проверьте, существует ли папка \
                                     загрузок и доступна ли она для записи.",
                                ),
                                None,
                            );
                        }
                    }
                    return;
                }
            }
            // Совместимость: файл мог оказаться сразу по финальному пути.
            if job.file_path.exists() && file_size(&job.file_path) > 1024 {
                let size = file_size(&job.file_path);
                self.finish(&job, "done", Some(&job.file_path), None, Some(size));
                return;
            }
            let message = job
                .error_text
                .clone()
                .unwrap_or_else(|| "Файл не был создан. Проверьте лог.".to_string());
            cleanup_job_temp(&job);
            self.finish(&job, "error", None, Some(&message), None);
            return;
        }

        let transient = job.stalled
            || job.timed_out
            || {
                let output = job.output_tail.to_ascii_lowercase();
                [
                    "10054",
                    "10060",
                    "econnreset",
                    "etimedout",
                    "timed out",
                    "timeout",
                    "temporary failure",
                    "getaddrinfo",
                    "unable to download webpage",
                ]
                .iter()
                .any(|needle| output.contains(needle))
            };

        if transient && job.attempts < 1 {
            {
                let mut inner = self.inner.lock().unwrap();
                if let Some(current) = inner.jobs.iter_mut().find(|j| j.id == job.id) {
                    current.attempts = 1;
                    current.status = "queued".to_string();
                    current.progress = 0.0;
                    current.error = None;
                    current.output_tail.clear();
                    current.stalled = false;
                    current.timed_out = false;
                    current.pid = None;
                }
                inner.active = None;
            }
            self.emit_job(&job.id);
            self.emit_state();
            let engine = engine();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(4)).await;
                engine.notify.notify_one();
            });
            return;
        }

        let mut message = job.error_text.clone().unwrap_or_default();
        if job.stalled || job.timed_out {
            message = "Загрузка зависла: SoundCloud не отдаёт данные. Попробуйте ещё раз.".to_string();
        }
        if message.is_empty() {
            let last = job
                .output_tail
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .filter(|line| {
                    let lower = line.to_ascii_lowercase();
                    lower.contains("error") || lower.contains("failed") || lower.contains("unable")
                })
                .next_back();
            message = last
                .map(str::to_string)
                .unwrap_or_else(|| format!("yt-dlp завершился с кодом {code}."));
        }
        let message = humanize_error(&message);
        cleanup_temps(&job);
        self.finish(&job, "error", None, Some(&message), None);
    }

    fn finish(&self, job: &Job, status: &str, file: Option<&Path>, error: Option<&str>, size: Option<u64>) {
        let file_size = size.or_else(|| file.map(file_size).filter(|value| *value > 0)).or(job.file_size);
        {
            let mut inner = self.inner.lock().unwrap();
            if let Some(current) = inner.jobs.iter_mut().find(|j| j.id == job.id) {
                current.status = status.to_string();
                current.error = error.map(str::to_string);
                if let Some(file) = file {
                    current.file = Some(file.to_path_buf());
                }
                current.file_size = file_size;
                current.pid = None;
                if status == "done" {
                    current.progress = 100.0;
                }
            }
            inner.active = None;
        }

        self.record_history(job, status, file, error, file_size);
        self.save_queue(true);

        match status {
            "done" | "skipped" => crate::logging::info(
                "downloads",
                &format!(
                    "готово: «{} — {}» → {}",
                    job.artist,
                    job.title,
                    file.map(|path| util::path_string(path))
                        .unwrap_or_else(|| util::path_string(&job.file_path))
                ),
            ),
            "error" => crate::logging::error(
                "downloads",
                &format!(
                    "ошибка загрузки «{} — {}»: {}",
                    job.artist,
                    job.title,
                    error.unwrap_or("неизвестная ошибка")
                ),
            ),
            _ => crate::logging::info(
                "downloads",
                &format!("загрузка «{} — {}» остановлена", job.artist, job.title),
            ),
        }

        self.emit_job(&job.id);
        self.emit_state();
        let engine = engine();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(350)).await;
            engine.notify.notify_one();
        });
    }
}

fn load_history() -> Vec<Value> {
    let path = config::history_path();
    let Some(value) = crate::store::read_json(&path) else {
        if path.exists() {
            crate::logging::error("history", "history.json повреждён, файл отложен");
            crate::store::quarantine(&path);
        }
        return Vec::new();
    };
    let mut items = match value {
        Value::Array(items) => items,
        other => other
            .get("history")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
    };
    // Совместимость с историей 2.0: там не было id, статуса и сервиса.
    for item in items.iter_mut() {
        let Some(map) = item.as_object_mut() else {
            continue;
        };
        if !map.contains_key("id") {
            map.insert("id".into(), json!(uuid::Uuid::new_v4().to_string()));
        }
        if !map.contains_key("status") {
            map.insert("status".into(), json!("done"));
        }
        if !map.contains_key("source") {
            let url = map.get("url").and_then(Value::as_str).unwrap_or_default();
            map.insert("source".into(), json!(detect_source(url)));
        }
        if !map.contains_key("url") {
            map.insert("url".into(), Value::Null);
        }
        if !map.contains_key("error") {
            map.insert("error".into(), Value::Null);
        }
    }
    let excess = items.len().saturating_sub(MAX_HISTORY);
    if excess > 0 {
        items.drain(0..excess);
    }
    items
}

fn save_history(items: &[Value]) {
    let value = Value::Array(items.to_vec());
    if let Err(err) = crate::store::write_json(&config::history_path(), &value) {
        crate::logging::error("history", &format!("не удалось сохранить историю: {err}"));
    }
}

fn load_queue() -> Vec<Job> {
    let path = config::queue_path();
    let Some(value) = crate::store::read_json(&path) else {
        if path.exists() {
            crate::logging::error("queue", "queue.json повреждён, файл отложен");
            crate::store::quarantine(&path);
        }
        return Vec::new();
    };
    let items = value
        .get("jobs")
        .and_then(Value::as_array)
        .cloned()
        .or_else(|| value.as_array().cloned())
        .unwrap_or_default();
    let mut out: Vec<Job> = Vec::new();
    for item in items {
        let Some(mut job) = Job::from_queue(&item) else {
            continue;
        };
        if job.id.is_empty() {
            job.id = uuid::Uuid::new_v4().to_string();
        }
        if job.batch_id.is_empty() {
            job.batch_id = job.id.clone();
        }
        if job.created_at == 0 {
            job.created_at = util::now_ms();
        }
        if matches!(job.status.as_str(), "done" | "skipped") {
            job.progress = 100.0;
        }
        if out.iter().any(|other| other.id == job.id) {
            continue;
        }
        out.push(job);
    }
    out
}

// Старые имена функций оставлены для мест вызова, но теперь работают по id
// задания и не могут задеть чужой файл с похожим названием.
fn find_temp_output(job: &Job) -> Option<PathBuf> {
    let prefix = format!(".scd-tmp-{}", job.id).to_lowercase();
    let entries = std::fs::read_dir(&job.dir).ok()?;
    let mut best: Option<(u64, PathBuf)> = None;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if !name.starts_with(&prefix) {
            continue;
        }
        let is_audio = [
            ".mp3", ".m4a", ".webm", ".opus", ".aac", ".mp4", ".ogg", ".flac",
        ]
        .iter()
        .any(|ext| name.ends_with(*ext));
        if !is_audio {
            continue;
        }
        let path = entry.path();
        let size = file_size(&path);
        if best.as_ref().map(|(current, _)| size > *current).unwrap_or(true) {
            best = Some((size, path));
        }
    }
    best.map(|(_, path)| path)
}

/// Переносит готовый временный файл в свободное финальное имя.
fn place_output(job: &Job, produced: &Path) -> std::io::Result<PathBuf> {
    let extension = produced
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("mp3")
        .to_string();

    for _ in 0..64 {
        let target = util::unique_path(&job.dir, &job.filename, &extension, &[]);
        if produced == target.as_path() {
            return Ok(target);
        }
        // hard_link атомарно падает, если целевое имя уже занято.
        match std::fs::hard_link(produced, &target) {
            Ok(()) => {
                let _ = std::fs::remove_file(produced);
                return Ok(target);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => {
                if target.exists() {
                    continue;
                }
                return std::fs::rename(produced, &target).map(|_| target);
            }
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "не удалось подобрать свободное имя файла",
    ))
}

/// Удаляет только временные файлы этого задания (по его id).
fn cleanup_job_temp(job: &Job) {
    let prefix = format!(".scd-tmp-{}", job.id).to_lowercase();
    let Ok(entries) = std::fs::read_dir(&job.dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if name.starts_with(&prefix) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn cleanup_parts(job: &Job) {
    cleanup_job_temp(job);
}

fn cleanup_temps(job: &Job) {
    cleanup_job_temp(job);
}

async fn read_stream<R>(engine: Arc<Engine>, job_id: String, stream: R, log_path: PathBuf)
where
    R: tokio::io::AsyncRead + Unpin,
{
    use tokio::io::AsyncWriteExt;
    let mut reader = BufReader::new(stream).lines();
    let mut log = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .await
        .ok();
    while let Ok(Some(line)) = reader.next_line().await {
        if let Some(file) = log.as_mut() {
            let safe = crate::logging::redact(&line);
            let _ = file.write_all(safe.as_bytes()).await;
        }
        engine.handle_line(&job_id, &line);
    }
}

fn parse_progress(line: &str) -> Option<(f64, Option<String>, Option<String>)> {
    let start = line.find("@P@")?;
    let rest = line[start + 3..].trim();
    let mut parts = rest.splitn(3, '|');
    let percent_raw = parts.next()?.trim().trim_end_matches('%').trim();
    let percent = percent_raw.replace(',', ".").parse::<f64>().ok()?;
    let speed = parts
        .next()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string);
    let eta = parts
        .next()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string);
    Some((percent, speed, eta))
}

fn humanize_error(message: &str) -> String {
    let lower = message.to_ascii_lowercase();
    let pick = |text: &str| text.to_string();
    if lower.contains("404") || lower.contains("not found") {
        return pick("Трек удалён или недоступен.");
    }
    if lower.contains("403") || lower.contains("forbidden") || lower.contains("snip") {
        return pick("Трек доступен только по подписке SoundCloud Go+.");
    }
    if lower.contains("private") || lower.contains("secret") {
        return pick("Приватный трек: подключите аккаунт с доступом.");
    }
    if lower.contains("unable to download webpage")
        || lower.contains("unable to download json")
        || lower.contains("10054")
        || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("connection")
    {
        return pick("Сеть недоступна или SoundCloud временно ограничил запросы. Повторите позже.");
    }
    if lower.contains("unsupported url") {
        return pick("Этот тип ссылки не поддерживается.");
    }
    if lower.contains("unable to create directory")
        || lower.contains("permission denied")
        || lower.contains("winerror 5")
        || lower.contains("[errno 13]")
    {
        return pick("Нет прав на запись в папку загрузок. Выберите другую папку в настройках.");
    }
    let trimmed = message.trim_start_matches('[');
    let cleaned = if message.starts_with('[') {
        match message.find(']') {
            Some(pos) => message[pos + 1..].trim().to_string(),
            None => trimmed.to_string(),
        }
    } else {
        message.to_string()
    };
    util::truncate(&cleaned, 300)
}

fn file_size(path: &Path) -> u64 {
    std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0)
}

async fn fetch_image(urls: &[String]) -> Option<Vec<u8>> {
    let client = crate::http::http();
    for url in urls {
        if url.is_empty() {
            continue;
        }
        let Ok(response) = client
            .get(url)
            .header(reqwest::header::ACCEPT, "image/*")
            .send()
            .await
        else {
            continue;
        };
        let is_image = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(|value| value.starts_with("image/"))
            .unwrap_or(false);
        if !response.status().is_success() || !is_image {
            continue;
        }
        let Ok(bytes) = response.bytes().await else {
            continue;
        };
        if bytes.len() > 2000 {
            return Some(bytes.to_vec());
        }
    }
    None
}

/// Убивает процесс вместе с дочерними (yt-dlp запускает ffmpeg).
pub fn kill_tree(pid: u32) {
    #[cfg(windows)]
    {
        let mut command = std::process::Command::new("taskkill");
        command
            .args(["/pid", &pid.to_string(), "/T", "/F"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000);
        }
        let _ = command.spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
    }
}
