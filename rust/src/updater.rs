//! Проверка и установка обновлений приложения с GitHub Releases.
//!
//! Проверка никогда не ломает запуск: при отсутствии сети возвращается
//! понятное сообщение, приложение продолжает работать. Установка выполняется
//! только после проверки SHA-256 и никогда во время активных загрузок.

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use once_cell::sync::Lazy;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::error::{AppError, AppResult};

const REPO: &str = "eclair65/soundcloud-downloader";
const MAX_UPDATE_BYTES: u64 = 350 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct UpdateInfo {
    pub tag: String,
    pub version: String,
    pub notes: String,
    pub published: String,
    pub asset_name: String,
    pub asset_url: String,
    pub size: u64,
    pub sha256: Option<String>,
    pub page_url: String,
}

static LAST_CHECK: Lazy<Mutex<Option<UpdateInfo>>> = Lazy::new(|| Mutex::new(None));
static READY: Lazy<Mutex<Option<PathBuf>>> = Lazy::new(|| Mutex::new(None));

pub async fn check() -> Value {
    let current = crate::config::app_version().to_string();
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let Some((status, text)) = crate::http::get_text(
        &url,
        &[
            ("Accept", "application/vnd.github+json"),
            ("X-GitHub-Api-Version", "2022-11-28"),
        ],
        1,
    )
    .await
    else {
        crate::logging::warn("update", "GitHub недоступен при проверке обновления");
        return json!({
            "ok": false,
            "current": current,
            "error": "Не удалось проверить обновление: нет связи с GitHub. Приложение продолжает работать.",
        });
    };
    if status != 200 {
        crate::logging::warn("update", &format!("GitHub ответил {status}"));
        return json!({
            "ok": false,
            "current": current,
            "error": "GitHub временно недоступен. Попробуйте позже.",
        });
    }
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return json!({
            "ok": false,
            "current": current,
            "error": "Не удалось разобрать ответ GitHub.",
        });
    };

    let tag = value
        .get("tag_name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let version = tag.trim_start_matches(['v', 'V']).to_string();
    let available = is_newer(&version, &current);
    let notes = value
        .get("body")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let published = value
        .get("published_at")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let page_url = value
        .get("html_url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    let mut chosen: Option<UpdateInfo> = None;
    if let Some(assets) = value.get("assets").and_then(Value::as_array) {
        for asset in assets {
            let name = asset.get("name").and_then(Value::as_str).unwrap_or_default();
            let lower = name.to_ascii_lowercase();
            if !lower.ends_with(".zip") || !lower.contains("windows") {
                continue;
            }
            let asset_url = asset
                .get("browser_download_url")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let size = asset.get("size").and_then(Value::as_u64).unwrap_or(0);
            let digest = asset
                .get("digest")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim_start_matches("sha256:")
                .to_string();
            chosen = Some(UpdateInfo {
                tag: tag.clone(),
                version: version.clone(),
                notes: notes.clone(),
                published: published.clone(),
                asset_name: name.to_string(),
                asset_url,
                size,
                sha256: if digest.is_empty() { None } else { Some(digest) },
                page_url: page_url.clone(),
            });
            break;
        }
    }

    if available && chosen.is_none() {
        return json!({
            "ok": true,
            "current": current,
            "latest": version,
            "available": true,
            "notes": notes,
            "error": "Для новой версии не найден Windows-архив. Откройте страницу релиза.",
            "pageUrl": page_url,
        });
    }

    if let Some(info) = chosen.clone() {
        if let Ok(mut last) = LAST_CHECK.lock() {
            *last = Some(info.clone());
        }
    }

    crate::logging::info(
        "update",
        &format!("проверка обновления: установлено {current}, на GitHub {version}"),
    );

    let asset = chosen.as_ref().map(|info| {
        json!({
            "name": info.asset_name,
            "url": info.asset_url,
            "size": info.size,
            "sha256": info.sha256,
        })
    });

    json!({
        "ok": true,
        "current": current,
        "latest": version,
        "available": available,
        "notes": notes,
        "published": published,
        "pageUrl": page_url,
        "asset": asset,
    })
}

/// Скачивает архив обновления, проверяет SHA-256 и распаковывает во временную папку.
pub async fn download() -> AppResult<Value> {
    let info = {
        let last = LAST_CHECK.lock().map_err(|_| AppError::internal("Обновление недоступно"))?;
        last.clone()
    };
    let Some(info) = info else {
        return Err(AppError::bad_request(
            "Сначала проверьте обновление: данные о новой версии не найдены.",
        ));
    };

    let parsed = reqwest::Url::parse(&info.asset_url)
        .map_err(|_| AppError::bad_request("Некорректная ссылка на обновление."))?;
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    let trusted = host == "github.com"
        || host.ends_with(".github.com")
        || host.ends_with(".githubusercontent.com");
    if parsed.scheme() != "https" || !trusted {
        return Err(AppError::bad_request(
            "Ссылка на обновление ведёт не на GitHub. Загрузка отменена.",
        ));
    }

    crate::logging::info("update", &format!("скачиваем {}", info.asset_name));
    let client = crate::http::download_client();
    let response = client
        .get(parsed)
        .header(reqwest::header::ACCEPT, "application/octet-stream")
        .send()
        .await
        .map_err(|err| {
            crate::logging::error("update", &format!("ошибка сети при скачивании: {err}"));
            AppError::new(
                502,
                "Не удалось скачать обновление. Проверьте интернет и попробуйте ещё раз.",
            )
        })?;
    if !response.status().is_success() {
        return Err(AppError::new(
            502,
            format!("GitHub не отдал файл обновления (код {}).", response.status()),
        ));
    }
    let bytes = response.bytes().await.map_err(|err| {
        crate::logging::error("update", &format!("обновление оборвалось: {err}"));
        AppError::new(502, "Загрузка обновления оборвалась. Попробуйте ещё раз.")
    })?;
    if bytes.len() as u64 > MAX_UPDATE_BYTES {
        return Err(AppError::bad_request("Файл обновления слишком большой."));
    }
    if info.size > 0 && bytes.len() as u64 != info.size {
        return Err(AppError::bad_request(
            "Размер скачанного файла не совпал с ожидаемым. Обновление отменено.",
        ));
    }

    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    let actual = format!("{:x}", hasher.finalize());
    let expected = match info.sha256.clone() {
        Some(value) => Some(value),
        None => fetch_checksum(&info.asset_url).await,
    };
    let Some(expected) = expected else {
        return Err(AppError::bad_request(
            "Для обновления нет контрольной суммы SHA-256. Установка отменена из соображений безопасности.",
        ));
    };
    if !actual.eq_ignore_ascii_case(expected.trim()) {
        crate::logging::error("update", "контрольная сумма обновления не совпала");
        return Err(AppError::bad_request(
            "Файл обновления повреждён (не совпала контрольная сумма). Установка отменена.",
        ));
    }

    let updates = crate::config::updates_dir();
    crate::config::ensure_dir(&updates);
    let archive = updates.join(safe_asset_name(&info.asset_name));
    crate::store::write_bytes(&archive, &bytes)
        .map_err(|err| AppError::internal(format!("Не удалось сохранить обновление: {err}")))?;

    let staging = updates.join(format!("staging-{}", safe_version(&info.version)));
    if staging.exists() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    crate::config::ensure_dir(&staging);
    extract_zip(&archive, &staging)?;
    let root = single_root(&staging);
    write_installer(&root, &staging)?;

    if let Ok(mut ready) = READY.lock() {
        *ready = Some(staging.clone());
    }
    crate::logging::info(
        "update",
        &format!("обновление {} скачано и проверено", info.version),
    );
    Ok(json!({
        "ok": true,
        "version": info.version,
        "staging": crate::util::path_string(&staging),
        "note": "Обновление скачано и проверено. Перезапустите приложение, чтобы установить его.",
    }))
}

/// Запускает установщик и завершает приложение. Вызывать только когда очередь пуста.
pub fn install() -> AppResult<Value> {
    if crate::downloads::engine().is_busy() {
        return Err(AppError::new(
            409,
            "Нельзя обновляться во время загрузки. Дождитесь окончания или очистите очередь.",
        ));
    }
    let staging = READY
        .lock()
        .ok()
        .and_then(|value| value.clone())
        .ok_or_else(|| {
            AppError::bad_request("Обновление ещё не скачано. Сначала скачайте его.")
        })?;
    let script = crate::config::updates_dir().join("apply-update.bat");
    if !script.is_file() {
        return Err(AppError::internal(
            "Не найден сценарий установки обновления. Скачайте обновление заново.",
        ));
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut command = std::process::Command::new("cmd.exe");
        command
            .arg("/C")
            .arg(&script)
            .current_dir(crate::config::updates_dir())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(0x0000_0008 | 0x0000_0200); // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
        command
            .spawn()
            .map_err(|err| AppError::internal(format!("Не удалось запустить установку: {err}")))?;
    }
    #[cfg(not(windows))]
    {
        let _ = staging;
        return Err(AppError::bad_request("Обновление поддерживается только на Windows."));
    }

    crate::logging::info("update", "запущена установка обновления, приложение перезапустится");
    crate::downloads::engine().save_now();
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_millis(700));
        std::process::exit(0);
    });
    Ok(json!({ "ok": true, "restarting": true }))
}

async fn fetch_checksum(asset_url: &str) -> Option<String> {
    let url = format!("{asset_url}.sha256");
    let (status, text) = crate::http::get_text(&url, &[], 1).await?;
    if status != 200 {
        return None;
    }
    text.split_whitespace()
        .next()
        .filter(|value| value.len() == 64)
        .map(str::to_string)
}

fn is_newer(latest: &str, current: &str) -> bool {
    fn parts(value: &str) -> Vec<u64> {
        value
            .trim_start_matches(['v', 'V'])
            .split('.')
            .map(|part| {
                part.split(['-', '+'])
                    .next()
                    .unwrap_or("0")
                    .parse::<u64>()
                    .unwrap_or(0)
            })
            .collect()
    }
    let a = parts(latest);
    let b = parts(current);
    for index in 0..a.len().max(b.len()) {
        let left = a.get(index).copied().unwrap_or(0);
        let right = b.get(index).copied().unwrap_or(0);
        if left != right {
            return left > right;
        }
    }
    false
}

fn safe_asset_name(name: &str) -> String {
    let cleaned = crate::util::safe_name(name, 120);
    if cleaned.to_ascii_lowercase().ends_with(".zip") {
        cleaned
    } else {
        format!("{cleaned}.zip")
    }
}

fn safe_version(version: &str) -> String {
    version
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() || ch == '.' || ch == '-' { ch } else { '_' })
        .collect()
}

fn extract_zip(archive: &Path, target: &Path) -> AppResult<()> {
    let file = File::open(archive)
        .map_err(|err| AppError::internal(format!("Не удалось открыть архив обновления: {err}")))?;
    let mut zip = zip::ZipArchive::new(file)
        .map_err(|err| AppError::bad_request(format!("Архив обновления повреждён: {err}")))?;
    for index in 0..zip.len() {
        let mut entry = zip
            .by_index(index)
            .map_err(|err| AppError::bad_request(format!("Архив обновления повреждён: {err}")))?;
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
        let mut output = File::create(&destination).map_err(|err| {
            AppError::internal(format!("Не удалось распаковать обновление: {err}"))
        })?;
        std::io::copy(&mut entry, &mut output).map_err(|err| {
            AppError::internal(format!("Не удалось распаковать обновление: {err}"))
        })?;
    }
    Ok(())
}

/// Если архив содержит одну папку верхнего уровня — обновляем из неё.
fn single_root(staging: &Path) -> PathBuf {
    let Ok(entries) = std::fs::read_dir(staging) else {
        return staging.to_path_buf();
    };
    let items: Vec<_> = entries.flatten().collect();
    if items.len() == 1 && items[0].path().is_dir() {
        items[0].path()
    } else {
        staging.to_path_buf()
    }
}

fn write_installer(source: &Path, staging: &Path) -> AppResult<()> {
    let script = crate::config::updates_dir().join("apply-update.bat");
    let base = crate::config::base_dir();
    let exe = base.join("SoundCloud Downloader.exe");
    let log = crate::config::updates_dir().join("update.log");
    let content = format!(
        "@echo off\r\n\
         chcp 65001 >nul\r\n\
         ping 127.0.0.1 -n 4 >nul\r\n\
         robocopy \"{source}\" \"{base}\" /E /R:2 /W:1 /NFL /NDL /NJH /NJS /XD data downloads >>\"{log}\" 2>&1\r\n\
         start \"\" \"{exe}\"\r\n\
         del \"%~f0\"\r\n",
        source = source.display(),
        base = base.display(),
        exe = exe.display(),
        log = log.display(),
    );
    let mut file = File::create(&script)
        .map_err(|err| AppError::internal(format!("Не удалось создать установщик: {err}")))?;
    file.write_all(content.as_bytes())
        .map_err(|err| AppError::internal(format!("Не удалось записать установщик: {err}")))?;
    Ok(())
}

/// Резервное копирование старых `.log` не нужно: robocopy не удаляет лишнее.
#[allow(dead_code)]
fn touch(path: &Path) {
    let _ = std::fs::OpenOptions::new().create(true).append(true).open(path);
}
