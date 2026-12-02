// В релизе окно консоли не нужно.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod auth;
mod components;
mod config;
mod downloads;
mod error;
mod events;
mod http;
mod logging;
mod platforms;
mod sc;
mod secrets;
mod server;
mod shell;
mod single;
mod spotify;
mod store;
mod updater;
mod util;
mod winenv;

use std::path::{Path, PathBuf};
use std::time::Duration;

use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};

/// Пишет строку в `data\launcher.log`: по нему видно, на каком порту поднялся сервер.
/// Если папку данных нельзя записать (например, ограниченные права), пишем во временную.
fn log_startup(line: &str) {
    let stamp = util::now_ms();
    let entry = format!("[{stamp}] {line}\n");
    use std::io::Write;
    let mut targets = vec![config::data_dir().join("launcher.log")];
    if let Ok(tmp) = std::env::var("TEMP") {
        targets.push(PathBuf::from(tmp).join("scd-launcher.log"));
    }
    for path in targets {
        if let Some(parent) = path.parent() {
            config::ensure_dir(parent);
        }
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            let _ = file.write_all(entry.as_bytes());
            return;
        }
    }
}

/// Проверяет, что в папку действительно можно писать (создать и удалить файл).
fn dir_writable(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(".scd-write-probe");
    match std::fs::write(&probe, b"ok") {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Куда WebView2 может положить профиль. Сначала рядом с приложением (портативно),
/// затем LocalAppData и TEMP — на случай, если папка проекта только для чтения.
fn webview_candidates() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(custom) = std::env::var("SCD_WEBVIEW_DIR") {
        dirs.push(PathBuf::from(custom));
    }
    dirs.push(config::data_dir().join("webview2"));
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        dirs.push(PathBuf::from(local).join("SoundCloud Downloader").join("webview2"));
    }
    if let Ok(tmp) = std::env::var("TEMP") {
        dirs.push(PathBuf::from(tmp).join("scd-webview2"));
    }
    dirs
}


fn main() {
    if !single::acquire() {
        single::already_running_message();
        return;
    }
    crate::logging::info(
        "app",
        &format!(
            "запуск SoundCloud Downloader {} ({})",
            config::app_version(),
            config::base_dir().display()
        ),
    );

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(4)
        .build()
        .expect("не удалось создать runtime");
    let preferred_port = config::settings().port;
    let port = runtime
        .block_on(async { server::serve(preferred_port).await })
        .unwrap_or(0);
    if port == 0 {
        eprintln!("Не удалось запустить локальный сервер.");
        return;
    }

    // Движок загрузок создаём внутри runtime: его фоновые задачи живут на нём.
    runtime.block_on(async {
        let _ = downloads::engine();
    });

    // Держим runtime до конца работы приложения: на нём живут сервер и загрузки.
    let _runtime = runtime;

    log_startup(&format!(
        "=== старт, база: {}, порт: {port}",
        config::base_dir().display()
    ));

    let url = format!("http://127.0.0.1:{port}/");

    // Режим без окна: удобно для проверки API и для запуска в средах,
    // где WebView2 недоступен (например, в ограниченной песочнице).
    if std::env::var("SCD_HEADLESS").ok().as_deref() == Some("1") {
        eprintln!("[scd] headless: http://127.0.0.1:{port}/");
        let _ = downloads::engine();
        std::thread::park();
        return;
    }

    tauri::Builder::default()
        .setup(move |app| {
            // Профиль WebView2 держим рядом с приложением (как в прежней версии),
            // а не в AppData: приложение остаётся переносимым. Если папка проекта
            // недоступна на запись, откатываемся на LocalAppData/TEMP.
            let mut last_error = String::from("нет доступной папки для профиля WebView2");
            for profile in webview_candidates() {
                if !dir_writable(&profile) {
                    last_error = format!("папка недоступна на запись: {}", profile.display());
                    log_startup(&format!("пропускаю профиль WebView2: {last_error}"));
                    continue;
                }
                let window = WebviewWindowBuilder::new(
                    app,
                    "main",
                    WebviewUrl::External(url.parse().expect("неверный адрес")),
                )
                .title("SoundCloud Downloader")
                .inner_size(1180.0, 820.0)
                .min_inner_size(900.0, 620.0)
                .center()
                .resizable(true)
                .data_directory(profile.clone())
                .build();
                match window {
                    Ok(window) => {
                        let _ = window.show();
                        log_startup(&format!("окно открыто, профиль WebView2: {}", profile.display()));
                        return Ok(());
                    }
                    Err(err) => {
                        last_error = err.to_string();
                        log_startup(&format!(
                            "не удалось открыть окно с профилем {}: {err}",
                            profile.display()
                        ));
                    }
                }
            }
            log_startup(&format!("окно не открылось: {last_error}"));
            Err(std::io::Error::new(std::io::ErrorKind::Other, last_error).into())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { .. } = event {
                downloads::engine().shutdown();
                window.app_handle().exit(0);
            }
        })
        .build(tauri::generate_context!())
        .expect("не удалось создать окно приложения")
        .run(|_app, event| {
            if let tauri::RunEvent::Exit = event {
                downloads::engine().shutdown();
                std::thread::sleep(Duration::from_millis(120));
            }
        });
}
