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
const MAX_HISTORY: usize = 300;
const HISTORY_IN_STATE: usize = 30;
const STALL_AFTER_MS: u64 = 120_000;
const JOB_TIMEOUT_SECS: u64 = 45 * 60;

#[derive(Debug, Clone)]
pub struct Job {
    pub id: String,
    pub batch_id: String,
    pub url: String,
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
}

static ENGINE: Lazy<Arc<Engine>> = Lazy::new(|| Engine::start());

pub fn engine() -> Arc<Engine> {
    ENGINE.clone()
}

fn log_dir() -> PathBuf {
    config::data_dir().join(LOG_DIR_NAME)
}

/// Копия cookies.txt для одного задания: yt-dlp переписывает файл cookies при
/// выходе и падает с PermissionError, если оригинал занят или только для чтения.
fn make_cookies_copy(job_id: &str) -> Option<PathBuf> {
    let source = config::cookies_path();
    if !source.is_file() {
        return None;
    }
    let target = config::data_dir().join(format!("cookies-{job_id}.txt"));
    std::fs::copy(&source, &target).ok()?;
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
        let engine = Arc::new(Engine {
            inner: Mutex::new(Inner {
                jobs: Vec::new(),
                active: None,
            }),
            history: Mutex::new(history),
            notify: Notify::new(),
            last_activity_ms: AtomicU64::new(util::now_ms()),
        });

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

        let root = current.download_dir.clone();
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
                let filename = util::format_filename(
                    &template,
                    index + 1,
                    &artist,
                    &title,
                    playlist_title.as_deref().unwrap_or(""),
                );
                let file_path = dir.join(format!("{filename}.mp3"));
                let job = Job {
                    id: uuid::Uuid::new_v4().to_string(),
                    batch_id: batch_id.clone(),
                    url: item
                        .get("url")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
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
            return true;
        }
        if let Some(pid) = pid {
            kill_tree(pid);
        }
        self.emit_job(job_id);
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
            if !matches!(job.status.as_str(), "error" | "canceled" | "skipped") {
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
        }
        self.emit_job(job_id);
        self.emit_state();
        self.notify.notify_one();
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
    }

    pub fn shutdown(&self) {
        let pids: Vec<u32> = {
            let inner = self.inner.lock().unwrap();
            inner.jobs.iter().filter_map(|job| job.pid).collect()
        };
        for pid in pids {
            kill_tree(pid);
        }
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
        self.last_activity_ms.store(util::now_ms(), Ordering::Relaxed);

        let snapshot = {
            let inner = self.inner.lock().unwrap();
            inner.jobs.iter().find(|job| job.id == job_id).cloned()
        };
        let Some(job) = snapshot else {
            self.release_active();
            return;
        };

        // Уже скачан — не тратим трафик.
        if job.file_path.exists() && file_size(&job.file_path) > 1024 {
            self.finish(&job, "skipped", None, Some("Уже скачан ранее"), None);
            return;
        }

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
        let template = util::path_string(&job.file_path)
            .replace('%', "%%")
            .trim_end_matches(".mp3")
            .to_string()
            + ".%(ext)s";
        args.push(template);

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
            let mut file = job.file_path.clone();
            if !file.exists() {
                if let Some(found) = find_output(&job) {
                    file = found;
                }
            }
            if file.exists() {
                let size = file_size(&file);
                if size > 1024 {
                    self.finish(&job, "done", Some(&file), None, Some(size));
                    return;
                }
            }
            if job.already_downloaded && job.file_path.exists() {
                self.finish(
                    &job,
                    "skipped",
                    Some(&job.file_path),
                    Some("Уже скачан ранее"),
                    None,
                );
                return;
            }
            let message = job
                .error_text
                .clone()
                .unwrap_or_else(|| "Файл не был создан. Проверьте лог.".to_string());
            self.finish(&job, "error", None, Some(&message), None);
            return;
        }

        if code == 1 && job.already_downloaded {
            self.finish(
                &job,
                "skipped",
                Some(&job.file_path),
                Some("Уже скачан ранее"),
                None,
            );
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

        if status == "done" || status == "skipped" {
            let entry = json!({
                "title": job.title,
                "artist": job.artist,
                "file": file.map(util::path_string).or_else(|| Some(util::path_string(&job.file_path))),
                "dir": util::path_string(&job.dir),
                "playlistTitle": job.playlist_title,
                "finishedAt": util::now_ms(),
            });
            let mut history = self.history.lock().unwrap();
            history.push(entry);
            let excess = history.len().saturating_sub(MAX_HISTORY);
            if excess > 0 {
                history.drain(0..excess);
            }
            let snapshot = history.clone();
            drop(history);
            save_history(&snapshot);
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
    let Ok(text) = std::fs::read_to_string(config::history_path()) else {
        return Vec::new();
    };
    let Ok(mut items) = serde_json::from_str::<Vec<Value>>(&text) else {
        return Vec::new();
    };
    let excess = items.len().saturating_sub(MAX_HISTORY);
    if excess > 0 {
        items.drain(0..excess);
    }
    items
}

fn save_history(items: &[Value]) {
    if let Ok(text) = serde_json::to_string(items) {
        let _ = std::fs::write(config::history_path(), text);
    }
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
            let _ = file.write_all(line.as_bytes()).await;
            let _ = file.write_all(b"\n").await;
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

fn find_output(job: &Job) -> Option<PathBuf> {
    let prefix = job.filename.to_lowercase();
    let entries = std::fs::read_dir(&job.dir).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if name.starts_with(&prefix) && name.ends_with(".mp3") {
            return Some(entry.path());
        }
    }
    None
}

fn cleanup_parts(job: &Job) {
    let prefix = job.filename.to_lowercase();
    let Ok(entries) = std::fs::read_dir(&job.dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if name.starts_with(&prefix)
            && (name.ends_with(".part") || name.ends_with(".ytdl") || name.ends_with(".temp"))
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn cleanup_temps(job: &Job) {
    let prefix = job.filename.to_lowercase();
    let Ok(entries) = std::fs::read_dir(&job.dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if !name.starts_with(&prefix) {
            continue;
        }
        let is_temp = [".m4a", ".webm", ".opus", ".aac", ".mp4", ".part", ".ytdl", ".temp"]
            .iter()
            .any(|ext| name.ends_with(ext));
        if is_temp {
            let _ = std::fs::remove_file(entry.path());
        }
    }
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
