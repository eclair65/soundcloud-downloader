//! Пути и настройки приложения.
//!
//! Раскладка на диске:
//! ```text
//! SoundCloud Downloader\
//!   SoundCloud Downloader.exe      <- этот бинарник
//!   resources\app\public\…         <- интерфейс (html/css/js)
//!   resources\app\vendor\python\…  <- встроенный Python с yt-dlp
//!   resources\app\bin\ffmpeg\bin\… <- ffmpeg
//!   data\settings.json             <- настройки
//!   downloads\                     <- музыка по умолчанию
//! ```

use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};

use serde_json::{json, Map, Value};

use crate::error::{AppError, AppResult};

const SETTINGS_FILE: &str = "settings.json";
const HISTORY_FILE: &str = "history.json";
const COOKIES_FILE: &str = "cookies.txt";

#[derive(Debug, Clone)]
pub struct Settings {
    pub download_dir: PathBuf,
    pub quality: String,
    pub embed_cover: bool,
    pub save_playlist_cover: bool,
    pub folder_per_playlist: bool,
    pub filename_template: String,
    pub oauth_token: Option<String>,
    pub spotify_dc: Option<String>,
    pub youtube_profile_url: Option<String>,
    pub spotify_profile_url: Option<String>,
    pub port: u16,
    pub open_browser: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            download_dir: downloads_dir(),
            quality: "320".to_string(),
            embed_cover: true,
            save_playlist_cover: true,
            folder_per_playlist: true,
            filename_template: "{index} - {artist} - {title}".to_string(),
            oauth_token: None,
            spotify_dc: None,
            youtube_profile_url: None,
            spotify_profile_url: None,
            port: 8765,
            open_browser: false,
        }
    }
}

impl Settings {
    fn from_json(raw: &Value) -> Self {
        let mut out = Self::default();
        if let Some(text) = raw.get("downloadDir").and_then(Value::as_str) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                out.download_dir = clean_path(trimmed);
            }
        }
        if let Some(text) = raw.get("quality").and_then(Value::as_str) {
            if matches!(text, "320" | "256" | "192" | "vbr") {
                out.quality = text.to_string();
            }
        }
        if let Some(v) = raw.get("embedCover").and_then(Value::as_bool) {
            out.embed_cover = v;
        }
        if let Some(v) = raw.get("savePlaylistCover").and_then(Value::as_bool) {
            out.save_playlist_cover = v;
        }
        if let Some(v) = raw.get("folderPerPlaylist").and_then(Value::as_bool) {
            out.folder_per_playlist = v;
        }
        if let Some(text) = raw.get("filenameTemplate").and_then(Value::as_str) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                out.filename_template = trimmed.to_string();
            }
        }
        out.oauth_token = opt_string(raw.get("oauthToken"));
        out.spotify_dc = opt_string(raw.get("spotifyDc"));
        out.youtube_profile_url = opt_string(raw.get("youtubeProfileUrl"));
        out.spotify_profile_url = opt_string(raw.get("spotifyProfileUrl"));
        if let Some(v) = raw.get("port").and_then(Value::as_u64) {
            out.port = v as u16;
        }
        if let Some(v) = raw.get("openBrowser").and_then(Value::as_bool) {
            out.open_browser = v;
        }
        out
    }

    fn to_json(&self) -> Value {
        json!({
            "downloadDir": self.download_dir.to_string_lossy(),
            "quality": self.quality,
            "embedCover": self.embed_cover,
            "savePlaylistCover": self.save_playlist_cover,
            "folderPerPlaylist": self.folder_per_playlist,
            "filenameTemplate": self.filename_template,
            "oauthToken": self.oauth_token,
            "spotifyDc": self.spotify_dc,
            "youtubeProfileUrl": self.youtube_profile_url,
            "spotifyProfileUrl": self.spotify_profile_url,
            "port": self.port,
            "openBrowser": self.open_browser,
        })
    }

    /// Версия настроек для интерфейса: без секретов, но с флагами наличия.
    pub fn public_json(&self) -> Value {
        json!({
            "downloadDir": self.download_dir.to_string_lossy(),
            "quality": self.quality,
            "embedCover": self.embed_cover,
            "savePlaylistCover": self.save_playlist_cover,
            "folderPerPlaylist": self.folder_per_playlist,
            "filenameTemplate": self.filename_template,
            "youtubeProfileUrl": self.youtube_profile_url,
            "spotifyProfileUrl": self.spotify_profile_url,
            "port": self.port,
            "openBrowser": self.open_browser,
            "hasToken": self.oauth_token.is_some(),
            "hasSpotify": self.spotify_dc.is_some(),
        })
    }
}

fn opt_string(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Приводит путь к нормальному виду: схлопывает повторные слэши.
/// Старые настройки успели записать `C:\\Users\\...` (два разделителя),
/// из-за чего путь выглядел странно и хуже сравнивался. UNC-пути (`\\server`)
/// сохраняют начальный двойной слэш.
fn clean_path(text: &str) -> PathBuf {
    let text = text.trim();
    let mut out = String::with_capacity(text.len());
    let mut prev_sep = false;
    for (index, ch) in text.chars().enumerate() {
        let is_sep = ch == '\\' || ch == '/';
        if is_sep {
            if !prev_sep || index < 2 {
                out.push(std::path::MAIN_SEPARATOR);
            }
            prev_sep = true;
        } else {
            out.push(ch);
            prev_sep = false;
        }
    }
    PathBuf::from(out)
}

/* ------------------------------ пути ------------------------------ */

static BASE_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Корень приложения: папка, где лежит exe (в dev-сборке — корень проекта).
pub fn base_dir() -> &'static Path {
    BASE_DIR.get_or_init(|| {
        if let Ok(dir) = std::env::var("SCD_BASE_DIR") {
            let path = PathBuf::from(dir);
            if path.is_dir() {
                return path;
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                if dir.join("resources").join("app").is_dir() {
                    return dir.to_path_buf();
                }
                // target\release\app.exe -> корень проекта
                if let Some(root) = dir.parent().and_then(Path::parent).and_then(Path::parent) {
                    if root.join("resources").join("app").is_dir() {
                        return root.to_path_buf();
                    }
                }
            }
        }
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    })
}

pub fn resources_dir() -> PathBuf {
    base_dir().join("resources").join("app")
}

pub fn public_dir() -> PathBuf {
    resources_dir().join("public")
}

pub fn data_dir() -> PathBuf {
    base_dir().join("data")
}

pub fn downloads_dir() -> PathBuf {
    base_dir().join("downloads")
}

pub fn python_exe() -> PathBuf {
    resources_dir().join("vendor").join("python").join("python.exe")
}

pub fn ffmpeg_dir() -> PathBuf {
    resources_dir().join("bin").join("ffmpeg").join("bin")
}

pub fn ffmpeg_exe() -> PathBuf {
    ffmpeg_dir().join("ffmpeg.exe")
}

pub fn settings_path() -> PathBuf {
    data_dir().join(SETTINGS_FILE)
}

pub fn history_path() -> PathBuf {
    data_dir().join(HISTORY_FILE)
}

pub fn cookies_path() -> PathBuf {
    data_dir().join(COOKIES_FILE)
}

pub fn ensure_dir(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
}

/* ---------------------------- состояние ---------------------------- */

static SETTINGS: OnceLock<RwLock<Settings>> = OnceLock::new();

fn cell() -> &'static RwLock<Settings> {
    SETTINGS.get_or_init(|| RwLock::new(load()))
}

fn load() -> Settings {
    ensure_dir(&data_dir());
    let raw = std::fs::read_to_string(settings_path())
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .unwrap_or(Value::Null);
    let mut settings = Settings::from_json(&raw);
    if std::fs::create_dir_all(&settings.download_dir).is_err() {
        settings.download_dir = downloads_dir();
        ensure_dir(&settings.download_dir);
    }
    settings
}

pub fn settings() -> Settings {
    cell().read().map(|s| s.clone()).unwrap_or_default()
}

fn persist(settings: &Settings) {
    ensure_dir(&data_dir());
    let text = serde_json::to_string_pretty(&settings.to_json()).unwrap_or_default();
    let _ = std::fs::write(settings_path(), text);
}

/// Частичное обновление настроек из JSON-тела запроса.
pub fn save_settings(patch: &Value) -> AppResult<Settings> {
    let mut guard = cell()
        .write()
        .map_err(|_| AppError::internal("Настройки недоступны"))?;

    if let Some(text) = patch.get("downloadDir").and_then(Value::as_str) {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            let dir = clean_path(trimmed);
            std::fs::create_dir_all(&dir).map_err(|err| {
                AppError::bad_request(format!(
                    "Не удалось создать папку «{}»: {err}",
                    dir.to_string_lossy()
                ))
            })?;
            guard.download_dir = dir;
        }
    }
    if let Some(text) = patch.get("quality").and_then(Value::as_str) {
        if matches!(text, "320" | "256" | "192" | "vbr") {
            guard.quality = text.to_string();
        }
    }
    if let Some(v) = patch.get("embedCover").and_then(Value::as_bool) {
        guard.embed_cover = v;
    }
    if let Some(v) = patch.get("savePlaylistCover").and_then(Value::as_bool) {
        guard.save_playlist_cover = v;
    }
    if let Some(v) = patch.get("folderPerPlaylist").and_then(Value::as_bool) {
        guard.folder_per_playlist = v;
    }
    if let Some(text) = patch.get("filenameTemplate").and_then(Value::as_str) {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            guard.filename_template = trimmed.to_string();
        }
    }
    if patch.get("oauthToken").is_some() {
        guard.oauth_token = opt_string(patch.get("oauthToken"));
    }
    if patch.get("spotifyDc").is_some() {
        guard.spotify_dc = opt_string(patch.get("spotifyDc"));
    }
    if patch.get("youtubeProfileUrl").is_some() {
        guard.youtube_profile_url = opt_string(patch.get("youtubeProfileUrl"));
    }
    if patch.get("spotifyProfileUrl").is_some() {
        guard.spotify_profile_url = opt_string(patch.get("spotifyProfileUrl"));
    }
    if let Some(v) = patch.get("openBrowser").and_then(Value::as_bool) {
        guard.open_browser = v;
    }

    let snapshot = guard.clone();
    drop(guard);
    persist(&snapshot);
    Ok(snapshot)
}

/// Сохранить только один ключ (используется после открытия профиля канала).
pub fn set_setting(key: &str, value: Value) {
    let mut map = Map::new();
    map.insert(key.to_string(), value);
    let _ = save_settings(&Value::Object(map));
}

/// Список папок из истории загрузок — нужен для кнопки «открыть папку».
pub fn history_folders() -> Vec<PathBuf> {
    let Ok(text) = std::fs::read_to_string(history_path()) else {
        return Vec::new();
    };
    let Ok(items) = serde_json::from_str::<Vec<Value>>(&text) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        if let Some(dir) = item.get("dir").and_then(Value::as_str) {
            out.push(PathBuf::from(dir));
        } else if let Some(file) = item.get("file").and_then(Value::as_str) {
            if let Some(parent) = Path::new(file).parent() {
                out.push(parent.to_path_buf());
            }
        }
    }
    out
}
