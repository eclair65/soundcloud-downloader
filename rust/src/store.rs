//! Надёжная запись небольших JSON-файлов.
//!
//! Файлы настроек, истории и очереди нельзя терять при внезапном закрытии
//! приложения. Поэтому запись идёт во временный файл рядом с целевым, затем
//! переименовывается, а предыдущая версия сохраняется как `.bak`.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde_json::Value;

fn backup_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|value| value.to_string_lossy().to_string())
        .unwrap_or_else(|| "data".to_string());
    path.with_file_name(format!("{name}.bak"))
}

/// Атомарная запись байтов: temp → rename, старая версия → `.bak`.
pub fn write_bytes(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let name = path
        .file_name()
        .map(|value| value.to_string_lossy().to_string())
        .unwrap_or_else(|| "data".to_string());
    let tmp = path.with_file_name(format!(".{name}.tmp-{}", std::process::id()));

    {
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }

    if path.exists() {
        let _ = std::fs::copy(path, backup_path(path));
    }

    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(err) => {
            let _ = std::fs::remove_file(&tmp);
            Err(err)
        }
    }
}

pub fn write_json(path: &Path, value: &Value) -> std::io::Result<()> {
    let text = serde_json::to_vec_pretty(value)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    write_bytes(path, &text)
}

/// Читает JSON; если основной файл повреждён, пробует `.bak`.
pub fn read_json(path: &Path) -> Option<Value> {
    for candidate in [path.to_path_buf(), backup_path(path)] {
        let mut text = String::new();
        let Ok(mut file) = File::open(&candidate) else {
            continue;
        };
        if file.read_to_string(&mut text).is_err() {
            continue;
        }
        if let Ok(value) = serde_json::from_str::<Value>(&text) {
            return Some(value);
        }
    }
    None
}

/// Убирает повреждённый файл в сторону, чтобы он не мешал следующему запуску.
pub fn quarantine(path: &Path) -> Option<PathBuf> {
    if !path.exists() {
        return None;
    }
    let name = path
        .file_name()
        .map(|value| value.to_string_lossy().to_string())
        .unwrap_or_else(|| "data".to_string());
    let stamp = crate::util::now_ms();
    let target = path.with_file_name(format!("{name}.corrupt-{stamp}"));
    std::fs::rename(path, &target).ok()?;
    Some(target)
}
