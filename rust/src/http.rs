//! Общий HTTP-клиент приложения: один пул соединений на весь процесс.

use std::sync::Arc;

use once_cell::sync::OnceCell;

pub const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
     (KHTML, like Gecko) Chrome/139.0.0.0 Safari/537.36";

pub const ACCEPT_LANGUAGE: &str = "ru-RU,ru;q=0.9,en-US;q=0.8,en;q=0.7";

static CLIENT: OnceCell<Arc<reqwest::Client>> = OnceCell::new();
static DOWNLOAD_CLIENT: OnceCell<Arc<reqwest::Client>> = OnceCell::new();

fn build_client(timeout: std::time::Duration) -> Arc<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(timeout)
        .connect_timeout(std::time::Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::limited(10));

    // Если в Windows включён системный прокси (VPN-клиенты часто
    // настраивают именно его), используем тот же прокси, что и браузер.
    if let Some(proxy) = crate::winenv::system_proxy() {
        if let Ok(proxy) = reqwest::Proxy::all(&proxy) {
            builder = builder.proxy(proxy);
        }
    }

    Arc::new(
        builder
            .build()
            .expect("не удалось создать HTTP-клиент"),
    )
}

/// Клиент создаётся один раз: переиспользование пула соединений заметно
/// ускоряет поиск и обложки по сравнению с `fetch()` на каждый запрос.
pub fn http() -> Arc<reqwest::Client> {
    CLIENT
        .get_or_init(|| build_client(std::time::Duration::from_secs(45)))
        .clone()
}

/// Отдельный клиент для больших файлов (обновления приложения и компонентов).
/// Общий 45-секундный лимит обрывал скачивание 100–150 МБ на медленной сети.
pub fn download_client() -> Arc<reqwest::Client> {
    DOWNLOAD_CLIENT
        .get_or_init(|| build_client(std::time::Duration::from_secs(30 * 60)))
        .clone()
}

/// Скачивает файл целиком с ограничением размера.
pub async fn download_bytes(url: &str, max: u64) -> Result<Vec<u8>, String> {
    let response = download_client()
        .get(url)
        .header(reqwest::header::ACCEPT_LANGUAGE, ACCEPT_LANGUAGE)
        .send()
        .await
        .map_err(|err| err.to_string())?;
    if !response.status().is_success() {
        return Err(format!("сервер ответил кодом {}", response.status()));
    }
    if let Some(length) = response.content_length() {
        if length > max {
            return Err("файл слишком большой".to_string());
        }
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|err| err.to_string())?;
    if bytes.len() as u64 > max {
        return Err("файл слишком большой".to_string());
    }
    Ok(bytes.to_vec())
}

/// Быстрый GET строкой с ретраями (аналог `httpJson` из platforms.js).
pub async fn get_text(url: &str, headers: &[(&str, &str)], retries: u32) -> Option<(u16, String)> {
    let client = http();
    for attempt in 0..=retries {
        let mut request = client
            .get(url)
            .header(reqwest::header::ACCEPT_LANGUAGE, ACCEPT_LANGUAGE);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        match request.send().await {
            Ok(response) => {
                let status = response.status().as_u16();
                let text = response.text().await.unwrap_or_default();
                return Some((status, text));
            }
            Err(_) if attempt < retries => {
                tokio::time::sleep(std::time::Duration::from_millis(400 * (attempt as u64 + 1))).await;
            }
            Err(_) => return None,
        }
    }
    None
}
