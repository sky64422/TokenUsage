use super::{agy_cli, snapshot::finish_snapshot};
use crate::domain::types::{
    DataSource, ProviderId, ProviderSnapshot, SnapshotStatus, UsageUnit, UsageWindow, WindowKind,
};
use chrono::Utc;
use std::{
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

const CLI_CACHE_TTL: Duration = Duration::from_secs(60);
const CLI_ERROR_TTL: Duration = Duration::from_secs(15);
const CLI_TIMEOUT: Duration = Duration::from_secs(40);
const WAITING: &str = "Reading Antigravity CLI quota";

fn cache_file_path() -> Option<std::path::PathBuf> {
    dirs::cache_dir().map(|d| d.join("TokenUsage/quota-cache/agy_snapshot.json"))
}

fn save_disk_cache(snapshot: &ProviderSnapshot) {
    if let Some(path) = cache_file_path() {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string(snapshot) {
            let _ = std::fs::write(path, json);
        }
    }
}

struct Cache {
    pending: bool,
    completed: Option<Instant>,
    snapshot: Option<ProviderSnapshot>,
    error: Option<String>,
}

impl Default for Cache {
    fn default() -> Self {
        let snapshot = cache_file_path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str(&s).ok());
        Self { pending: false, completed: None, snapshot, error: None }
    }
}

static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();

pub fn fetch() -> Result<ProviderSnapshot, String> {
    if super::http::skip_direct_quota() {
        return Err("Direct quota disabled for preview".into());
    }
    let cache = CACHE.get_or_init(Default::default);
    let mut state = cache.lock().map_err(|_| "Antigravity cache lock poisoned")?;
    let ttl = if state.error.is_some() { CLI_ERROR_TTL } else { CLI_CACHE_TTL };
    if !state.pending && state.completed.is_none_or(|at| at.elapsed() >= ttl) {
        state.pending = true;
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(read_snapshot))
                .unwrap_or_else(|_| Err("Antigravity quota worker panicked".into()));
            let mut state = cache.lock().unwrap_or_else(|p| p.into_inner());
            state.pending = false;
            state.completed = Some(Instant::now());
            match result {
                Ok(snapshot) => {
                    save_disk_cache(&snapshot);
                    state.snapshot = Some(snapshot);
                    state.error = None;
                }
                Err(error) => state.error = Some(error),
            }
            drop(state);
            crate::infrastructure::poll::notify_refresh();
        });
    }
    if let Some(mut snapshot) = state.snapshot.clone() {
        if let Some(error) = &state.error {
            snapshot.status = SnapshotStatus::Degraded;
            snapshot.message = Some(format!("Last known quota: {error}"));
        }
        return Ok(snapshot);
    }
    if state.pending && state.error.is_none() {
        return Ok(ProviderSnapshot {
            token_usage: None,
            provider_id: ProviderId::Agy,
            display_name: ProviderId::Agy.display_name().into(),
            windows: vec![],
            status: SnapshotStatus::Ok,
            source: DataSource::Vendor,
            as_of: Utc::now().to_rfc3339(),
            message: Some(WAITING.into()),
            primary_resets_at: None,
            primary_used_percent: None,
        });
    }
    Err(state.error.clone().unwrap_or_else(|| WAITING.into()))
}

pub fn read_snapshot() -> Result<ProviderSnapshot, String> {
    let program = agy_cli::find_agy().ok_or("Antigravity CLI not installed; install and sign in with agy")?;
    let cwd = dirs::cache_dir().ok_or("Cache directory unavailable")?.join("TokenUsage/quota-work");
    std::fs::create_dir_all(&cwd).map_err(|_| "Cannot create Antigravity quota working directory")?;
    let text = agy_cli::run_cmd_conpty(
        &program,
        &["--sandbox", "--print-timeout", "30s", "--print", "/usage"],
        Some(&cwd),
        CLI_TIMEOUT,
    )?;
    Ok(finish_snapshot(ProviderId::Agy, parse_quota(&text)?, None, Utc::now()))
}

fn parse_reset_time(raw: &str) -> Result<Option<chrono::DateTime<Utc>>, String> {
    use chrono::{DateTime, Local, LocalResult, NaiveDateTime, TimeZone};
    let check_epoch = |dt: DateTime<Utc>| match dt.timestamp() {
        t if t > 0 => Some(Ok(Some(dt))),
        0 => Some(Ok(None)), // Unix epoch sentinel = no active reset timer
        _ => None,
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() || matches!(trimmed, "-" | "--" | "N/A" | "n/a") {
        return Ok(None);
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        if let Some(res) = check_epoch(dt.with_timezone(&Utc)) {
            return res;
        }
    }
    for fmt in ["%Y-%m-%d %H:%M:%S %z", "%Y-%m-%d %H:%M %z", "%Y/%m/%d %H:%M:%S %z", "%Y/%m/%d %H:%M %z"] {
        if let Ok(dt) = DateTime::parse_from_str(trimmed, fmt) {
            if let Some(res) = check_epoch(dt.with_timezone(&Utc)) {
                return res;
            }
        }
    }
    let parts: Vec<&str> = trimmed.split_whitespace().collect();
    if parts.len() >= 2 {
        let dt_str = format!("{} {}", parts[0], parts[1]);
        for fmt in ["%Y-%m-%d %H:%M:%S", "%Y-%m-%d %H:%M", "%Y/%m/%d %H:%M:%S", "%Y/%m/%d %H:%M"] {
            if let Ok(naive) = NaiveDateTime::parse_from_str(&dt_str, fmt) {
                let dt = match Local.from_local_datetime(&naive) {
                    LocalResult::Single(dt) | LocalResult::Ambiguous(dt, _) => dt.with_timezone(&Utc),
                    LocalResult::None => Utc.from_utc_datetime(&naive),
                };
                if let Some(res) = check_epoch(dt) {
                    return res;
                }
            }
        }
    }
    Err("Invalid Antigravity reset time".into())
}

pub fn parse_quota(text: &str) -> Result<Vec<UsageWindow>, String> {
    let clean = agy_cli::sanitize_terminal_output(text);
    if !clean.contains("Limit") && !clean.lines().any(|l| l.trim() == "Quota:") {
        return Err("No Antigravity quota report; check agy sign-in".into());
    }
    let mut windows: Vec<UsageWindow> = Vec::new();
    for line in clean.lines().filter(|l| l.contains("Limit") && l.contains('%')) {
        let (left, reset) = line.rsplit_once('%').ok_or("Invalid Antigravity quota row")?;
        let (label, value) = left.trim().rsplit_once(char::is_whitespace).ok_or("Missing Antigravity percentage")?;
        let remaining: f64 = value.parse().map_err(|_| "Invalid Antigravity percentage")?;
        if !remaining.is_finite() || !(0. ..=100.).contains(&remaining) {
            return Err("Antigravity percentage out of range".into());
        }
        let reset = parse_reset_time(reset)?;
        let label = label.split_whitespace().collect::<Vec<_>>().join(" ");
        let (family, kind, period) = if let Some(f) = label.strip_suffix(" Five Hour Limit Remaining").or_else(|| label.strip_suffix(" Five Hour Limit")) {
            (f, WindowKind::Rolling5h, "5h")
        } else if let Some(f) = label.strip_suffix(" Weekly Limit Remaining").or_else(|| label.strip_suffix(" Weekly Limit")) {
            (f, WindowKind::Weekly, "Week")
        } else {
            return Err("Unrecognized Antigravity quota period".into());
        };
        let group = if family.to_ascii_lowercase().contains("argon") {
            "Argon".to_string()
        } else {
            let g = family.replace(" Models", "").replace(" models", "").replace(" and ", "/");
            if g == "Claude/GPT" || g == "Claude and GPT" { "Claude".into() } else { g }
        };
        let used = 100. - remaining;
        let window = UsageWindow {
            group: Some(group),
            kind,
            used,
            limit: Some(100.),
            unit: UsageUnit::Percent,
            resets_at: reset.map(|dt| dt.to_rfc3339()),
            used_percent: Some(used),
            label: Some(period.into()),
        };
        if let Some(prev) = windows.iter_mut().find(|w| w.group == window.group && w.kind == window.kind) {
            *prev = window;
        } else {
            windows.push(window);
        }
    }
    if windows.is_empty() {
        return Err("Antigravity returned no recognized quota windows".into());
    }
    windows.sort_by_key(|w| (
        match w.group.as_deref() { Some("Gemini") => 0, Some("Claude") => 1, Some("Argon") => 2, _ => 3 },
        w.group.clone(),
        usize::from(w.kind != WindowKind::Rolling5h),
    ));
    Ok(windows)
}

#[cfg(test)]
mod tests {
    use super::*;
    const REPORT: &str = "Quota:\nGemini Models Five Hour Limit Remaining 25% 2026-10-03T01:00:00Z\nGemini Models Weekly Limit Remaining 56% 2026-10-07T00:00:00Z\nClaude and GPT Models Five Hour Limit Remaining 4% 2026-10-03T01:20:00Z\nClaude and GPT Models Weekly Limit Remaining 35% 2026-10-07T01:00:00Z\n";

    #[test]
    #[ignore = "Explicit opt-in: reads signed-in official Antigravity CLI quota"]
    fn live_official_cli_quota() {
        let snap = read_snapshot().expect("official Antigravity quota");
        assert!(!snap.windows.is_empty());
    }

    #[test]
    fn parses_reports_escapes_redraws_and_rejects_malformed() {
        let w = parse_quota(REPORT).unwrap();
        assert_eq!((w.len(), w[0].group.as_deref(), w[0].used_percent, w[2].group.as_deref(), w[2].used_percent), (4, Some("Gemini"), Some(75.), Some("Claude"), Some(96.)));
        assert_eq!(w, parse_quota(&format!("\x1b[32m{}\x1b[0m", REPORT.replace('\n', "\r\n"))).unwrap());

        let mut lines: Vec<_> = REPORT.lines().skip(1).collect();
        lines.reverse();
        let redrawn = parse_quota(&format!("Quota:\n{}\nGemini Models Five Hour Limit Remaining 20% 2026-10-03T01:00:00Z", lines.join("\n"))).unwrap();
        assert_eq!((redrawn[0].kind, redrawn[0].used_percent), (WindowKind::Rolling5h, Some(80.)));

        for bad in ["", "Please sign in", "Quota:\n", "Quota:\nFive Hour Limit Remaining 110% 2026-10-03T01:00:00Z", "Quota:\nFive Hour Limit Remaining NaN% 2026-10-03T01:00:00Z", "Quota:\nFive Hour Limit Remaining 50% tomorrow"] {
            assert!(parse_quota(bad).is_err());
        }
    }

    #[test]
    fn parses_conpty_pipe_argon_and_epoch_sentinels() {
        let conpty = parse_quota("Quota:\nGemini Models Weekly Limit Remaining 71% 2026-10-31 10:52 KST\nGemini Models Five Hour Limit Remaining 65% 2026-10-24 21:44 KST\nClaude and GPT models Weekly Limit Remaining 100% 2026-10-31 19:30 KST\nClaude and GPT models Five Hour Limit Remaining 100% 2026-10-25 00:30 KST\nGemini 4 Argon Gemini 4 Argon Weekly Limit 0% 2026-10-30 20:59 KST\n").unwrap();
        assert_eq!((conpty.len(), conpty[0].used_percent, conpty[4].group.as_deref(), conpty[4].used_percent), (5, Some(35.), Some("Argon"), Some(100.)));

        let local_epoch = chrono::DateTime::from_timestamp(0, 0).unwrap().with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string();
        let pipe = parse_quota(&format!("Gemini Models\tWeekly Limit Remaining\t90%\t2026-12-13T05:14:12Z\nGemini Models\tFive Hour Limit Remaining\t65%\t2026-12-06T10:14:12Z\nClaude and GPT models\tWeekly Limit Remaining\t100%\t1970-01-01T00:00:00Z\nClaude and GPT models\tFive Hour Limit Remaining\t100%\t{local_epoch} LOC\n")).unwrap();
        assert_eq!((pipe.len(), pipe[0].used_percent, pipe[2].resets_at.as_deref(), pipe[3].resets_at.as_deref()), (4, Some(35.), None, None));

        let blank_reset = parse_quota("Gemini Models\tWeekly Limit Remaining\t97%\t2026-12-23T14:52:54Z\nGemini Models\tFive Hour Limit Remaining\t91%\t2026-12-16T19:52:54Z\nClaude and GPT models\tWeekly Limit Remaining\t100%\t\nClaude and GPT models\tFive Hour Limit Remaining\t100%\t-\n").unwrap();
        assert_eq!((blank_reset.len(), blank_reset[0].used_percent, blank_reset[1].used_percent, blank_reset[2].resets_at.as_deref(), blank_reset[3].resets_at.as_deref()), (4, Some(9.), Some(3.), None, None));
    }
}
