//! Один экземпляр приложения на одну папку.
//!
//! Два процесса не должны одновременно писать `queue.json`, `history.json`
//! и `settings.json`. Имя mutex зависит от папки приложения, поэтому разные
//! портативные копии могут работать независимо.

#[cfg(windows)]
pub fn acquire() -> bool {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;

    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in crate::config::base_dir().to_string_lossy().as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let name = format!("Local\\SoundCloudDownloader-{hash:016x}");
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();

    unsafe {
        let handle = CreateMutexW(std::ptr::null(), 0, wide.as_ptr());
        if handle.is_null() {
            // Не блокируем запуск, если Windows не дала создать mutex.
            return true;
        }
        GetLastError() != ERROR_ALREADY_EXISTS
    }
}

#[cfg(not(windows))]
pub fn acquire() -> bool {
    true
}

/// Сообщает пользователю, что приложение уже открыто.
#[cfg(windows)]
pub fn already_running_message() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONINFORMATION, MB_OK};

    let title: Vec<u16> = "SoundCloud Downloader\0".encode_utf16().collect();
    let text: Vec<u16> =
        "Приложение уже запущено. Закройте его окно или завершите процесс в диспетчере задач.\0"
            .encode_utf16()
            .collect();
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONINFORMATION,
        );
    }
}

#[cfg(not(windows))]
pub fn already_running_message() {}
