//! Process helpers: single-instance guard and cleanup of an orphaned Soloist.

/// Returns false if another Rustify is already running (its window is brought to front).
/// The mutex handle is intentionally leaked so it lives as long as the process.
#[cfg(windows)]
pub fn acquire_single_instance() -> bool {
    use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, SW_RESTORE, SetForegroundWindow, ShowWindow};

    let name = wide("Local\\Rustify.SingleInstance");
    let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    if handle.is_null() {
        return true; // can't tell; don't block startup
    }
    if unsafe { GetLastError() } != ERROR_ALREADY_EXISTS {
        return true;
    }
    let title = wide("Rustify");
    let hwnd = unsafe { FindWindowW(std::ptr::null(), title.as_ptr()) };
    if !hwnd.is_null() {
        unsafe {
            ShowWindow(hwnd, SW_RESTORE);
            SetForegroundWindow(hwnd);
        }
    }
    false
}

/// Linux/macOS: an exclusive lock on a file in the cache dir. The file handle is leaked so the
/// lock lives as long as the process; the OS releases it automatically if Rustify crashes.
#[cfg(not(windows))]
pub fn acquire_single_instance() -> bool {
    let Some(dir) = dirs::cache_dir().map(|d| d.join("rustify")) else { return true };
    let _ = std::fs::create_dir_all(&dir);
    let Ok(file) = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("rustify.lock"))
    else {
        return true;
    };
    match file.try_lock() {
        Ok(()) => {
            Box::leak(Box::new(file));
            true
        }
        Err(std::fs::TryLockError::WouldBlock) => false,
        Err(_) => true,
    }
}

/// Kills a soloist.exe left behind by a previous Rustify (e.g. after a crash or a forced kill),
/// identified by the pid file Soloist writes into its data dir. Only a process whose image is
/// `soloist.exe` is terminated, so a recycled pid never hits an unrelated program.
#[cfg(windows)]
pub fn kill_stale_soloist(data_dir: &std::path::Path) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, QueryFullProcessImageNameW,
        TerminateProcess, WaitForSingleObject,
    };

    let Ok(text) = std::fs::read_to_string(data_dir.join("soloist.pid")) else { return };
    let Ok(pid) = text.trim().parse::<u32>() else { return };
    if pid == 0 || pid == std::process::id() {
        return;
    }
    unsafe {
        let h = OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return; // not running anymore
        }
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let is_soloist = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) != 0
            && String::from_utf16_lossy(&buf[..len as usize]).to_lowercase().ends_with("soloist.exe");
        if is_soloist {
            log::warn!("terminating orphaned soloist.exe (pid {pid})");
            TerminateProcess(h, 1);
            WaitForSingleObject(h, 3000);
        }
        CloseHandle(h);
    }
}

/// Linux/macOS: same idea as on Windows, checking the process name before killing it.
#[cfg(not(windows))]
pub fn kill_stale_soloist(data_dir: &std::path::Path) {
    let Ok(text) = std::fs::read_to_string(data_dir.join("soloist.pid")) else { return };
    let Ok(pid) = text.trim().parse::<u32>() else { return };
    if pid == 0 || pid == std::process::id() {
        return;
    }
    let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok().or_else(|| {
        std::process::Command::new("ps")
            .args(["-p", &pid.to_string(), "-o", "comm="])
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
    });
    if name.is_some_and(|n| n.trim().ends_with("soloist")) {
        log::warn!("terminating orphaned soloist (pid {pid})");
        let _ = std::process::Command::new("kill").args(["-9", &pid.to_string()]).status();
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
}

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
