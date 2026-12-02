//! Small OS helpers shared by the rest of the app.

/// The user's locale, e.g. "pl-PL" (Windows) or "pl_PL.UTF-8" (Linux/macOS).
pub fn locale() -> Option<String> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;
        let mut buf = [0u16; 85];
        let n = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
        if n > 1 {
            return Some(String::from_utf16_lossy(&buf[..(n - 1) as usize]));
        }
        None
    }
    #[cfg(not(windows))]
    {
        for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
            if let Ok(v) = std::env::var(var) {
                if !v.is_empty() && v != "C" && v != "POSIX" && !v.starts_with("C.") {
                    return Some(v);
                }
            }
        }
        // GUI apps on macOS usually start without LANG: ask the system preferences.
        #[cfg(target_os = "macos")]
        if let Ok(out) = std::process::Command::new("defaults").args(["read", "-g", "AppleLocale"]).output() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                return Some(s);
            }
        }
        None
    }
}

/// Two-letter region from the locale ("pl_PL.UTF-8" -> "PL").
pub fn region() -> Option<String> {
    let loc = locale()?;
    let base = loc.split(['.', '@']).next()?;
    let region = base.split(['-', '_']).nth(1)?;
    (region.len() == 2).then(|| region.to_uppercase())
}

/// File name of the Soloist executable on this OS.
pub const SOLOIST_EXE: &str = if cfg!(windows) { "soloist.exe" } else { "soloist" };
