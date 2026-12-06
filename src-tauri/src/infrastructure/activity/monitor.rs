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
const ANTIGRAVITY_RUNNING_SECONDS: i64 = 45;
const ANTIGRAVITY_RECENT_SECONDS: i64 = 120;
const MAX_TAIL_BYTES: u64 = 128 * 1024;
const MAX_SESSIONS: usize = 64;
const MAX_AGY_TRACKED: usize = 16;
const MAX_DISCOVERY_ENTRIES: usize = 4096;

#[derive(Default)]
struct TrackedFile {
    signature: Option<(u64, SystemTime)>,
    offset: u64,
    evidence: Evidence,
}

impl TrackedFile {
    fn refresh(&mut self, path: &Path, provider: ProviderId) {
        let result = (|| -> std::io::Result<()> {
            let meta = fs::metadata(path)?;
            let signature = (meta.len(), meta.modified()?);
            if self.signature == Some(signature) {
                return Ok(());
            }
            let mut file = fs::File::open(path)?;
            let metadata = file.metadata()?;
            let len = metadata.len();
            let signature = (len, metadata.modified()?);
            if self.signature == Some(signature) {
                return Ok(());
            }
            let reset = self
                .signature
                .is_some_and(|previous| signature.0 <= previous.0);
            if reset {
                self.evidence = Evidence::default();
                self.offset = 0;
            }
            let tail_start = len.saturating_sub(MAX_TAIL_BYTES);
            let read_start = if !reset && self.offset > tail_start && self.offset <= len {
                self.offset
            } else {
                tail_start
            };
            let to_read = (len - read_start).min(MAX_TAIL_BYTES);
            file.seek(SeekFrom::Start(read_start))?;
            let mut bytes = Vec::with_capacity(to_read as usize);
            file.take(to_read).read_to_end(&mut bytes)?;
            let skip_partial_first = read_start > 0 && read_start != self.offset;
            let start = if skip_partial_first {
                bytes
                    .iter()
                    .position(|b| *b == b'\n')
                    .map_or(bytes.len(), |i| i + 1)
            } else {
                0
            };
            let slice = &bytes[start..];
            let invalidations = self.evidence.ingest(provider, slice);
            if invalidations > 0 {
                crate::infrastructure::providers::quota::grok_fetch::clear_cache();
            }
            if let Some(last_nl) = slice.iter().rposition(|b| *b == b'\n') {
                self.offset = read_start + (start + last_nl + 1) as u64;
            } else if reset {
                self.offset = 0;
            }
            self.signature = Some(signature);
            Ok(())
        })();
        if result.is_err() {
            // Unreadable is unknown, never an idle or busy fallback.
            self.evidence = Evidence::default();
            self.signature = None;
            self.offset = 0;
        }
    }
}

type FileSig = Option<(u64, SystemTime)>;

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
    fn sample(&mut self, gemini_dir: &Path, now: DateTime<Utc>) -> (ActivityState, Option<DateTime<Utc>>) {
        let stale = self
            .last_discovery
            .is_none_or(|last| now < last || now - last >= Duration::seconds(DISCOVERY_SECONDS));
        let brain_changed = !stale
            && (self.brain_dirs.is_empty()
                || self
                    .brain_dirs
                    .iter()
                    .any(|(dir, prev)| fs::metadata(dir).ok().and_then(|m| m.modified().ok()) != *prev));
        if stale || brain_changed {
            self.rediscover(gemini_dir);
            self.last_discovery = Some(now);
        }
        let mut newest: Option<DateTime<Utc>> = None;
        for transcript in &self.transcripts {
            if let Ok(meta) = fs::metadata(transcript) {
                if let Ok(modified) = meta.modified() {
                    let dt: DateTime<Utc> = modified.into();
                    if newest.is_none_or(|prev| dt > prev) {
                        newest = Some(dt);
                    }
                }
            }
        }
        classify_antigravity(newest, now)
    }

    fn rediscover(&mut self, gemini_dir: &Path) {
        self.brain_dirs.clear();
        self.transcripts.clear();
        let Ok(rd) = fs::read_dir(gemini_dir) else {
            return;
        };
        let mut candidates: Vec<(SystemTime, PathBuf)> = Vec::new();
        for entry in rd.flatten() {
            if !entry.file_name().to_string_lossy().starts_with("antigravity") {
                continue;
            }
            let brain_dir = entry.path().join("brain");
            let brain_mtime = fs::metadata(&brain_dir).ok().and_then(|m| m.modified().ok());
            let Ok(brain_rd) = fs::read_dir(&brain_dir) else {
                continue;
            };
            self.brain_dirs.push((brain_dir, brain_mtime));
            for conv in brain_rd.flatten() {
                let transcript = conv
                    .path()
                    .join(".system_generated")
                    .join("logs")
                    .join("transcript.jsonl");
                if let Ok(modified) = fs::metadata(&transcript).and_then(|m| m.modified()) {
                    candidates.push((modified, transcript));
                }
            }
        }
        if candidates.len() > MAX_AGY_TRACKED {
            candidates.select_nth_unstable_by_key(MAX_AGY_TRACKED, |b| std::cmp::Reverse(b.0));
            candidates.truncate(MAX_AGY_TRACKED);
        }
        self.transcripts
            .extend(candidates.into_iter().map(|(_, path)| path));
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
            agy_root: dirs::home_dir().map(|p| p.join(".gemini")),
            agy_cache: AgyCache::default(),
            files: HashMap::new(),
            last_discovery: None,
            disabled: std::env::var("TOKENUSAGE_SKIP_DIRECT_QUOTA").as_deref() == Ok("1"),
        }
    }

    /// Call on a blocking worker. Discovery runs at most every 30s; unchanged
    /// files are not parsed again, but TTLs are evaluated on every sample.
    pub fn sample(&mut self, now: DateTime<Utc>) -> Vec<ProviderActivity> {
        if !self.disabled {
            if self
                .last_discovery
                .is_none_or(|last| now < last || now - last >= Duration::seconds(DISCOVERY_SECONDS))
            {
                self.discover(now);
                self.last_discovery = Some(now);
            }
            for ((provider, path), tracked) in &mut self.files {
                tracked.refresh(path, *provider);
            }
        }
        let agy_result = if self.disabled {
            (ActivityState::Unknown, None)
        } else if let Some(root) = self.agy_root.clone() {
            self.agy_cache.sample(&root, now)
        } else {
            (ActivityState::Unknown, None)
        };
        let codex_db_act = if !self.disabled {
            self.check_codex_db(now)
        } else {
            None
        };
        ProviderId::all()
            .into_iter()
            .map(|provider| {
                if provider == ProviderId::Agy {
                    ProviderActivity {
                        provider_id: ProviderId::Agy,
                        state: agy_result.0,
                        observed_at: agy_result.1,
                    }
                } else if provider == ProviderId::Codex {
                    if let Some(act) = codex_db_act.clone() {
                        return act;
                    }
                    aggregate(
                        provider,
                        self.files
                            .iter()
                            .filter(|((id, _), _)| *id == provider)
                            .map(|(_, file)| &file.evidence),
                        now,
                    )
                } else {
                    aggregate(
                        provider,
                        self.files
                            .iter()
                            .filter(|((id, _), _)| *id == provider)
                            .map(|(_, file)| &file.evidence),
                        now,
                    )
                }
            })
            .collect()
    }

    fn check_codex_db(&mut self, now: DateTime<Utc>) -> Option<ProviderActivity> {
        let db_path = self.codex_db.as_ref()?;
        let db_sig = fs::metadata(db_path)
            .ok()
            .filter(|m| m.is_file())
            .and_then(|m| Some((m.len(), m.modified().ok()?)));
        if db_sig.is_none() {
            self.codex_db_cache = CodexDbCache::default();
            return None;
        }
        let mut wal_os = db_path.as_os_str().to_os_string();
        wal_os.push("-wal");
        let wal_sig = fs::metadata(PathBuf::from(wal_os))
            .ok()
            .and_then(|m| Some((m.len(), m.modified().ok()?)));
        let combined = (db_sig, wal_sig);
        if self.codex_db_cache.sig != Some(combined) {
            self.codex_db_cache.started_at = query_codex_db(db_path);
            self.codex_db_cache.sig = Some(combined);
        }
        let started_at = self.codex_db_cache.started_at?;
        // Guard against stale inProgress turns left behind after app crashes (older than 10 minutes)
        if now >= started_at && now - started_at <= Duration::minutes(10) {
            return Some(ProviderActivity {
                provider_id: ProviderId::Codex,
                state: ActivityState::Running,
                observed_at: Some(started_at),
            });
        }
        None
    }

    fn discover(&mut self, now: DateTime<Utc>) {
        let mut selected = HashSet::new();
        for provider in [ProviderId::Codex, ProviderId::Claude, ProviderId::Grok] {
            let mut candidates = Vec::new();
            let mut budget = MAX_DISCOVERY_ENTRIES;
            match provider {
                ProviderId::Codex => {
                    if let Some(root) = &self.codex_root {
                        // Fixed date directories avoid walking years of session history.
                        // CLI date directories may follow local time across UTC midnight.
                        for day in [now, now + Duration::days(1), now - Duration::days(1)] {
                            collect(
                                &root.join(day.format("%Y/%m/%d").to_string()),
                                0,
                                &mut budget,
                                &mut candidates,
                            );
                        }
                    }
                }
                ProviderId::Claude => {
                    if let Some(root) = &self.claude_root {
                        collect(root, 1, &mut budget, &mut candidates);
                    }
                }
                ProviderId::Grok => {
                    if let Some(root) = &self.grok_root {
                        collect_grok(root, 2, &mut budget, &mut candidates);
                    }
                }
                _ => {}
            }
            if candidates.len() > MAX_SESSIONS {
                candidates.select_nth_unstable_by_key(MAX_SESSIONS, |b| std::cmp::Reverse(b.0));
                candidates.truncate(MAX_SESSIONS);
            }
            selected.extend(candidates.into_iter().map(|(_, path)| (provider, path)));
        }
        // Keep recently observed sessions across date rollover/discovery caps.
        self.files.retain(|key, file| {
            selected.contains(key)
                || matches!(
                    file.evidence.state(now),
                    ActivityState::Running | ActivityState::Recent
                )
        });
        for key in selected {
            self.files.entry(key).or_default();
        }
    }
}

fn query_codex_db(db_path: &Path) -> Option<DateTime<Utc>> {
    let conn = rusqlite::Connection::open_with_flags(
        db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let mut stmt = conn
        .prepare("SELECT started_at FROM thread_turns WHERE status = 'inProgress' ORDER BY started_at DESC LIMIT 1")
        .ok()?;
    let mut rows = stmt.query([]).ok()?;
    if let Ok(Some(row)) = rows.next() {
        let started_raw: i64 = row.get(0).unwrap_or(0);
        if started_raw <= 0 {
            return None;
        }
        return if started_raw > 10_000_000_000 {
            DateTime::from_timestamp_millis(started_raw)
        } else {
            DateTime::from_timestamp(started_raw, 0)
        };
    }
    None
}

fn collect(root: &Path, depth: usize, budget: &mut usize, files: &mut Vec<(SystemTime, PathBuf)>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries {
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        let Ok(entry) = entry else { continue };
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        // Never follow symlinks into unrelated trees.
        if kind.is_dir() && depth > 0 {
            collect(&entry.path(), depth - 1, budget, files);
        } else if kind.is_file() {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "jsonl") {
                if let Ok(modified) = entry.metadata().and_then(|metadata| metadata.modified()) {
                    files.push((modified, path));
                }
            }
        }
    }
}

fn collect_grok(
    root: &Path,
    depth: usize,
    budget: &mut usize,
    files: &mut Vec<(SystemTime, PathBuf)>,
) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries {
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        let Ok(entry) = entry else { continue };
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() && depth > 0 {
            collect_grok(&entry.path(), depth - 1, budget, files);
        } else if kind.is_file() && entry.file_name() == "events.jsonl" {
            if let Ok(modified) = entry.metadata().and_then(|metadata| metadata.modified()) {
                files.push((modified, entry.path()));
            }
        }
    }
}

fn classify_antigravity(
    newest: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> (ActivityState, Option<DateTime<Utc>>) {
    let Some(at) = newest else {
        return (ActivityState::Unknown, None);
    };
    let age = now.signed_duration_since(at).num_seconds();
    let state = if (0..=ANTIGRAVITY_RUNNING_SECONDS).contains(&age) {
        ActivityState::Running
    } else if age > ANTIGRAVITY_RUNNING_SECONDS && age <= ANTIGRAVITY_RECENT_SECONDS {
        ActivityState::Recent
    } else if age > ANTIGRAVITY_RECENT_SECONDS && age <= IDLE_EVIDENCE_SECONDS {
        ActivityState::Idle
    } else {
        ActivityState::Unknown
    };
    (state, Some(at))
}

#[cfg(test)]
fn antigravity_state_in(
    gemini_dir: &Path,
    now: DateTime<Utc>,
) -> (ActivityState, Option<DateTime<Utc>>) {
    let mut cache = AgyCache::default();
    cache.sample(gemini_dir, now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn now() -> DateTime<Utc> {
        "2026-10-02T00:00:10Z".parse().unwrap()
    }

    #[test]
    fn cached_file_expires_without_another_write_and_unreadable_becomes_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        fs::write(&path, b"{\"timestamp\":\"2026-10-02T00:00:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\"}}\n").unwrap();
        let mut tracked = TrackedFile::default();
        tracked.refresh(&path, ProviderId::Codex);
        assert_eq!(tracked.evidence.state(now()), ActivityState::Running);
        tracked.refresh(&path, ProviderId::Codex);
        assert_eq!(
            tracked.evidence.state(now() + Duration::minutes(5)),
            ActivityState::Unknown
        );
        fs::remove_file(path.clone()).unwrap();
        tracked.refresh(&path, ProviderId::Codex);
        assert_eq!(tracked.evidence.state(now()), ActivityState::Unknown);
    }

    #[test]
    fn preview_monitor_never_reads_configured_transcripts() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("session.jsonl"), b"sensitive content").unwrap();
        let mut monitor = ActivityMonitor {
            codex_root: Some(dir.path().into()),
            codex_db: None,
            codex_db_cache: CodexDbCache::default(),
            claude_root: Some(dir.path().into()),
            grok_root: Some(dir.path().into()),
            agy_root: None,
            agy_cache: AgyCache::default(),
            files: HashMap::new(),
            last_discovery: None,
            disabled: true,
        };
        assert!(monitor
            .sample(now())
            .iter()
            .all(|item| item.state == ActivityState::Unknown));
        assert!(monitor.last_discovery.is_none());
    }

    #[test]
    fn codex_db_turns_detect_running_activity() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("thread_history_1.sqlite");
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "CREATE TABLE thread_turns (thread_id TEXT, turn_id TEXT, status TEXT, started_at INTEGER, completed_at INTEGER)",
            [],
        )
        .unwrap();
        let t_now = Utc::now();
        conn.execute(
            "INSERT INTO thread_turns (thread_id, turn_id, status, started_at) VALUES ('t1', 'turn1', 'inProgress', ?1)",
            [t_now.timestamp()],
        )
        .unwrap();

        let mut monitor = ActivityMonitor {
            codex_root: None,
            codex_db: Some(db_path),
            codex_db_cache: CodexDbCache::default(),
            claude_root: None,
            grok_root: None,
            agy_root: None,
            agy_cache: AgyCache::default(),
            files: HashMap::new(),
            last_discovery: None,
            disabled: false,
        };

        let activities = monitor.sample(t_now);
        let codex_act = activities
            .into_iter()
            .find(|a| a.provider_id == ProviderId::Codex)
            .unwrap();
        assert_eq!(codex_act.state, ActivityState::Running);
    }

    #[test]
    fn antigravity_activity_detects_running_recent_and_idle() {
        let dir = tempfile::tempdir().unwrap();
        let logs_dir = dir
            .path()
            .join("antigravity-cli")
            .join("brain")
            .join("conv-1")
            .join(".system_generated")
            .join("logs");
        fs::create_dir_all(&logs_dir).unwrap();
        let transcript = logs_dir.join("transcript.jsonl");
        fs::write(&transcript, b"{\"type\":\"done\"}\n").unwrap();

        // Fresh write is running
        let t_now = Utc::now();
        let (state, at) = antigravity_state_in(dir.path(), t_now);
        assert_eq!(state, ActivityState::Running);
        assert!(at.is_some());

        // Evaluated 60s in the future is recent
        let (state_recent, _) = antigravity_state_in(dir.path(), t_now + Duration::seconds(60));
        assert_eq!(state_recent, ActivityState::Recent);

        // Evaluated 300s in the future is idle
        let (state_idle, _) = antigravity_state_in(dir.path(), t_now + Duration::seconds(300));
        assert_eq!(state_idle, ActivityState::Idle);
    }
}
