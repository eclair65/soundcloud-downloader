//! Всё, что связано с проводником Windows: открыть папку, выделить файл,
//! выбрать папку. Сделано на Win32 напрямую — без запуска explorer.exe «наугад».

use std::path::{Path, PathBuf};

#[cfg(windows)]
mod win {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED,
    };
    use windows_sys::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows_sys::Win32::UI::Shell::{
        ILFree, SHOpenFolderAndSelectItems, SHParseDisplayName, ShellExecuteW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextLengthW, GetWindowTextW, IsWindowVisible, SetForegroundWindow,
        ShowWindow, SW_RESTORE, SW_SHOWNORMAL,
    };

    pub fn wide(text: &OsStr) -> Vec<u16> {
        text.encode_wide().chain(std::iter::once(0)).collect()
    }

    /// Открывает папку в проводнике и поднимает окно наверх.
    pub fn open_folder(dir: &Path) -> Result<(), String> {
        let _com = ComScope::new();
        let operation = wide(OsStr::new("open"));
        let target = wide(dir.as_os_str());
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                operation.as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        let code = result as isize;
        if code <= 32 {
            // ShellExecuteW почему-то не сработал — пробуем «в лоб».
            return spawn_explorer(dir);
        }
        activate_window(&folder_title(dir));
        Ok(())
    }

    /// Открывает папку файла и выделяет сам файл (стандартное поведение меню «Показать в проводнике»).
    pub fn reveal_file(file: &Path) -> Result<(), String> {
        let _com = ComScope::new();
        let Some(dir) = file.parent() else {
            return Err("У файла нет папки".to_string());
        };
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        let name = wide(file.as_os_str());
        let mut attributes: u32 = 0;
        let parsed = unsafe {
            SHParseDisplayName(
                name.as_ptr(),
                std::ptr::null_mut(),
                &mut pidl,
                0,
                &mut attributes,
            )
        };
        if parsed < 0 || pidl.is_null() {
            return open_folder(dir);
        }
        let opened = unsafe { SHOpenFolderAndSelectItems(pidl, 0, std::ptr::null(), 0) };
        unsafe { ILFree(pidl as *const _) };
        if opened < 0 {
            return open_folder(dir);
        }
        activate_window(&folder_title(dir));
        Ok(())
    }

    fn spawn_explorer(dir: &Path) -> Result<(), String> {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("explorer.exe")
            .arg(dir)
            .creation_flags(0x0800_0000)
            .spawn()
            .map(|_| ())
            .map_err(|err| format!("Не удалось открыть проводник: {err}"))
    }

    fn folder_title(dir: &Path) -> String {
        dir.file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| dir.to_string_lossy().to_string())
    }

    /// Ищет окно проводника с нужным заголовком и выводит его вперёд.
    fn activate_window(title: &str) {
        if title.is_empty() {
            return;
        }
        let needle = title.to_lowercase();
        let mut found: HWND = std::ptr::null_mut();
        let mut context = ActivateContext {
            needle: needle.as_str(),
            found: &mut found,
        };
        unsafe {
            EnumWindows(
                Some(activate_callback),
                &mut context as *mut ActivateContext as LPARAM,
            );
        }
        if !found.is_null() {
            unsafe {
                ShowWindow(found, SW_RESTORE);
                SetForegroundWindow(found);
            }
        }
    }

    struct ActivateContext<'a> {
        needle: &'a str,
        found: &'a mut HWND,
    }

    unsafe extern "system" fn activate_callback(hwnd: HWND, lparam: LPARAM) -> windows_sys::Win32::Foundation::BOOL {
        let context = &mut *(lparam as *mut ActivateContext);
        if IsWindowVisible(hwnd) == 0 {
            return 1;
        }
        let length = GetWindowTextLengthW(hwnd);
        if length <= 0 {
            return 1;
        }
        let mut buffer = vec![0u16; length as usize + 1];
        let written = GetWindowTextW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32);
        if written <= 0 {
            return 1;
        }
        let text = String::from_utf16_lossy(&buffer[..written as usize]).to_lowercase();
        let exact = text == context.needle || text == format!("{} - проводник", context.needle);
        if exact {
            *context.found = hwnd;
            return 0;
        }
        1
    }

    struct ComScope {
        initialized: bool,
    }

    impl ComScope {
        fn new() -> Self {
            let hr = unsafe { CoInitializeEx(std::ptr::null_mut(), COINIT_APARTMENTTHREADED as u32) };
            Self { initialized: hr >= 0 }
        }
    }

    impl Drop for ComScope {
        fn drop(&mut self) {
            if self.initialized {
                unsafe { CoUninitialize() };
            }
        }
    }
}

/// Открыть папку в проводнике (создаёт её, если ещё нет).
pub fn open_folder(dir: &Path) -> Result<PathBuf, String> {
    let _ = std::fs::create_dir_all(dir);
    #[cfg(windows)]
    {
        win::open_folder(dir)?;
        Ok(dir.to_path_buf())
    }
    #[cfg(not(windows))]
    {
        Err("Открытие папки поддерживается только в Windows".to_string())
    }
}

/// Открыть папку файла и выделить файл. Если файла нет — открывает папку.
pub fn reveal_file(file: &Path) -> Result<PathBuf, String> {
    if !file.exists() {
        let dir = file.parent().unwrap_or(file);
        return open_folder(dir);
    }
    #[cfg(windows)]
    {
        win::reveal_file(file)?;
        Ok(file.parent().unwrap_or(file).to_path_buf())
    }
    #[cfg(not(windows))]
    {
        Err("Показ файла поддерживается только в Windows".to_string())
    }
}

/// Стандартный диалог выбора папки. Возвращает `None`, если пользователь отменил.
pub async fn pick_folder(initial: &Path) -> Option<PathBuf> {
    let out_file = crate::config::data_dir().join(format!("folder-{}.txt", crate::util::now_ms()));
    crate::config::ensure_dir(&crate::config::data_dir());

    let script = format!(
        "Add-Type -AssemblyName System.Windows.Forms | Out-Null; \
         $d = New-Object System.Windows.Forms.FolderBrowserDialog; \
         $d.Description = 'Выберите папку для скачивания'; \
         $d.SelectedPath = '{initial}'; \
         if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {{ \
           [System.IO.File]::WriteAllText('{out}', $d.SelectedPath, (New-Object System.Text.UTF8Encoding($false))) \
         }}",
        initial = initial.to_string_lossy().replace('\'', "''"),
        out = out_file.to_string_lossy().replace('\'', "''"),
    );

    let mut command = tokio::process::Command::new("powershell.exe");
    command
        .args([
            "-NoProfile",
            "-STA",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &script,
        ])
        .creation_flags(0x0800_0000)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());

    let mut child = command.spawn().ok()?;
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(300), child.wait()).await;
    if outcome.is_err() {
        let _ = child.kill().await;
    }

    let selected = std::fs::read_to_string(&out_file)
        .ok()
        .map(|text| text.trim_start_matches('\u{feff}').trim().to_string())
        .filter(|text| !text.is_empty())
        .map(PathBuf::from);
    let _ = std::fs::remove_file(&out_file);
    selected
}
