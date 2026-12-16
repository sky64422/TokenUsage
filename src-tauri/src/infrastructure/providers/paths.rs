use std::path::PathBuf;

pub fn home_dir() -> Option<PathBuf> {
    dirs::home_dir()
}

pub fn claude_home() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("CLAUDE_CONFIG_DIR") {
        if !p.is_empty() { return Some(PathBuf::from(p)); }
    }
    home_dir().map(|h| h.join(".claude"))
}

pub fn codex_home() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("CODEX_HOME") {
        if !p.is_empty() { return Some(PathBuf::from(p)); }
    }
    home_dir().map(|h| h.join(".codex"))
}

pub fn grok_home() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("GROK_HOME") {
        if !p.is_empty() { return Some(PathBuf::from(p)); }
    }
    home_dir().map(|h| h.join(".grok"))
}

/// Home directories of running WSL distros, reachable from Windows via UNC (`\\wsl.localhost\<distro>\...`).
/// Only running distros are listed so that scanning never boots a stopped distro.
/// Always empty on non-Windows platforms.
pub fn wsl_homes() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        use std::sync::{Mutex, OnceLock};
        use std::time::{Duration, Instant};
        type WslHomeCache = Option<(Instant, Vec<PathBuf>)>;
        static CACHE: OnceLock<Mutex<WslHomeCache>> = OnceLock::new();
        let cache = CACHE.get_or_init(|| Mutex::new(None));
        let Ok(mut guard) = cache.lock() else { return Vec::new() };
        if let Some((at, homes)) = guard.as_ref() {
            if at.elapsed() < Duration::from_secs(30) { return homes.clone(); }
        }
        let homes = discover_wsl_homes();
        *guard = Some((Instant::now(), homes.clone()));
        homes
    }
    #[cfg(not(windows))]
    { Vec::new() }
}

#[cfg(windows)]
fn discover_wsl_homes() -> Vec<PathBuf> {
    use std::os::windows::process::CommandExt;
    let Ok(out) = std::process::Command::new("wsl.exe")
        .args(["--list", "--running", "--quiet"])
        .creation_flags(0x0800_0000)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output() else { return Vec::new() };
    if !out.status.success() { return Vec::new(); }
    let mut homes = Vec::new();
    for distro in decode_wsl_list(&out.stdout) {
        let base = PathBuf::from(format!(r"\\wsl.localhost\{distro}"));
        if let Ok(rd) = std::fs::read_dir(base.join("home")) {
            homes.extend(rd.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()));
        }
        let root = base.join("root");
        if root.is_dir() { homes.push(root); }
    }
    homes
}

/// `wsl.exe` prints UTF-16LE; fall back to UTF-8 if the bytes do not look like UTF-16.
fn decode_wsl_list(bytes: &[u8]) -> Vec<String> {
    let text = if bytes.len() >= 2 && bytes.chunks_exact(2).skip(1).take(4).all(|c| c[1] == 0) {
        let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    };
    text.lines()
        .map(|l| l.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}' || c == '\0'))
        .filter(|l| !l.is_empty() && !l.contains(['\\', '/']))
        .map(str::to_owned)
        .collect()
}

/// `rel` under the native home plus under every WSL home.
pub fn with_wsl(native: Option<PathBuf>, rel: &str) -> Vec<PathBuf> {
    native.into_iter().chain(wsl_homes().into_iter().map(|h| h.join(rel))).collect()
}

pub fn gemini_home() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("GEMINI_HOME") {
        if !p.is_empty() { return Some(PathBuf::from(p)); }
    }
    home_dir().map(|h| h.join(".gemini"))
}

#[cfg(test)]
mod tests {
    use super::decode_wsl_list;

    #[test]
    fn decodes_utf16_wsl_list() {
        let bytes: Vec<u8> = "\u{feff}Ubuntu-24.04\r\ndebian\r\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(decode_wsl_list(&bytes), vec!["Ubuntu-24.04", "debian"]);
        assert_eq!(decode_wsl_list(b"Ubuntu\n"), vec!["Ubuntu"]);
    }
}
