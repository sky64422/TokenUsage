use crate::domain::token_usage::{retention_start, TokenCounts, TokenLedger, TokenUsageSnapshot, TokenUsageStatus};
use crate::domain::types::ProviderId;
use chrono::{DateTime, Local, NaiveDate};
use serde::Deserialize;
use std::{
    borrow::Cow,
    collections::{hash_map::DefaultHasher, BTreeMap, VecDeque},
    fs::{self, ReadDir},
    hash::{Hash, Hasher},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::SystemTime,
};

const DISCOVERY_ENTRIES: usize = 512;
const READ_BUDGET: usize = 8 * 1024 * 1024;
const HOT_READ_BUDGET: usize = 2 * 1024 * 1024;
const HOT_FILES_PER_PASS: usize = 8;
const MAX_PENDING_BYTES: usize = READ_BUDGET;
const FILE_READ_BUDGET: usize = 1024 * 1024;
const MAX_LINE: usize = 1024 * 1024;
const MAX_FILES: usize = 4096;
const FILES_PER_PASS: usize = 64;
const PREFIX_BYTES: usize = 512;
const CHUNK_BYTES: usize = 64 * 1024;
const DISCOVERY_SECONDS: i64 = 30;

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
struct RawCounts {
    input_tokens: Option<u64>, cached_input_tokens: Option<u64>, cache_write_input_tokens: Option<u64>,
    output_tokens: Option<u64>, reasoning_output_tokens: Option<u64>, total_tokens: Option<u64>,
}
impl RawCounts {
    fn counts(&self) -> TokenCounts {
        TokenCounts { input: self.input_tokens, cache_read: self.cached_input_tokens, cache_write: self.cache_write_input_tokens, output: self.output_tokens, reasoning: self.reasoning_output_tokens }
    }
    fn valid(&self) -> bool { self.counts().valid() && self.total_tokens.zip(self.counts().total()).is_none_or(|(t, s)| t == s) }
    fn delta(&self, old: &Self) -> Option<TokenCounts> {
        let diff = |a: Option<u64>, b: Option<u64>| match (a, b) { (Some(a), Some(b)) => Some(Some(a.checked_sub(b)?)), _ => Some(None) };
        Some(TokenCounts {
            input: diff(self.input_tokens, old.input_tokens)?,
            cache_read: diff(self.cached_input_tokens, old.cached_input_tokens)?,
            cache_write: diff(self.cache_write_input_tokens, old.cache_write_input_tokens)?,
            output: diff(self.output_tokens, old.output_tokens)?,
            reasoning: diff(self.reasoning_output_tokens, old.reasoning_output_tokens)?,
        })
    }
}

#[derive(Default, Deserialize)]
struct Info { total_token_usage: Option<RawCounts>, last_token_usage: Option<RawCounts> }
#[derive(Default, Deserialize)]
struct Payload<'a> {
    #[serde(borrow)] id: Option<Cow<'a, str>>, #[serde(borrow)] model: Option<Cow<'a, str>>,
    #[serde(borrow)] to_model: Option<Cow<'a, str>>, #[serde(rename = "type", borrow)] kind: Option<Cow<'a, str>>,
    info: Option<Info>, #[serde(borrow)] forked_from_id: Option<Cow<'a, str>>,
}
#[derive(Deserialize)]
struct Record<'a> {
    #[serde(rename = "type", borrow)] kind: Cow<'a, str>,
    #[serde(borrow)] timestamp: Option<Cow<'a, str>>,
    #[serde(default, borrow)] payload: Payload<'a>,
}

#[derive(Default)]
struct Cursor {
    offset: u64, pending: Vec<u8>, discarding: bool,
    prefix: Option<(usize, u64)>, boundary: Option<(usize, u64)>,
    created: Option<SystemTime>, modified: Option<SystemTime>, priority: Option<SystemTime>,
    session: Option<String>, model: Option<String>, previous: Option<RawCounts>,
    inherited: bool, partial: bool, caught_up: bool,
}
impl Cursor {
    fn set_model(&mut self, model: Option<String>) {
        self.model = model.filter(|m| !m.is_empty() && m.len() <= 96 && !m.chars().any(char::is_control));
    }
}

pub struct TokenReader {
    provider: ProviderId, roots: Vec<PathBuf>, resolver: Option<Box<dyn Fn() -> Vec<PathBuf> + Send>>, queue: VecDeque<PathBuf>, directory: Option<ReadDir>,
    files: BTreeMap<PathBuf, Cursor>, ledger: TokenLedger,
    discovered: bool, limited: bool, discovery_error: bool,
    last_discovery: DateTime<Local>, file_turn: usize, coverage_gap: Option<NaiveDate>,
}

impl TokenReader {
    pub fn new(root: PathBuf) -> Self { Self::for_provider(ProviderId::Codex, root) }
    pub fn for_provider(provider: ProviderId, root: PathBuf) -> Self { Self::for_roots(provider, vec![root]) }
    pub fn for_roots(provider: ProviderId, roots: Vec<PathBuf>) -> Self {
        Self {
            provider, queue: roots.iter().cloned().collect(), roots, resolver: None, directory: None, files: BTreeMap::new(),
            ledger: TokenLedger::default(), discovered: false, limited: false, discovery_error: false,
            last_discovery: Local::now(), file_turn: 0, coverage_gap: None,
        }
    }

    pub fn with_resolver(mut self, resolver: Box<dyn Fn() -> Vec<PathBuf> + Send>) -> Self { self.resolver = Some(resolver); self }

    pub fn scan(&mut self, now: DateTime<Local>) {
        let elapsed = (now - self.last_discovery).num_seconds();
        if self.discovered && !(0..DISCOVERY_SECONDS).contains(&elapsed) {
            if let Some(resolve) = &self.resolver { let r = resolve(); if !r.is_empty() { self.roots = r; } }
            self.queue.extend(self.roots.iter().cloned());
            self.discovered = false; self.discovery_error = false; self.limited = false;
        }
        self.discover(now);
        let total = self.files.len();
        let mut hot_refs: Vec<(Option<SystemTime>, &PathBuf)> = Vec::with_capacity(HOT_FILES_PER_PASS + 1);
        for (p, c) in &self.files {
            let e = (c.priority, p);
            let pos = hot_refs.partition_point(|x| x.0.cmp(&e.0).then_with(|| x.1.cmp(e.1)) == std::cmp::Ordering::Greater);
            if pos < HOT_FILES_PER_PASS { hot_refs.insert(pos, e); if hot_refs.len() > HOT_FILES_PER_PASS { hot_refs.pop(); } }
        }
        let mut hot: Vec<PathBuf> = hot_refs.into_iter().map(|(_, p)| p.clone()).collect();
        let turn = if total > 0 { self.file_turn % total } else { 0 };
        let bg_paths: Vec<PathBuf> = self.files.keys().skip(turn).chain(self.files.keys().take(turn)).take(total.min(FILES_PER_PASS)).cloned().collect();
        let mut pending_bytes = self.files.values().map(|c| c.pending.capacity()).sum();
        let (mut hot_budget, mut hot_done) = (HOT_READ_BUDGET, 0);
        for p in &hot {
            if hot_budget == 0 { break; }
            self.visit(p, &mut hot_budget, &mut pending_bytes, now);
            hot_done += 1;
        }
        hot.truncate(hot_done);
        let (mut budget, mut attempted) = (READ_BUDGET - HOT_READ_BUDGET, 0);
        for p in bg_paths.iter().take(total.min(FILES_PER_PASS - hot.len())) {
            if budget == 0 { break; }
            if !hot.contains(p) { self.visit(p, &mut budget, &mut pending_bytes, now); }
            attempted += 1;
        }
        if total > 0 { self.file_turn = (self.file_turn + attempted) % total; }
        let oldest = retention_start(now);
        self.ledger.prune(oldest);
        if self.coverage_gap.is_some_and(|d| d < oldest) { self.coverage_gap = None; }
    }

    fn visit(&mut self, path: &PathBuf, budget: &mut usize, pending_bytes: &mut usize, now: DateTime<Local>) {
        if *budget == 0 { return; }
        let Some(cursor) = self.files.get_mut(path) else { return; };
        let allowance = (*budget).min(FILE_READ_BUDGET);
        let mut remaining = allowance;
        let res = read_file(path, &path.to_string_lossy(), cursor, &mut self.ledger, &mut remaining, pending_bytes, now, self.provider);
        *budget -= allowance - remaining;
        if let Err(err) = res {
            if err.kind() == std::io::ErrorKind::NotFound {
                if cursor.partial || !cursor.caught_up || !cursor.pending.is_empty() || cursor.discarding {
                    let d = now.date_naive();
                    self.coverage_gap = Some(self.coverage_gap.map_or(d, |o| o.max(d)));
                }
                *pending_bytes -= cursor.pending.capacity();
                self.files.remove(path);
            } else { cursor.partial = true; cursor.caught_up = true; }
        }
    }

    fn discover(&mut self, now: DateTime<Local>) {
        for _ in 0..DISCOVERY_ENTRIES {
            if self.directory.is_none() {
                let Some(dir) = self.queue.pop_front() else { self.discovered = true; self.last_discovery = now; break; };
                match fs::read_dir(&dir) {
                    Ok(e) => self.directory = Some(e),
                    Err(e) => { if e.kind() != std::io::ErrorKind::NotFound { self.discovery_error = true; } continue; }
                }
            }
            let Some(entry) = self.directory.as_mut().and_then(Iterator::next) else { self.directory = None; continue; };
            let Ok(entry) = entry else { self.discovery_error = true; continue; };
            let Ok(kind) = entry.file_type() else { self.discovery_error = true; continue; };
            if kind.is_symlink() { continue; }
            let path = entry.path();
            if self.provider == ProviderId::Agy && !agy_source_path(&self.roots, &path, kind.is_dir()) { continue; }
            if kind.is_dir() {
                if self.queue.len() < MAX_FILES { self.queue.push_back(path); } else { self.limited = true; }
            } else if kind.is_file() && path.extension().is_some_and(|e| e == "jsonl") {
                if self.provider == ProviderId::Grok && entry.file_name() != "updates.jsonl" { continue; }
                let priority = entry.metadata().ok().and_then(|m| m.modified().ok());
                if let Some(c) = self.files.get_mut(&path) { c.priority = priority; }
                else if self.files.len() < MAX_FILES { self.files.insert(path, Cursor { priority, ..Default::default() }); }
                else { self.limited = true; }
            }
        }
    }

    pub fn summary(&self, now: DateTime<Local>, windows: &[crate::domain::types::UsageWindow]) -> TokenUsageSnapshot {
        let status = if self.discovery_error && self.files.is_empty() { TokenUsageStatus::Unavailable }
            else if !self.discovered || self.files.values().any(|f| !f.caught_up || !f.pending.is_empty()) { TokenUsageStatus::Loading }
            else if self.limited || self.discovery_error || self.files.values().any(|f| f.partial)
                || self.coverage_gap.is_some_and(|d| d >= retention_start(now)) { TokenUsageStatus::Partial }
            else { TokenUsageStatus::Ready };
        self.ledger.summarize(now, status, windows)
    }
}

#[allow(clippy::too_many_arguments)]
fn read_file(path: &Path, owner: &str, c: &mut Cursor, ledger: &mut TokenLedger, budget: &mut usize, pending_bytes: &mut usize, now: DateTime<Local>, provider: ProviderId) -> std::io::Result<()> {
    let lm = fs::symlink_metadata(path)?;
    if lm.file_type().is_symlink() { return Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied)); }
    if c.caught_up && c.prefix.is_some() && c.offset == lm.len() && c.modified == lm.modified().ok() && c.created == lm.created().ok() {
        return Ok(());
    }
    let mut file = fs::File::open(path)?;
    let meta = file.metadata()?;
    let mut sample = [0; PREFIX_BYTES];
    let plen = (meta.len() as usize).min(PREFIX_BYTES);
    file.read_exact(&mut sample[..plen])?;
    let prefix = fingerprint(&sample[..plen]);
    let prefix_changed = c.prefix.is_some_and(|(len, prev)| len > plen || fingerprint(&sample[..len]) != prev);
    let mut boundary_changed = false;
    if let Some((len, prev)) = c.boundary.filter(|_| c.offset <= meta.len()) {
        file.seek(SeekFrom::Start(c.offset - len as u64))?;
        file.read_exact(&mut sample[..len])?;
        boundary_changed = fingerprint(&sample[..len]) != prev;
    }
    let changed = boundary_changed || c.offset > meta.len() || prefix_changed || c.created != meta.created().ok()
        || (c.offset > 0 && c.offset == meta.len() && c.modified != meta.modified().ok());
    if changed {
        ledger.remove_owner(owner);
        *pending_bytes -= c.pending.capacity();
        *c = Cursor { priority: meta.modified().ok(), ..Default::default() };
    }
    c.prefix = Some((plen, prefix)); c.created = meta.created().ok(); c.modified = meta.modified().ok(); c.priority = c.modified;
    let take = (*budget).min(meta.len().saturating_sub(c.offset) as usize);
    let mut rem = take;
    if rem > 0 {
        file.seek(SeekFrom::Start(c.offset))?;
        let scope = if provider == ProviderId::Codex { "" } else { path.ancestors().nth(3).and_then(|p| p.file_name()).and_then(|n| n.to_str()).unwrap_or("") };
        let mut buf = [0u8; CHUNK_BYTES];
        while rem > 0 {
            let n = file.read(&mut buf[..rem.min(CHUNK_BYTES)])?;
            if n == 0 { break; }
            c.offset += n as u64; *budget -= n; rem -= n;
            let mut slice = &buf[..n];
            while !slice.is_empty() {
                if let Some(nl) = slice.iter().position(|&b| b == b'\n') {
                    let seg = &slice[..nl]; slice = &slice[nl + 1..];
                    if !c.discarding {
                        if c.pending.is_empty() {
                            if seg.len() > MAX_LINE { c.partial = true; } else { ingest_line(provider, seg, scope, owner, c, ledger, now); }
                        } else if append_pending(c, seg, pending_bytes) {
                            let line = std::mem::take(&mut c.pending);
                            *pending_bytes -= line.capacity();
                            ingest_line(provider, &line, scope, owner, c, ledger, now);
                        }
                    }
                    c.discarding = false;
                } else {
                    if !c.discarding { append_pending(c, slice, pending_bytes); }
                    break;
                }
            }
        }
    }
    c.caught_up = c.offset >= meta.len();
    if take > 0 || changed || c.boundary.is_none() {
        let len = (c.offset as usize).min(PREFIX_BYTES);
        file.seek(SeekFrom::Start(c.offset - len as u64))?;
        file.read_exact(&mut sample[..len])?;
        c.boundary = Some((len, fingerprint(&sample[..len])));
    }
    Ok(())
}

fn ingest_line(provider: ProviderId, line: &[u8], scope: &str, owner: &str, c: &mut Cursor, ledger: &mut TokenLedger, now: DateTime<Local>) {
    if provider == ProviderId::Codex { ingest_codex(line, owner, c, ledger, now); }
    else if super::recorded::ingest(provider, line, scope, owner, ledger, now).is_err() { c.partial = true; }
}

fn append_pending(c: &mut Cursor, segment: &[u8], pending_bytes: &mut usize) -> bool {
    let drop_buf = |c: &mut Cursor, pb: &mut usize| { *pb -= c.pending.capacity(); c.pending = Vec::new(); c.discarding = true; c.partial = true; false };
    let needed = c.pending.len().saturating_add(segment.len());
    if needed > MAX_LINE { return drop_buf(c, pending_bytes); }
    if needed > c.pending.capacity() {
        let old = c.pending.capacity();
        let max_allowed = old.saturating_add(MAX_PENDING_BYTES.saturating_sub(*pending_bytes));
        if needed > max_allowed { return drop_buf(c, pending_bytes); }
        let target = needed.max(old.saturating_mul(2)).clamp(CHUNK_BYTES, MAX_LINE).min(max_allowed);
        c.pending.reserve_exact(target - c.pending.len());
        *pending_bytes += c.pending.capacity() - old;
        if *pending_bytes > MAX_PENDING_BYTES { return drop_buf(c, pending_bytes); }
    }
    c.pending.extend_from_slice(segment);
    true
}

fn fingerprint(bytes: &[u8]) -> u64 { let mut h = DefaultHasher::new(); bytes.hash(&mut h); h.finish() }

fn agy_source_path(roots: &[PathBuf], path: &Path, dir: bool) -> bool {
    let Some(rel) = roots.iter().find_map(|r| path.strip_prefix(r).ok()) else { return false; };
    let parts: Vec<_> = rel.components().map(|c| c.as_os_str()).collect();
    if parts.is_empty() || !parts[0].to_string_lossy().starts_with("antigravity") { return false; }
    match parts.len() {
        1 => dir,
        2 => dir && parts[1] == "brain",
        3 => dir && parts[1] == "brain",
        4 => dir && parts[1] == "brain" && parts[3] == ".system_generated",
        5 => dir && parts[1] == "brain" && parts[3] == ".system_generated" && parts[4] == "logs",
        6 => !dir && parts[1] == "brain" && parts[3] == ".system_generated" && parts[4] == "logs"
            && (parts[5] == "transcript.jsonl" || parts[5] == "tokenusage-models.jsonl"),
        _ => false,
    }
}

fn valid_session_id(id: &str) -> bool { id.len() <= 128 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') }

fn ingest_codex(line: &[u8], owner: &str, c: &mut Cursor, ledger: &mut TokenLedger, now: DateTime<Local>) {
    if line.iter().all(u8::is_ascii_whitespace) { return; }
    let Ok(rec) = serde_json::from_slice::<Record>(line) else { c.partial = true; return; };
    let p = rec.payload;
    match rec.kind.as_ref() {
        "session_meta" => {
            c.session = p.id.filter(|id| valid_session_id(id)).map(Cow::into_owned);
            if let (Some(s), Some(parent)) = (&c.session, p.forked_from_id.filter(|id| valid_session_id(id))) {
                ledger.register_lineage(s, parent.as_ref());
                c.inherited = true;
            }
        }
        "turn_context" => c.set_model(p.model.map(Cow::into_owned)),
        "response_item" if p.model.is_some() => c.set_model(p.model.map(Cow::into_owned)),
        "event_msg" if p.kind.as_deref() == Some("model_reroute") => c.set_model(p.to_model.map(Cow::into_owned)),
        "event_msg" if p.kind.as_deref() == Some("token_count") => {
            let Some(info) = p.info else { return; };
            let (Some(total), Some(at)) = (
                info.total_token_usage,
                rec.timestamp.as_deref().and_then(|s| DateTime::parse_from_rfc3339(s).ok()).map(|d| d.with_timezone(&Local)),
            ) else { c.partial = true; return; };
            if !total.valid() { c.partial = true; return; }
            let prev = c.previous.replace(total.clone());
            if prev.as_ref() == Some(&total) { return; }
            let counts = match prev {
                Some(pr) if pr.valid() => total.delta(&pr),
                _ if !c.inherited && info.last_token_usage.as_ref() == Some(&total) => Some(total.counts()),
                _ => None,
            };
            let (Some(counts), Some(session)) = (counts.filter(TokenCounts::valid), &c.session) else { c.partial = true; return; };
            if at.date_naive() >= retention_start(now) {
                ledger.upsert(owner, &format!("{session}:{}:{total:?}", at.to_rfc3339()), at, c.model.clone(), counts);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use serde_json::json;
    use std::io::Write;

    fn now() -> DateTime<Local> { Local.with_ymd_and_hms(2026, 10, 18, 12, 0, 0).unwrap() }
    fn meta(id: &str) -> String { format!("{}\n", json!({"type":"session_meta","payload":{"id":id}})) }
    fn ctx(m: &str) -> String { format!("{}\n", json!({"type":"turn_context","payload":{"model":m}})) }
    fn ev(i: u64, o: u64) -> String {
        format!("{}\n", json!({"timestamp":now().to_rfc3339(),"type":"event_msg","payload":{"type":"token_count","info":{
            "total_token_usage":{"input_tokens":i,"cached_input_tokens":0,"output_tokens":o,"total_tokens":i+o},
            "last_token_usage":{"input_tokens":100,"cached_input_tokens":0,"output_tokens":20,"total_tokens":120}}}}))
    }
    fn settle(r: &mut TokenReader) -> TokenUsageSnapshot { for _ in 0..30 { r.scan(now()); } r.summary(now(), &[]) }

    #[test]
    fn agy_sources_skip_full_mirror_and_enrich_from_sidecar() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("antigravity-cli/brain/conv/.system_generated/logs");
        fs::create_dir_all(&logs).unwrap();
        let mut r = json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","step_index":1,"created_at":now().to_rfc3339(),"input_tokens":20,"cache_read_tokens":80,"output_tokens":10});
        let s1 = format!("{r}\n");
        r["step_index"] = json!(2);
        fs::write(logs.join("transcript.jsonl"), format!("{s1}{r}\n")).unwrap();
        fs::write(logs.join("transcript_full.jsonl"), &s1).unwrap();
        r["model_name"] = json!("gemini-test");
        fs::write(logs.join("tokenusage-models.jsonl"), format!("{r}\n{r}\n")).unwrap();
        let mut reader = TokenReader::for_provider(ProviderId::Agy, dir.path().into());
        let res = settle(&mut reader);
        assert_eq!((res.today.totals.total(), res.today.models.len(), reader.files.len()), (Some(220), 2, 2));
        assert!(res.today.models.iter().any(|m| m.model.as_deref() == Some("gemini-test")));
        assert!(res.today.models.iter().any(|m| m.model.is_none()));
    }

    #[test]
    fn incremental_append_rewrite_reroute_and_fork_dedup() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s.jsonl");
        let reroute = format!("{}\n", json!({"type":"event_msg","payload":{"type":"model_reroute","to_model":"actual"}}));
        fs::write(&p, meta("s") + &ctx("req") + &reroute + &ev(100, 20)).unwrap();
        let mut r = TokenReader::new(dir.path().into());
        let res = settle(&mut r);
        assert_eq!((res.today.totals.total(), res.today.models[0].model.as_deref()), (Some(120), Some("actual")));

        let second = ev(250, 40);
        let (a, b) = second.split_at(second.len() / 2);
        let mut f = fs::OpenOptions::new().append(true).open(&p).unwrap();
        f.write_all(a.as_bytes()).unwrap();
        assert_eq!(settle(&mut r).today.totals.total(), Some(120));
        f.write_all(b.as_bytes()).unwrap();
        assert_eq!(settle(&mut r).today.totals.total(), Some(290));

        fs::write(&p, meta("s") + &ctx("bravo") + &ev(100, 20)).unwrap();
        fs::File::options().write(true).open(&p).unwrap().set_modified(SystemTime::UNIX_EPOCH).unwrap();
        assert_eq!(settle(&mut r).today.models[0].model.as_deref(), Some("bravo"));

        let d2 = tempfile::tempdir().unwrap();
        let hist = ctx("a") + &ev(100, 20) + &ev(200, 40);
        fs::write(d2.path().join("p.jsonl"), meta("p") + &hist).unwrap();
        let fmeta = format!("{}\n", json!({"type":"session_meta","payload":{"id":"f","forked_from_id":"p"}}));
        fs::write(d2.path().join("f.jsonl"), fmeta + &hist + &ev(300, 60)).unwrap();
        assert_eq!(settle(&mut TokenReader::new(d2.path().into())).today.totals.total(), Some(360));
    }

    #[test]
    fn memory_bounds_missing_files_privacy_and_hot_priority() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s.jsonl");
        let marker = "sensitive-marker";
        fs::write(&p, meta("s") + &format!("{}\n", json!({"type":"response_item","payload":{"content":marker}})) + &ev(100, 20)).unwrap();
        let mut r = TokenReader::new(dir.path().into());
        settle(&mut r);
        let c = r.files.values().next().unwrap();
        assert!(!format!("{:?}{:?}{:?}", c.prefix, c.boundary, c.pending).contains(marker));
        fs::remove_file(&p).unwrap();
        r.scan(now());
        assert!(r.files.is_empty() && r.summary(now(), &[]).today.totals.total() == Some(120));

        let d2 = tempfile::tempdir().unwrap();
        for i in 0..12 { fs::write(d2.path().join(format!("{i}.jsonl")), vec![b'x'; MAX_LINE]).unwrap(); }
        let mut r2 = TokenReader::new(d2.path().into());
        for _ in 0..4 { r2.scan(now()); }
        assert!(r2.files.values().map(|c| c.pending.capacity()).sum::<usize>() <= READ_BUDGET);
        assert!(r2.files.values().any(|c| c.partial));

        let d3 = tempfile::tempdir().unwrap();
        for i in 0..8 {
            let ap = d3.path().join(format!("archive-{i:02}.jsonl"));
            fs::write(&ap, vec![b'\n'; FILE_READ_BUDGET + 1]).unwrap();
            fs::File::options().write(true).open(ap).unwrap().set_modified(SystemTime::UNIX_EPOCH).unwrap();
        }
        let recent = d3.path().join("z-current.jsonl");
        fs::write(&recent, meta("cur") + &ev(100, 20)).unwrap();
        let mut r3 = TokenReader::new(d3.path().into());
        r3.scan(now());
        assert_eq!(r3.summary(now(), &[]).today.totals.total(), Some(120));
        assert!(r3.files[&recent].caught_up && r3.files.values().any(|c| !c.caught_up));

        let d4 = tempfile::tempdir().unwrap();
        let fp = d4.path().join("f.jsonl");
        let scan_at = now();
        let ev_at = scan_at + chrono::Duration::milliseconds(100);
        fs::write(&fp, meta("s") + &ev(100, 20).replace(&now().to_rfc3339(), &ev_at.to_rfc3339())).unwrap();
        let mut r4 = TokenReader::new(d4.path().into());
        r4.scan(scan_at);
        assert_eq!(r4.summary(scan_at, &[]).today.totals.total(), None);
        let later = scan_at + chrono::Duration::seconds(1);
        r4.scan(later);
        assert_eq!(r4.summary(later, &[]).today.totals.total(), Some(120));
    }
}
