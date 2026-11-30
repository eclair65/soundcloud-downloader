//! Небольшие запросы к реестру Windows: пути к браузерам и системный прокси.
//!
//! Нужны, чтобы находить браузеры, установленные не в `Program Files`
//! (например, Firefox из Microsoft Store), и чтобы запросы к Spotify шли
//! через тот же прокси, что и в браузере.

#[cfg(windows)]
mod win {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::path::PathBuf;

    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD,
        RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
    };

    fn wide(text: &str) -> Vec<u16> {
        OsStr::new(text).encode_wide().chain(Some(0)).collect()
    }

    fn read(hive: HKEY, subkey: &str, name: Option<&str>, flags: u32) -> Option<Vec<u8>> {
        let subkey = wide(subkey);
        let name = name.map(wide);
        let name_ptr = name.as_ref().map_or(std::ptr::null(), |value| value.as_ptr());

        let mut buffer = vec![0u8; 4096];
        let mut size = buffer.len() as u32;
        let status = unsafe {
            RegGetValueW(
                hive,
                subkey.as_ptr(),
                name_ptr,
                flags,
                std::ptr::null_mut(),
                buffer.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if status != ERROR_SUCCESS || size == 0 {
            return None;
        }
        buffer.truncate(size as usize);
        Some(buffer)
    }

    fn string(hive: HKEY, subkey: &str, name: Option<&str>) -> Option<String> {
        let raw = read(hive, subkey, name, RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ)?;
        let wide: Vec<u16> = raw
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .take_while(|value| *value != 0)
            .collect();
        let text = String::from_utf16_lossy(&wide);
        let text = text.trim().to_string();
        if text.is_empty() {
            None
        } else {
            Some(text)
        }
    }

    fn dword(hive: HKEY, subkey: &str, name: &str) -> Option<u32> {
        let raw = read(hive, subkey, Some(name), RRF_RT_REG_DWORD)?;
        let bytes: [u8; 4] = raw.get(..4)?.try_into().ok()?;
        Some(u32::from_le_bytes(bytes))
    }

    /// Путь к exe из раздела `App Paths` — там регистрируются в том числе
    /// приложения из Microsoft Store (Firefox) и установленные для пользователя.
    pub fn app_path(exe: &str) -> Option<PathBuf> {
        let base = format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{exe}");
        let wow = format!(
            r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\App Paths\{exe}"
        );

        for (hive, subkey) in [
            (HKEY_CURRENT_USER, base.as_str()),
            (HKEY_LOCAL_MACHINE, base.as_str()),
            (HKEY_LOCAL_MACHINE, wow.as_str()),
        ] {
            let Some(value) = string(hive, subkey, None) else {
                continue;
            };
            // Иногда значение записано в кавычках вместе с аргументами.
            let cleaned = value.trim().trim_matches('"').trim();
            let path = PathBuf::from(cleaned);
            if path.is_file() {
                return Some(path);
            }
        }
        None
    }

    /// Системный HTTP-прокси из настроек WinINET (им пользуется и Firefox
    /// в режиме «использовать системные настройки прокси»).
    pub fn system_proxy() -> Option<String> {
        const INTERNET_SETTINGS: &str =
            r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";

        if dword(HKEY_CURRENT_USER, INTERNET_SETTINGS, "ProxyEnable")? == 0 {
            return None;
        }
        let server = string(HKEY_CURRENT_USER, INTERNET_SETTINGS, Some("ProxyServer"))?;

        // Формат: "host:port" либо "http=host:port;https=host:port;socks=host:port".
        let mut plain = None;
        let mut http = None;
        let mut https = None;
        for part in server.split(';') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            match part.split_once('=') {
                Some((scheme, address)) => match scheme.trim().to_ascii_lowercase().as_str() {
                    "http" => http = Some(address.trim().to_string()),
                    "https" => https = Some(address.trim().to_string()),
                    _ => {}
                },
                None => plain = Some(part.to_string()),
            }
        }

        let address = https.or(http).or(plain)?;
        if address.is_empty() {
            return None;
        }
        if address.contains("://") {
            Some(address)
        } else {
            Some(format!("http://{address}"))
        }
    }
}

#[cfg(windows)]
pub use win::{app_path, system_proxy};

#[cfg(not(windows))]
pub fn app_path(_exe: &str) -> Option<std::path::PathBuf> {
    None
}

#[cfg(not(windows))]
pub fn system_proxy() -> Option<String> {
    None
}
