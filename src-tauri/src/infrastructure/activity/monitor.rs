use super::evidence::{aggregate, Evidence, IDLE_EVIDENCE_SECONDS};
use crate::domain::{
    activity::{ActivityState, ProviderActivity},
    types::ProviderId,
};
use crate::infrastructure::providers::paths;
use chrono::{DateTime, Duration, Utc};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::SystemTime,
};

const DISCOVERY_SECONDS: i64 = 30;
const AGY_RUNNING_SECONDS: i64 = 45;
const AGY_RECENT_SECONDS: i64 = 120;
const MAX_TAIL_BYTES: u64 = 128 * 1024;
const MAX_SESSIONS: usize = 64;
const MAX_AGY_TRACKED: usize = 16;
const MAX_DISCOVERY_ENTRIES: usize = 4096;

type FileSig = Option<(u64, SystemTime)>;

fn file_sig(path: &Path) -> FileSig {
    let m = fs::metadata(path).ok()?;
    m.is_file().then(|| m.modified().ok().map(|t| (m.len(), t)))?
}

fn is_stale(last: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
    last.is_none_or(|t| now < t || now - t >= Duration::seconds(DISCOVERY_SECONDS))
}

#[derive(Default)]
struct TrackedFile {
    signature: FileSig,
    offset: u64,
    evidence: Evidence,
}

impl TrackedFile {
    fn refresh(&mut self, path: &Path, provider: ProviderId) {
        let ok = (|| -> std::io::Result<()> {
            let meta = fs::metadata(path)?;
            if self.signature == Some((meta.len(), meta.modified()?)) {
                return Ok(());
            }
            let mut file = fs::File::open(path)?;
            let meta = file.metadata()?;
            let (len, sig) = (meta.len(), (meta.len(), meta.modified()?));
            if self.signature == Some(sig) {
                return Ok(());
            }
            let reset = self.signature.is_some_and(|prev| sig.0 <= prev.0);
            if reset {
                self.evidence = Evidence::default();
                self.offset = 0;
            }
            let tail = len.saturating_sub(MAX_TAIL_BYTES);
            let read_start = if !reset && self.offset > tail && self.offset <= len { self.offset } else { tail };
            let to_read = (len - read_start).min(MAX_TAIL_BYTES);
            file.seek(SeekFrom::Start(read_start))?;
            let mut bytes = Vec::with_capacity(to_read as usize);
            file.take(to_read).read_to_end(&mut bytes)?;
            let start = if read_start > 0 && read_start != self.offset {
                bytes.iter().position(|b| *b == b'\n').map_or(bytes.len(), |i| i + 1)
            } else {
                0
            };
            let slice = &bytes[start..];
            if self.evidence.ingest(provider, slice) > 0 {
                crate::infrastructure::providers::quota::grok_fetch::clear_cache();
            }
            if let Some(last_nl) = slice.iter().rposition(|b| *b == b'\n') {
                self.offset = read_start + (start + last_nl + 1) as u64;
            } else if reset {
                self.offset = 0;
            }
            self.signature = Some(sig);
            Ok(())
        })();
        if ok.is_err() {
            *self = Self::default();
        }
    }
}

#[derive(Default)]
struct CodexDbCache {
    sig: Option<(FileSig, FileSig)>,
    started_at: Option<DateTime<Utc>>,
}

#[derive(Default)]
struct AgyCache {
    brain_dirs: Vec<(PathBuf, Option<SystemTime>)>,
    transcripts: Vec<PathBuf>,
    last_discovery: Option<DateTime<Utc>>,
}

impl AgyCache {
    fn sample(&mut self, gemini_dirs: &[PathBuf], now: DateTime<Utc>) -> (ActivityState, Option<DateTime<Utc>>) {
        let stale = is_stale(self.last_discovery, now);
        let brain_changed = !stale
            && (self.brain_dirs.is_empty()
                || self.brain_dirs.iter().any(|(d, prev)| {
                    fs::metadata(d).ok().and_then(|m| m.modified().ok()) != *prev
                }));
        if stale || brain_changed {
            self.rediscover(gemini_dirs);
            self.last_discovery = Some(now);
        }
        let newest = self
            .transcripts
            .iter()
            .filter_map(|t| fs::metadata(t).ok()?.modified().ok().map(DateTime::<Utc>::from))
            .max();
        classify_antigravity(newest, now)
    }

    fn rediscover(&mut self, gemini_dirs: &[PathBuf]) {
        self.brain_dirs.clear();
        self.transcripts.clear();
        let mut candidates: Vec<(SystemTime, PathBuf)> = Vec::new();
        for gemini_dir in gemini_dirs {
        let Ok(rd) = fs::read_dir(gemini_dir) else { continue };
        for entry in rd.flatten() {
            if !entry.file_name().to_string_lossy().starts_with("antigravity") {
                continue;
            }
            let brain = entry.path().join("brain");
            let mtime = fs::metadata(&brain).ok().and_then(|m| m.modified().ok());
            let Ok(brain_rd) = fs::read_dir(&brain) else { continue };
            self.brain_dirs.push((brain, mtime));
            for conv in brain_rd.flatten() {
                let path = conv.path().join(".system_generated/logs/transcript.jsonl");
                if let Ok(modified) = fs::metadata(&path).and_then(|m| m.modified()) {
                    candidates.push((modified, path));
                }
            }
        }
        }
        trim_newest(&mut candidates, MAX_AGY_TRACKED);
        self.transcripts.extend(candidates.into_iter().map(|(_, p)| p));
    }
}

pub struct ActivityMonitor {
    codex_root: Option<PathBuf>,
    codex_db: Option<PathBuf>,
    codex_db_cache: CodexDbCache,
    claude_root: Option<PathBuf>,
    grok_root: Option<PathBuf>,
    agy_root: Option<PathBuf>,
    agy_cache: AgyCache,
    files: HashMap<(ProviderId, PathBuf), TrackedFile>,
    last_discovery: Option<DateTime<Utc>>,
    disabled: bool,
}

impl Default for ActivityMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl ActivityMonitor {
    pub fn new() -> Self {
        Self {
            codex_root: paths::codex_home().map(|p| p.join("sessions")),
            codex_db: paths::codex_home().map(|p| p.join("thread_history_1.sqlite")),
            codex_db_cache: CodexDbCache::default(),
            claude_root: paths::claude_home().map(|p| p.join("projects")),
            grok_root: paths::grok_home().map(|p| p.join("sessions")),
            agy_root: paths::gemini_home(),
            agy_cache: AgyCache::default(),
            files: HashMap::new(),
            last_discovery: None,
            disabled: crate::infrastructure::providers::quota::http::skip_direct_quota(),
        }
    }

    pub fn sample(&mut self, now: DateTime<Utc>) -> Vec<ProviderActivity> {
        if !self.disabled {
            if is_stale(self.last_discovery, now) {
                self.discover(now);
                self.last_discovery = Some(now);
            }
            for ((provider, path), tracked) in &mut self.files {
                tracked.refresh(path, *provider);
            }
        }
        let agy = if self.disabled {
            (ActivityState::Unknown, None)
        } else {
            let roots = paths::with_wsl(self.agy_root.clone(), ".gemini");
            if roots.is_empty() { (ActivityState::Unknown, None) } else { self.agy_cache.sample(&roots, now) }
        };
        let codex_db = (!self.disabled).then(|| self.check_codex_db(now)).flatten();

        ProviderId::all()
            .into_iter()
            .map(|provider| {
                if provider == ProviderId::Agy {
                    return ProviderActivity { provider_id: provider, state: agy.0, observed_at: agy.1 };
                }
                if provider == ProviderId::Codex {
                    if let Some(act) = codex_db.clone() {
                        return act;
                    }
                }
                aggregate(
                    provider,
                    self.files.iter().filter(|((id, _), _)| *id == provider).map(|(_, f)| &f.evidence),
                    now,
                )
            })
            .collect()
    }

    fn check_codex_db(&mut self, now: DateTime<Utc>) -> Option<ProviderActivity> {
        let db_path = self.codex_db.as_ref()?;
        let db_sig = file_sig(db_path);
        if db_sig.is_none() {
            self.codex_db_cache = CodexDbCache::default();
            return None;
        }
        let mut wal_os = db_path.as_os_str().to_os_string();
        wal_os.push("-wal");
        let combined = (db_sig, file_sig(&PathBuf::from(wal_os)));
        if self.codex_db_cache.sig != Some(combined) {
            if let Ok(started) = query_codex_db(db_path) {
                self.codex_db_cache.started_at = started;
                self.codex_db_cache.sig = Some(combined);
            }
        }
        let started = self.codex_db_cache.started_at?;
        (now >= started && now - started <= Duration::minutes(10)).then_some(ProviderActivity {
            provider_id: ProviderId::Codex,
            state: ActivityState::Running,
            observed_at: Some(started),
        })
    }

    fn discover(&mut self, now: DateTime<Utc>) {
        let mut selected = HashSet::new();
        let wsl = paths::wsl_homes();
        let roots = |native: &Option<PathBuf>, rel: &str| -> Vec<PathBuf> {
            native.iter().cloned().chain(wsl.iter().map(|h| h.join(rel))).collect()
        };
        for provider in [ProviderId::Codex, ProviderId::Claude, ProviderId::Grok] {
            let mut candidates = Vec::new();
            let mut budget = MAX_DISCOVERY_ENTRIES;
            match provider {
                ProviderId::Codex => {
                    for root in roots(&self.codex_root, ".codex/sessions") {
                        for day in [now, now + Duration::days(1), now - Duration::days(1)] {
                            collect(&root.join(day.format("%Y/%m/%d").to_string()), 0, &mut budget, &mut candidates, is_jsonl);
                        }
                    }
                }
                ProviderId::Claude => {
                    for root in roots(&self.claude_root, ".claude/projects") {
                        collect(&root, 1, &mut budget, &mut candidates, is_jsonl);
                    }
                }
                ProviderId::Grok => {
                    for root in roots(&self.grok_root, ".grok/sessions") {
                        collect(&root, 2, &mut budget, &mut candidates, |p| p.file_name().is_some_and(|n| n == "events.jsonl"));
                    }
                }
                _ => {}
            }
            trim_newest(&mut candidates, MAX_SESSIONS);
            selected.extend(candidates.into_iter().map(|(_, p)| (provider, p)));
        }
        self.files.retain(|k, f| {
            selected.contains(k) || matches!(f.evidence.state(now), ActivityState::Running | ActivityState::Recent)
        });
        for key in selected {
            self.files.entry(key).or_default();
        }
    }
}

fn is_jsonl(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "jsonl")
}

fn trim_newest(candidates: &mut Vec<(SystemTime, PathBuf)>, max: usize) {
    if candidates.len() > max {
        candidates.select_nth_unstable_by_key(max, |b| std::cmp::Reverse(b.0));
        candidates.truncate(max);
    }
}

fn query_codex_db(db_path: &Path) -> Result<Option<DateTime<Utc>>, ()> {
    let conn = rusqlite::Connection::open_with_flags(
        db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ).map_err(|_| ())?;
    let mut stmt = conn
        .prepare("SELECT started_at FROM thread_turns WHERE status = 'inProgress' ORDER BY started_at DESC LIMIT 1")
        .map_err(|_| ())?;
    let mut rows = stmt.query([]).map_err(|_| ())?;
    let Some(row) = rows.next().map_err(|_| ())? else {
        return Ok(None);
    };
    let raw: i64 = row.get(0).unwrap_or(0);
    Ok(if raw <= 0 {
        None
    } else if raw > 10_000_000_000 {
        DateTime::from_timestamp_millis(raw)
    } else {
        DateTime::from_timestamp(raw, 0)
    })
}

fn collect(root: &Path, depth: usize, budget: &mut usize, files: &mut Vec<(SystemTime, PathBuf)>, pred: fn(&Path) -> bool) {
    let Ok(entries) = fs::read_dir(root) else { return };
    for entry in entries {
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        let Ok(entry) = entry else { continue };
        let Ok(kind) = entry.file_type() else { continue };
        // Never follow symlinks into unrelated trees.
        if kind.is_dir() && depth > 0 {
            collect(&entry.path(), depth - 1, budget, files, pred);
        } else if kind.is_file() {
            let path = entry.path();
            if pred(&path) {
                if let Ok(modified) = entry.metadata().and_then(|m| m.modified()) {
                    files.push((modified, path));
                }
            }
        }
    }
}

fn classify_antigravity(newest: Option<DateTime<Utc>>, now: DateTime<Utc>) -> (ActivityState, Option<DateTime<Utc>>) {
    let Some(at) = newest else { return (ActivityState::Unknown, None) };
    let age = now.signed_duration_since(at).num_seconds();
    let state = match age {
        0..=AGY_RUNNING_SECONDS => ActivityState::Running,
        a if a > AGY_RUNNING_SECONDS && a <= AGY_RECENT_SECONDS => ActivityState::Recent,
        a if a > AGY_RECENT_SECONDS && a <= IDLE_EVIDENCE_SECONDS => ActivityState::Idle,
        _ => ActivityState::Unknown,
    };
    (state, Some(at))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        "2026-10-02T00:00:10Z".parse().unwrap()
    }

    fn blank_monitor(disabled: bool) -> ActivityMonitor {
        ActivityMonitor {
            codex_root: None, codex_db: None, codex_db_cache: CodexDbCache::default(),
            claude_root: None, grok_root: None, agy_root: None, agy_cache: AgyCache::default(),
            files: HashMap::new(), last_discovery: None, disabled,
        }
    }

    #[test]
    fn cached_file_expires_and_unreadable_becomes_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        fs::write(&path, b"{\"timestamp\":\"2026-10-02T00:00:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\"}}\n").unwrap();
        let mut tracked = TrackedFile::default();
        tracked.refresh(&path, ProviderId::Codex);
        assert_eq!(tracked.evidence.state(now()), ActivityState::Running);
        tracked.refresh(&path, ProviderId::Codex);
        assert_eq!(tracked.evidence.state(now() + Duration::minutes(5)), ActivityState::Unknown);
        fs::remove_file(&path).unwrap();
        tracked.refresh(&path, ProviderId::Codex);
        assert_eq!(tracked.evidence.state(now()), ActivityState::Unknown);
    }

    #[test]
    fn preview_monitor_never_reads_configured_transcripts() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("session.jsonl"), b"sensitive content").unwrap();
        let mut monitor = ActivityMonitor {
            codex_root: Some(dir.path().into()),
            claude_root: Some(dir.path().into()),
            grok_root: Some(dir.path().into()),
            ..blank_monitor(true)
        };
        assert!(monitor.sample(now()).iter().all(|i| i.state == ActivityState::Unknown));
        assert!(monitor.last_discovery.is_none());
    }

    #[test]
    fn codex_db_turns_detect_running_activity() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("thread_history_1.sqlite");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute("CREATE TABLE thread_turns (thread_id TEXT, turn_id TEXT, status TEXT, started_at INTEGER, completed_at INTEGER)", []).unwrap();
        let t_now = Utc::now();
        conn.execute("INSERT INTO thread_turns (thread_id, turn_id, status, started_at) VALUES ('t1', 'turn1', 'inProgress', ?1)", [t_now.timestamp()]).unwrap();
        let mut monitor = ActivityMonitor { codex_db: Some(db), ..blank_monitor(false) };
        let codex = monitor.sample(t_now).into_iter().find(|a| a.provider_id == ProviderId::Codex).unwrap();
        assert_eq!(codex.state, ActivityState::Running);
    }

    #[test]
    fn antigravity_activity_detects_running_recent_and_idle() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("antigravity-cli/brain/conv-1/.system_generated/logs");
        fs::create_dir_all(&logs).unwrap();
        fs::write(logs.join("transcript.jsonl"), b"{\"type\":\"done\"}\n").unwrap();
        let t = Utc::now();
        let (s, at) = AgyCache::default().sample(&[dir.path().to_path_buf()], t);
        assert_eq!(s, ActivityState::Running);
        assert!(at.is_some());
        assert_eq!(AgyCache::default().sample(&[dir.path().to_path_buf()], t + Duration::seconds(60)).0, ActivityState::Recent);
        assert_eq!(AgyCache::default().sample(&[dir.path().to_path_buf()], t + Duration::seconds(300)).0, ActivityState::Idle);
    }
}
