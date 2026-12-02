//! Версии и обновление внешних компонентов: yt-dlp и FFmpeg.
//!
//! Обновление никогда не запускается во время активных загрузок. Перед
//! заменой файлов создаётся резервная копия, а после обновления версия
//! проверяется. Если проверка не прошла — автоматический откат.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::error::{AppError, AppResult};

const YTDLP_BACKUP_PREFIX: &str = "yt-dlp-";
const FFMPEG_BACKUP_PREFIX: &str = "ffmpeg-";
const FFMPEG_API: &str = "https://api.github.com/repos/GyanD/codexffmpeg/releases/latest";
const FFMPEG_VERSION_URL: &str = "https://www.gyan.dev/ffmpeg/builds/release-version";
const YTDLP_API: &str = "https://api.github.com/repos/yt-dlp/yt-dlp/releases/latest";
const YTDLP_PYPI: &str = "https://pypi.org/pypi/yt-dlp/json";
const MAX_COMPONENT_BYTES: u64 = 160 * 1024 * 1024;

#[cfg(windows)]
const HIDE_WINDOW: u32 = 0x0800_0000;

/* ------------------------------- версии ------------------------------- */

pub fn ytdlp_version() -> Option<String> {
    let output = run(
        &crate::config::python_exe(),
        &["-m", "yt_dlp", "--version"],
    )?;
    let line = output.lines().next()?.trim().to_string();
    if line.is_empty() { None } else { Some(line) }
}

pub fn ffmpeg_version() -> Option<String> {
    let output = run(&crate::config::ffmpeg_exe(), &["-version"])?;
    let first = output.lines().next()?.trim();
    let version = first
        .strip_prefix("ffmpeg version ")
        .unwrap_or(first)
        .split_whitespace()
        .next()
        .unwrap_or(first)
        .trim()
        .to_string();
    if version.is_empty() { None } else { Some(version) }
}

/// Текущие версии + последняя проверка из `data/components.json`.
pub fn info() -> Value {
    let cached = read_cache();
    json!({
        "ytdlp": ytdlp_version(),
        "ffmpeg": ffmpeg_version(),
        "latestYtdlp": cached.get("latestYtdlp").cloned().unwrap_or(Value::Null),
        "latestFfmpeg": cached.get("latestFfmpeg").cloned().unwrap_or(Value::Null),
        "checkedAt": cached.get("checkedAt").cloned().unwrap_or(Value::Null),
        "ytdlpBackup": newest_backup(YTDLP_BACKUP_PREFIX)
            .map(|path| path.file_name().map(|name| name.to_string_lossy().to_string())),
        "ffmpegBackup": newest_backup(FFMPEG_BACKUP_PREFIX)
            .map(|path| path.file_name().map(|name| name.to_string_lossy().to_string())),
    })
}

#[derive(Debug, Clone)]
struct FfmpegAsset {
    version: String,
    url: String,
    size: u64,
    sha256: Option<String>,
}

/// Берёт свежую сборку essentials с GitHub-зеркала GyanD/codexffmpeg.
/// GitHub доступнее и быстрее, чем прямой gyan.dev, и отдаёт SHA-256.
async fn latest_ffmpeg_asset() -> Option<FfmpegAsset> {
    let (status, text) = crate::http::get_text(
        FFMPEG_API,
        &[("Accept", "application/vnd.github+json")],
        1,
    )
    .await?;
    if status != 200 {
        return None;
    }
    let value = serde_json::from_str::<Value>(&text).ok()?;
    let version = value
        .get("tag_name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim_start_matches(['v', 'V'])
        .to_string();
    if version.is_empty() {
        return None;
    }
    for asset in value.get("assets").and_then(Value::as_array)? {
        let name = asset
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !name.ends_with("-essentials_build.zip") {
            continue;
        }
        let url = asset
            .get("browser_download_url")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if url.is_empty() {
            continue;
        }
        let size = asset.get("size").and_then(Value::as_u64).unwrap_or(0);
        let digest = asset
            .get("digest")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim_start_matches("sha256:")
            .to_string();
        return Some(FfmpegAsset {
            version,
            url,
            size,
            sha256: if digest.is_empty() { None } else { Some(digest) },
        });
    }
    None
}

/// Проверяет, есть ли новые версии yt-dlp и FFmpeg.
pub async fn check() -> Value {
    let current_ytdlp = ytdlp_version();
    let current_ffmpeg = ffmpeg_version();

    let latest_ytdlp = {
        let (status, text) = crate::http::get_text(
            YTDLP_API,
            &[("Accept", "application/vnd.github+json")],
            1,
        )
        .await
        .unwrap_or((0, String::new()));
        if status == 200 {
            serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|value| {
                    value
                        .get("tag_name")
                        .and_then(Value::as_str)
                        .map(|tag| tag.trim_start_matches('v').to_string())
                })
        } else {
            None
        }
    };

    let latest_ffmpeg = match latest_ffmpeg_asset().await {
        Some(asset) => Some(asset.version),
        None => {
            // Резервный источник, если GitHub временно недоступен.
            let (status, text) = crate::http::get_text(FFMPEG_VERSION_URL, &[], 1)
                .await
                .unwrap_or((0, String::new()));
            if status == 200 {
                let text = text.trim().to_string();
                if text.is_empty() { None } else { Some(text) }
            } else {
                None
            }
        }
    };

    let ytdlp_available = match (&current_ytdlp, &latest_ytdlp) {
        (Some(current), Some(latest)) => current != latest,
        _ => false,
    };
    let ffmpeg_available = match (&current_ffmpeg, &latest_ffmpeg) {
        (Some(current), Some(latest)) => {
            !current.starts_with(latest.as_str()) && !latest.starts_with(current.as_str())
        }
        _ => false,
    };

    let checked_at = crate::util::now_ms();
    let cache = json!({
        "ytdlp": current_ytdlp,
        "ffmpeg": current_ffmpeg,
        "latestYtdlp": latest_ytdlp,
        "latestFfmpeg": latest_ffmpeg,
        "checkedAt": checked_at,
    });
    write_cache(&cache);

    crate::logging::info(
        "components",
        &format!("проверка компонентов: yt-dlp {:?}, FFmpeg {:?}", current_ytdlp, current_ffmpeg),
    );

    json!({
        "ok": true,
        "ytdlp": current_ytdlp,
        "ffmpeg": current_ffmpeg,
        "latestYtdlp": latest_ytdlp,
        "latestFfmpeg": latest_ffmpeg,
        "ytdlpAvailable": ytdlp_available,
        "ffmpegAvailable": ffmpeg_available,
        "checkedAt": checked_at,
        "error": if latest_ytdlp.is_none() || latest_ffmpeg.is_none() {
            Some("Не удалось проверить часть компонентов: нет связи с сервером обновлений.")
        } else {
            None
        },
    })
}

/* ------------------------------ обновление ---------------------------- */

/// Обновляет yt-dlp из wheel-пакета PyPI. Встроенный Python идёт без pip,
/// поэтому пакет распаковывается вручную в `vendor/python/yt_dlp`.
pub async fn update_ytdlp() -> AppResult<Value> {
    ensure_idle()?;
    let Some(previous) = ytdlp_version() else {
        return Err(AppError::bad_request(
            "Не удалось определить текущую версию yt-dlp. Проверьте встроенный Python.",
        ));
    };
    crate::logging::info("components", &format!("обновление yt-dlp с {previous}"));

    let (status, text) = crate::http::get_text(YTDLP_PYPI, &[("Accept", "application/json")], 1)
        .await
        .unwrap_or((0, String::new()));
    if status != 200 {
        return Err(AppError::new(
            502,
            "Не удалось проверить новую версию yt-dlp: нет связи с PyPI.",
        ));
    }
    let value = serde_json::from_str::<Value>(&text)
        .map_err(|_| AppError::new(502, "PyPI вернул неожиданный ответ."))?;
    let version = value
        .get("info")
        .and_then(|info| info.get("version"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mut wheel: Option<(String, String)> = None;
    if let Some(urls) = value.get("urls").and_then(Value::as_array) {
        for item in urls {
            let filename = item.get("filename").and_then(Value::as_str).unwrap_or_default();
            if !filename.ends_with(".whl") {
                continue;
            }
            let url = item.get("url").and_then(Value::as_str).unwrap_or_default();
            let digest = item
                .get("digests")
                .and_then(|digests| digests.get("sha256"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !url.is_empty() && !digest.is_empty() {
                wheel = Some((url.to_string(), digest.to_string()));
                break;
            }
        }
    }
    let Some((url, expected)) = wheel else {
        return Err(AppError::new(
            502,
            "Не найден пакет yt-dlp для обновления. Попробуйте позже.",
        ));
    };
    if !version.is_empty() && version == previous {
        return Err(AppError::bad_request("Установлена последняя версия yt-dlp."));
    }

    let bytes = crate::http::download_bytes(&url, MAX_COMPONENT_BYTES)
        .await
        .map_err(|err| AppError::new(502, format!("Не удалось скачать yt-dlp: {err}")))?;

    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    let actual = format!("{:x}", hasher.finalize());
    if !actual.eq_ignore_ascii_case(expected.trim()) {
        crate::logging::error("components", "контрольная сумма yt-dlp не совпала");
        return Err(AppError::bad_request(
            "Пакет yt-dlp повреждён (не совпала контрольная сумма). Обновление отменено.",
        ));
    }

    let updates = crate::config::updates_dir();
    crate::config::ensure_dir(&updates);
    let archive = updates.join("yt-dlp-update.whl");
    crate::store::write_bytes(&archive, &bytes)
        .map_err(|err| AppError::internal(format!("Не удалось сохранить yt-dlp: {err}")))?;

    let staging = updates.join("ytdlp-new");
    if staging.exists() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    crate::config::ensure_dir(&staging);
    extract_ytdlp_wheel(&archive, &staging)?;
    let new_package = staging.join("yt_dlp");
    if !new_package.join("__init__.py").is_file() {
        return Err(AppError::bad_request(
            "В пакете yt-dlp не оказалось нужных файлов. Обновление отменено.",
        ));
    }

    let package = python_root().join("yt_dlp");
    if package.is_dir() {
        let backup = crate::config::backups_dir().join(format!(
            "{YTDLP_BACKUP_PREFIX}{}",
            safe_part(&previous)
        ));
        if backup.exists() {
            let _ = std::fs::remove_dir_all(&backup);
        }
        crate::config::ensure_dir(&crate::config::backups_dir());
        copy_dir(&package, &backup).map_err(|err| {
            AppError::internal(format!("Не удалось создать резервную копию yt-dlp: {err}"))
        })?;
    }

    if package.exists() {
        let _ = std::fs::remove_dir_all(&package);
    }
    if let Err(err) = copy_dir(&new_package, &package) {
        let _ = rollback_ytdlp();
        return Err(AppError::internal(format!(
            "Не удалось установить yt-dlp: {err}. Выполнен автоматический откат."
        )));
    }
    let _ = std::fs::remove_dir_all(&staging);

    let Some(now) = ytdlp_version() else {
        let _ = rollback_ytdlp();
        return Err(AppError::internal(
            "После обновления yt-dlp не запускается. Выполнен автоматический откат.",
        ));
    };
    if now == previous {
        let _ = rollback_ytdlp();
        return Err(AppError::internal(
            "yt-dlp не обновился. Выполнен автоматический откат.",
        ));
    }
    crate::logging::info("components", &format!("yt-dlp обновлён: {previous} → {now}"));
    Ok(json!({ "ok": true, "previous": previous, "current": now }))
}

pub fn rollback_ytdlp() -> AppResult<Value> {
    ensure_idle()?;
    let Some(backup) = newest_backup(YTDLP_BACKUP_PREFIX) else {
        return Err(AppError::bad_request("Нет резервной копии yt-dlp."));
    };
    let target = python_root().join("yt_dlp");
    if target.exists() {
        let _ = std::fs::remove_dir_all(&target);
    }
    copy_dir(&backup, &target)
        .map_err(|err| AppError::internal(format!("Не удалось восстановить yt-dlp: {err}")))?;
    crate::logging::info("components", "yt-dlp восстановлен из резервной копии");
    Ok(json!({ "ok": true, "current": ytdlp_version() }))
}

pub async fn update_ffmpeg() -> AppResult<Value> {
    ensure_idle()?;
    let Some(asset) = latest_ffmpeg_asset().await else {
        return Err(AppError::new(
            502,
            "Не удалось получить список сборок FFmpeg с GitHub. Попробуйте позже.",
        ));
    };
    crate::logging::info(
        "components",
        &format!("скачивание FFmpeg {}", asset.version),
    );
    let client = crate::http::download_client();
    let response = client
        .get(&asset.url)
        .send()
        .await
        .map_err(|err| AppError::new(502, format!("Не удалось скачать FFmpeg: {err}")))?;
    if !response.status().is_success() {
        return Err(AppError::new(
            502,
            format!("Сервер FFmpeg ответил кодом {}.", response.status()),
        ));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|err| AppError::new(502, format!("Загрузка FFmpeg оборвалась: {err}")))?;
    if bytes.len() < 1024 * 1024 {
        return Err(AppError::bad_request("Архив FFmpeg выглядит повреждённым."));
    }
    if asset.size > 0 && bytes.len() as u64 != asset.size {
        return Err(AppError::bad_request(
            "Размер архива FFmpeg не совпал с ожидаемым. Обновление отменено.",
        ));
    }
    let Some(expected) = asset.sha256.clone() else {
        return Err(AppError::bad_request(
            "Для сборки FFmpeg нет контрольной суммы SHA-256. Обновление отменено.",
        ));
    };
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    let actual = format!("{:x}", hasher.finalize());
    if !actual.eq_ignore_ascii_case(expected.trim()) {
        crate::logging::error("components", "контрольная сумма FFmpeg не совпала");
        return Err(AppError::bad_request(
            "Архив FFmpeg повреждён (не совпала контрольная сумма). Обновление отменено.",
        ));
    }

    let updates = crate::config::updates_dir();
    crate::config::ensure_dir(&updates);
    let archive = updates.join("ffmpeg-update.zip");
    crate::store::write_bytes(&archive, &bytes)
        .map_err(|err| AppError::internal(format!("Не удалось сохранить FFmpeg: {err}")))?;

    let extracted = updates.join("ffmpeg-new");
    if extracted.exists() {
        let _ = std::fs::remove_dir_all(&extracted);
    }
    crate::config::ensure_dir(&extracted);
    extract_zip(&archive, &extracted)?;
    let root = find_dir_with(&extracted, "ffmpeg.exe").ok_or_else(|| {
        AppError::bad_request("В архиве FFmpeg не найден ffmpeg.exe.")
    })?;

    let target = crate::config::resources_dir().join("bin").join("ffmpeg");
    let backup = crate::config::backups_dir().join(format!(
        "{FFMPEG_BACKUP_PREFIX}{}",
        crate::util::now_ms()
    ));
    crate::config::ensure_dir(&crate::config::backups_dir());
    if target.exists() {
        std::fs::rename(&target, &backup).or_else(|_| {
            copy_dir(&target, &backup).and_then(|_| std::fs::remove_dir_all(&target))
        })
        .map_err(|err| AppError::internal(format!("Не удалось сохранить старый FFmpeg: {err}")))?;
    }
    if let Err(err) = copy_dir(&root, &target) {
        let _ = std::fs::remove_dir_all(&target);
        if backup.exists() {
            let _ = std::fs::rename(&backup, &target);
        }
        return Err(AppError::internal(format!(
            "Не удалось установить FFmpeg: {err}. Выполнен автоматический откат."
        )));
    }

    if crate::config::ffmpeg_exe().is_file() && ffmpeg_version().is_some() {
        let current = ffmpeg_version();
        crate::logging::info("components", &format!("FFmpeg обновлён: {:?}", current));
        let _ = std::fs::remove_dir_all(&extracted);
        Ok(json!({ "ok": true, "current": current }))
    } else {
        let _ = std::fs::remove_dir_all(&target);
        let _ = std::fs::rename(&backup, &target);
        Err(AppError::internal(
            "Новый FFmpeg не запускается. Выполнен автоматический откат.",
        ))
    }
}

pub fn rollback_ffmpeg() -> AppResult<Value> {
    ensure_idle()?;
    let Some(backup) = newest_backup(FFMPEG_BACKUP_PREFIX) else {
        return Err(AppError::bad_request("Нет резервной копии FFmpeg."));
    };
    let target = crate::config::resources_dir().join("bin").join("ffmpeg");
    if target.exists() {
        let _ = std::fs::remove_dir_all(&target);
    }
    std::fs::rename(&backup, &target)
        .or_else(|_| {
            copy_dir(&backup, &target).and_then(|_| std::fs::remove_dir_all(&backup))
        })
        .map_err(|err| AppError::internal(format!("Не удалось восстановить FFmpeg: {err}")))?;
    crate::logging::info("components", "FFmpeg восстановлен из резервной копии");
    Ok(json!({ "ok": true, "current": ffmpeg_version() }))
}

/* ------------------------------- helpers ------------------------------ */

fn ensure_idle() -> AppResult<()> {
    if crate::downloads::engine().is_busy() {
        return Err(AppError::new(
            409,
            "Нельзя обновлять компоненты во время загрузки. Дождитесь окончания.",
        ));
    }
    Ok(())
}

fn run(program: &Path, args: &[&str]) -> Option<String> {
    if !program.is_file() {
        return None;
    }
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(crate::config::resources_dir())
        .stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(HIDE_WINDOW);
    }
    let output = command.output().ok()?;
    let mut text = String::from_utf8_lossy(&output.stdout).to_string();
    if text.trim().is_empty() {
        text = String::from_utf8_lossy(&output.stderr).to_string();
    }
    if text.trim().is_empty() { None } else { Some(text) }
}

/// Каталог встроенного Python: в нём лежит пакет `yt_dlp` (см. `._pth`).
fn python_root() -> PathBuf {
    crate::config::resources_dir().join("vendor").join("python")
}

/// Распаковывает только пакет `yt_dlp/` из wheel-файла.
fn extract_ytdlp_wheel(archive: &Path, target: &Path) -> AppResult<()> {
    let file = std::fs::File::open(archive)
        .map_err(|err| AppError::internal(format!("Не удалось открыть пакет yt-dlp: {err}")))?;
    let mut zip = zip::ZipArchive::new(file)
        .map_err(|err| AppError::bad_request(format!("Пакет yt-dlp повреждён: {err}")))?;
    for index in 0..zip.len() {
        let mut entry = zip
            .by_index(index)
            .map_err(|err| AppError::bad_request(format!("Пакет yt-dlp повреждён: {err}")))?;
        let Some(relative) = entry.enclosed_name().map(|path| path.to_path_buf()) else {
            continue;
        };
        let text = relative.to_string_lossy().replace('\\', "/");
        if !text.starts_with("yt_dlp/") {
            continue;
        }
        let destination = target.join(&relative);
        if entry.is_dir() {
            crate::config::ensure_dir(&destination);
            continue;
        }
        if let Some(parent) = destination.parent() {
            crate::config::ensure_dir(parent);
        }
        let mut output = std::fs::File::create(&destination).map_err(|err| {
            AppError::internal(format!("Не удалось распаковать yt-dlp: {err}"))
        })?;
        std::io::copy(&mut entry, &mut output).map_err(|err| {
            AppError::internal(format!("Не удалось распаковать yt-dlp: {err}"))
        })?;
    }
    Ok(())
}

fn read_cache() -> Value {
    crate::store::read_json(&crate::config::components_path()).unwrap_or(Value::Null)
}

fn write_cache(value: &Value) {
    if let Err(err) = crate::store::write_json(&crate::config::components_path(), value) {
        crate::logging::error("components", &format!("не удалось сохранить components.json: {err}"));
    }
}

fn safe_part(value: &str) -> String {
    value
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() || ch == '.' || ch == '-' { ch } else { '_' })
        .take(40)
        .collect()
}

fn backups() -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(crate::config::backups_dir()) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect()
}

fn newest_backup(prefix: &str) -> Option<PathBuf> {
    backups()
        .into_iter()
        .filter(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().starts_with(prefix))
                .unwrap_or(false)
        })
        .max_by_key(|path| {
            std::fs::metadata(path)
                .and_then(|meta| meta.modified())
                .ok()
        })
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else if file_type.is_file() {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

fn find_dir_with(root: &Path, file: &str) -> Option<PathBuf> {
    if root.join("bin").join(file).is_file() {
        return Some(root.to_path_buf());
    }
    let entries = std::fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        if entry.path().is_dir() {
            if let Some(found) = find_dir_with(&entry.path(), file) {
                return Some(found);
            }
        }
    }
    None
}

fn extract_zip(archive: &Path, target: &Path) -> AppResult<()> {
    let file = std::fs::File::open(archive)
        .map_err(|err| AppError::internal(format!("Не удалось открыть архив: {err}")))?;
    let mut zip = zip::ZipArchive::new(file)
        .map_err(|err| AppError::bad_request(format!("Архив повреждён: {err}")))?;
    for index in 0..zip.len() {
        let mut entry = zip
            .by_index(index)
            .map_err(|err| AppError::bad_request(format!("Архив повреждён: {err}")))?;
        let Some(relative) = entry.enclosed_name().map(|path| path.to_path_buf()) else {
            continue;
        };
        let destination = target.join(relative);
        if entry.is_dir() {
            crate::config::ensure_dir(&destination);
            continue;
        }
        if let Some(parent) = destination.parent() {
            crate::config::ensure_dir(parent);
        }
        let mut output = std::fs::File::create(&destination)
            .map_err(|err| AppError::internal(format!("Не удалось распаковать архив: {err}")))?;
        std::io::copy(&mut entry, &mut output)
            .map_err(|err| AppError::internal(format!("Не удалось распаковать архив: {err}")))?;
    }
    Ok(())
}
