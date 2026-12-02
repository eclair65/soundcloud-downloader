//! Секреты приложения: OAuth-токен SoundCloud и cookie Spotify `sp_dc`.
//!
//! На Windows данные шифруются DPAPI (CryptProtectData) и лежат в
//! `data/secrets.dat`. В обычном `settings.json` секретов больше нет.

use serde_json::{json, Value};

use crate::error::{AppError, AppResult};
use crate::store;

const HEADER: &[u8; 4] = b"SCD1";

#[derive(Debug, Clone, Default)]
pub struct Secrets {
    pub oauth_token: Option<String>,
    pub spotify_dc: Option<String>,
}

pub fn path() -> std::path::PathBuf {
    crate::config::secrets_path()
}

pub fn load() -> Secrets {
    let file = path();
    let Ok(bytes) = std::fs::read(&file) else {
        return Secrets::default();
    };
    if bytes.len() <= HEADER.len() || &bytes[..HEADER.len()] != HEADER {
        crate::logging::error("secrets", "файл секретов повреждён, создаём новый");
        let _ = store::quarantine(&file);
        return Secrets::default();
    }
    let Some(plain) = unprotect(&bytes[HEADER.len()..]) else {
        crate::logging::error(
            "secrets",
            "не удалось расшифровать секреты (другой пользователь Windows или повреждение)",
        );
        return Secrets::default();
    };
    let Ok(value) = serde_json::from_slice::<Value>(&plain) else {
        crate::logging::error("secrets", "в секретах неожиданный формат");
        return Secrets::default();
    };
    Secrets {
        oauth_token: opt_string(value.get("oauthToken")),
        spotify_dc: opt_string(value.get("spotifyDc")),
    }
}

pub fn save(secrets: &Secrets) -> AppResult<()> {
    let value = json!({
        "oauthToken": secrets.oauth_token,
        "spotifyDc": secrets.spotify_dc,
    });
    let plain = serde_json::to_vec(&value)
        .map_err(|err| AppError::internal(format!("Не удалось подготовить секреты: {err}")))?;
    let Some(protected) = protect(&plain) else {
        crate::logging::error("secrets", "DPAPI недоступен: сохранить секреты нельзя");
        return Err(AppError::internal(
            "Не удалось зашифровать данные авторизации. Попробуйте ещё раз или перезапустите приложение.",
        ));
    };
    let mut bytes = Vec::with_capacity(HEADER.len() + protected.len());
    bytes.extend_from_slice(HEADER);
    bytes.extend_from_slice(&protected);
    store::write_bytes(&path(), &bytes).map_err(|err| {
        AppError::internal(format!("Не удалось сохранить данные авторизации: {err}"))
    })?;
    Ok(())
}

pub fn set_oauth(value: Option<&str>) -> AppResult<()> {
    let mut secrets = load();
    secrets.oauth_token = value.map(str::to_string);
    save(&secrets)
}

pub fn set_spotify(value: Option<&str>) -> AppResult<()> {
    let mut secrets = load();
    secrets.spotify_dc = value.map(str::to_string);
    save(&secrets)
}

pub fn clear() {
    let _ = std::fs::remove_file(path());
}

fn opt_string(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

#[cfg(windows)]
fn protect(data: &[u8]) -> Option<Vec<u8>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN,
    };

    unsafe {
        let mut input = CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr() as *mut u8,
        };
        let mut output: CRYPT_INTEGER_BLOB = std::mem::zeroed();
        let ok = CryptProtectData(
            &input,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        );
        if ok == 0 || output.pbData.is_null() {
            return None;
        }
        let result = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData as *mut core::ffi::c_void);
        Some(result)
    }
}

#[cfg(windows)]
fn unprotect(data: &[u8]) -> Option<Vec<u8>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN,
    };

    unsafe {
        let mut input = CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr() as *mut u8,
        };
        let mut output: CRYPT_INTEGER_BLOB = std::mem::zeroed();
        let ok = CryptUnprotectData(
            &input,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        );
        if ok == 0 || output.pbData.is_null() {
            return None;
        }
        let result = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData as *mut core::ffi::c_void);
        Some(result)
    }
}

#[cfg(not(windows))]
fn protect(_data: &[u8]) -> Option<Vec<u8>> {
    None
}

#[cfg(not(windows))]
fn unprotect(_data: &[u8]) -> Option<Vec<u8>> {
    None
}
