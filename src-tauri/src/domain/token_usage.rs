use super::types::{UsageWindow, WindowKind};
use chrono::{DateTime, Datelike, Local, NaiveDate};
use serde::{Deserialize, Serialize};
use std::{borrow::Cow, cell::RefCell, collections::{BTreeMap, HashSet}};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenUsageStatus { Loading, Ready, Partial, Unavailable }

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenCounts {
    pub input: Option<u64>, pub cache_read: Option<u64>, pub cache_write: Option<u64>,
    pub output: Option<u64>, pub reasoning: Option<u64>,
}
impl TokenCounts {
    pub fn total(&self) -> Option<u64> { self.input?.checked_add(self.output?) }
    pub fn valid(&self) -> bool {
        self.input.zip(self.cache_read).is_none_or(|(i, c)| c <= i)
            && self.output.zip(self.reasoning).is_none_or(|(o, r)| r <= o)
            && self.input.zip(self.output).is_none_or(|(i, o)| i.checked_add(o).is_some())
    }
    pub fn add(&mut self, other: &Self) -> bool {
        let mut ok = true;
        for (a, b) in [(&mut self.input, other.input), (&mut self.cache_read, other.cache_read),
            (&mut self.cache_write, other.cache_write), (&mut self.output, other.output), (&mut self.reasoning, other.reasoning)] {
            let next = a.zip(b).and_then(|(x, y)| x.checked_add(y));
            if a.is_some() && b.is_some() && next.is_none() { ok = false; }
            *a = next;
        }
        if self.input.zip(self.output).is_some_and(|(i, o)| i.checked_add(o).is_none()) {
            ok = false;
        }
        ok
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelTokenUsage { pub model: Option<String>, pub counts: TokenCounts }
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TokenPeriod { pub models: Vec<ModelTokenUsage>, pub totals: TokenCounts }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DailyTokenUsage { pub date: NaiveDate, pub totals: TokenCounts }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TokenWindowUsage {
    pub kind: WindowKind, pub resets_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub label: Option<String>,
    pub usage: TokenPeriod,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TokenUsageSnapshot {
    pub source: String, pub as_of: String, pub status: TokenUsageStatus,
    pub today: TokenPeriod, #[serde(default)] pub yesterday: TokenPeriod,
    pub week: TokenPeriod, pub month: TokenPeriod,
    #[serde(default)] pub daily: Vec<DailyTokenUsage>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")] pub windows: Vec<TokenWindowUsage>,
}

#[derive(Clone, PartialEq)]
struct Contribution {
    key: String, event: Option<String>, at: DateTime<Local>,
    date: NaiveDate, model: Option<String>, counts: TokenCounts,
}

const MAX_RETAINED_RECORDS: usize = 100_000;
const MAX_LINEAGE_DEPTH: usize = 64;
pub fn recent_30d_start(now: DateTime<Local>) -> NaiveDate { now.date_naive() - chrono::Duration::days(29) }
pub fn week_start(now: DateTime<Local>) -> NaiveDate {
    now.date_naive() - chrono::Duration::days(now.weekday().num_days_from_monday() as i64)
}
pub fn retention_start(now: DateTime<Local>) -> NaiveDate { recent_30d_start(now) }

fn starts_with_ci(s: &str, p: &str) -> bool { s.len() >= p.len() && s.as_bytes()[..p.len()].eq_ignore_ascii_case(p.as_bytes()) }
fn contains_ci(h: &str, n: &str) -> bool { n.is_empty() || h.as_bytes().windows(n.len()).any(|w| w.eq_ignore_ascii_case(n.as_bytes())) }

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModelFilter { Any, Gemini, Argon, ClaudeOrGpt, ClaudeOpus, ClaudeSonnet, Reject }

#[derive(Clone, PartialEq)]
struct RecordedWindow {
    kind: WindowKind, reset: DateTime<Local>, start: DateTime<Local>,
    group: Option<String>, label: Option<String>, filter: ModelFilter,
}
impl RecordedWindow {
    fn new(kind: WindowKind, reset: DateTime<Local>, start: DateTime<Local>, group: Option<String>, label: Option<String>) -> Self {
        let filter = match group.as_deref() {
            Some(g) if g.eq_ignore_ascii_case("gemini") => ModelFilter::Gemini,
            Some(g) if g.eq_ignore_ascii_case("argon") => ModelFilter::Argon,
            Some(g) if g.eq_ignore_ascii_case("claude") || g.eq_ignore_ascii_case("claude/gpt") || g.eq_ignore_ascii_case("claude and gpt") => ModelFilter::ClaudeOrGpt,
            Some(_) => ModelFilter::Reject,
            None => match label.as_deref() {
                Some(l) if starts_with_ci(l, "opus ") => ModelFilter::ClaudeOpus,
                Some(l) if starts_with_ci(l, "sonnet ") => ModelFilter::ClaudeSonnet,
                _ => ModelFilter::Any,
            },
        };
        Self { kind, reset, start, group, label, filter }
    }
    fn matches_model(&self, model: Option<&str>) -> bool {
        let m = model.unwrap_or("");
        match self.filter {
            ModelFilter::Any => true,
            ModelFilter::Reject => false,
            ModelFilter::Gemini => starts_with_ci(m, "gemini-") && !contains_ci(m, "argon"),
            ModelFilter::Argon => contains_ci(m, "argon"),
            ModelFilter::ClaudeOrGpt => starts_with_ci(m, "claude-") || starts_with_ci(m, "gpt-"),
            ModelFilter::ClaudeOpus => starts_with_ci(m, "claude-") && contains_ci(m, "opus"),
            ModelFilter::ClaudeSonnet => starts_with_ci(m, "claude-") && contains_ci(m, "sonnet"),
        }
    }
}

struct SummaryCache {
    revision: u64, at: DateTime<Local>, next_record: Option<DateTime<Local>>,
    status: TokenUsageStatus, windows: Vec<RecordedWindow>, snapshot: TokenUsageSnapshot,
}

pub struct TokenLedger {
    files: BTreeMap<String, BTreeMap<String, Contribution>>,
    lineage: BTreeMap<String, String>,
    records: usize, event_records: usize, limit: usize,
    excluded_through: Option<NaiveDate>, revision: u64,
    pruned_through: Option<NaiveDate>, summary_cache: RefCell<Option<SummaryCache>>,
}
impl Default for TokenLedger {
    fn default() -> Self {
        Self {
            files: BTreeMap::new(), lineage: BTreeMap::new(), records: 0, event_records: 0,
            limit: MAX_RETAINED_RECORDS, excluded_through: None, revision: 0,
            pruned_through: None, summary_cache: RefCell::new(None),
        }
    }
}

impl TokenLedger {
    pub fn remove_owner(&mut self, owner: &str) {
        if let Some(rows) = self.files.remove(owner) {
            self.records -= rows.len();
            self.event_records -= rows.values().filter(|r| r.event.is_some()).count();
            self.revision = self.revision.wrapping_add(1);
        }
    }
    pub fn register_lineage(&mut self, session: &str, parent: &str) {
        if session != parent
            && (self.lineage.contains_key(session) || self.lineage.len() < MAX_RETAINED_RECORDS)
            && self.lineage.get(session).is_none_or(|o| o != parent)
        {
            self.lineage.insert(session.into(), parent.into());
            self.revision = self.revision.wrapping_add(1);
        }
    }
    fn logical_key<'a>(&self, key: &'a str) -> Cow<'a, str> {
        let Some((session, rest)) = (!self.lineage.is_empty()).then(|| key.split_once(':')).flatten() else { return Cow::Borrowed(key); };
        let Some(mut root) = self.lineage.get(session).map(String::as_str) else { return Cow::Borrowed(key); };
        let mut seen = vec![session];
        for _ in 1..MAX_LINEAGE_DEPTH {
            if let Some(pos) = seen.iter().position(|&s| s == root) {
                root = *seen[pos..].iter().min().unwrap_or(&root);
                break;
            }
            seen.push(root);
            let Some(p) = self.lineage.get(root) else { break; };
            root = p.as_str();
        }
        Cow::Owned(format!("{root}:{rest}"))
    }
    pub fn upsert(&mut self, owner: &str, key: &str, at: DateTime<Local>, model: Option<String>, counts: TokenCounts) {
        self.upsert_inner(owner, key, None, at, model, counts);
    }
    fn upsert_inner(&mut self, owner: &str, key: &str, event: Option<&str>, at: DateTime<Local>, model: Option<String>, counts: TokenCounts) {
        let date = at.date_naive();
        if self.pruned_through.is_some_and(|p| date < p) {
            self.pruned_through = None;
        }
        if let Some(existing) = self.files.get_mut(owner).and_then(|r| r.get_mut(key)) {
            if existing.at != at || existing.model != model || existing.counts != counts || existing.event.as_deref() != event {
                self.event_records = self.event_records - usize::from(existing.event.is_some()) + usize::from(event.is_some());
                *existing = Contribution { key: key.into(), event: event.map(str::to_owned), at, date: at.date_naive(), model, counts };
                self.revision = self.revision.wrapping_add(1);
            }
            return;
        }
        if self.records >= self.limit {
            let date = at.date_naive();
            let next = Some(self.excluded_through.map_or(date, |o| o.max(date)));
            if self.excluded_through != next { self.excluded_through = next; self.revision = self.revision.wrapping_add(1); }
            return;
        }
        self.records += 1;
        self.event_records += usize::from(event.is_some());
        self.files.entry(owner.into()).or_default().insert(
            key.into(),
            Contribution { key: key.into(), event: event.map(str::to_owned), at, date: at.date_naive(), model, counts },
        );
        self.revision = self.revision.wrapping_add(1);
    }
    pub fn prune(&mut self, oldest: NaiveDate) {
        if self.excluded_through.is_some_and(|d| d < oldest) {
            self.excluded_through = None;
            self.revision = self.revision.wrapping_add(1);
        }
        if self.pruned_through.is_some_and(|p| oldest <= p) { return; }
        self.pruned_through = Some(oldest);
        let mut removed_events = 0usize;
        self.files.retain(|_, rows| {
            rows.retain(|_, r| { let keep = r.date >= oldest; if !keep && r.event.is_some() { removed_events += 1; } keep });
            !rows.is_empty()
        });
        self.event_records -= removed_events;
        let prev = self.records;
        self.records = self.files.values().map(BTreeMap::len).sum();
        if prev != self.records { self.revision = self.revision.wrapping_add(1); }
    }
    pub fn replace_event(&mut self, owner: &str, event: &str, at: DateTime<Local>, rows: Vec<(Option<String>, TokenCounts)>) {
        let prefix = format!("{event}:");
        if let Some(existing) = self.files.get_mut(owner) {
            let keys: Vec<_> = existing.range(prefix.clone()..).take_while(|(k, _)| k.starts_with(&prefix)).map(|(k, _)| k.clone()).collect();
            if !keys.is_empty() {
                self.records -= keys.len();
                self.revision = self.revision.wrapping_add(1);
                for k in keys {
                    if existing.remove(&k).is_some_and(|o| o.event.is_some()) { self.event_records -= 1; }
                }
            }
        }
        for (model, counts) in rows {
            let key = format!("{prefix}{}", model.as_deref().unwrap_or(""));
            self.upsert_inner(owner, &key, Some(event), at, model, counts);
        }
    }

    pub fn summarize(&self, now: DateTime<Local>, mut status: TokenUsageStatus, windows: &[UsageWindow]) -> TokenUsageSnapshot {
        let req_status = status;
        let (now_date, oldest, first_30d, first_week, yesterday_date) =
            (now.date_naive(), retention_start(now), recent_30d_start(now), week_start(now), now.date_naive() - chrono::Duration::days(1));
        let rec_windows: Vec<_> = windows.iter().filter_map(|w| {
            let dur = match w.kind { WindowKind::Rolling5h => chrono::Duration::hours(5), WindowKind::Weekly => chrono::Duration::weeks(1), _ => return None };
            let reset = DateTime::parse_from_rfc3339(w.resets_at.as_ref()?).ok()?.with_timezone(&Local);
            let start = reset.checked_sub_signed(dur)?;
            (reset > now && start <= now).then(|| RecordedWindow::new(w.kind, reset, start, w.group.clone(), w.label.clone()))
        }).collect();
        if let Some(c) = self.summary_cache.borrow().as_ref() {
            if c.revision == self.revision && c.status == status && c.at.date_naive() == now_date
                && now >= c.at && c.next_record.is_none_or(|at| now < at) && c.windows == rec_windows {
                let mut snap = c.snapshot.clone();
                snap.as_of = now.to_rfc3339();
                return snap;
            }
        }
        let event_owners: BTreeMap<&str, &str> = if self.event_records > 0 {
            let mut vers = BTreeMap::<&str, BTreeMap<&str, (DateTime<Local>, usize)>>::new();
            for (owner, rows) in &self.files {
                for r in rows.values() {
                    if let Some(ev) = r.event.as_deref().filter(|_| r.at <= now && r.date >= oldest) {
                        let v = vers.entry(ev).or_default().entry(owner.as_str()).or_insert((r.at, 0));
                        v.0 = v.0.max(r.at);
                        v.1 += usize::from(r.model.is_some());
                    }
                }
            }
            vers.into_iter().filter_map(|(ev, vs)| vs.into_iter().max_by_key(|(o, v)| (*v, *o)).map(|(o, _)| (ev, o))).collect()
        } else { BTreeMap::new() };

        let (mut today, mut yesterday, mut week, mut month) = (BTreeMap::new(), BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
        let mut daily: [Option<TokenCounts>; 30] = Default::default();
        let mut win_buckets: Vec<(RecordedWindow, BTreeMap<Option<&str>, TokenCounts>)> = rec_windows.iter().cloned().map(|w| (w, BTreeMap::new())).collect();
        let need_dedup = self.files.len() > 1 || !self.lineage.is_empty();
        let mut seen: HashSet<Cow<'_, str>> = if need_dedup { HashSet::with_capacity(self.records) } else { HashSet::new() };
        let mut next_record = None;

        for (owner, rows) in &self.files {
            for r in rows.values() {
                if r.at > now { next_record = Some(next_record.map_or(r.at, |a: DateTime<Local>| a.min(r.at))); continue; }
                let r_date = r.at.with_timezone(now.offset()).date_naive();
                if r_date < oldest { continue; }
                if !event_owners.is_empty() && r.event.as_deref().is_some_and(|e| event_owners.get(e).is_some_and(|s| *s != owner.as_str())) { continue; }
                if need_dedup && !seen.insert(self.logical_key(&r.key)) { continue; }
                if !r.counts.valid() { status = TokenUsageStatus::Partial; continue; }
                let m = r.model.as_deref();
                if r_date >= first_30d {
                    if !merge_map(&mut month, m, &r.counts) { status = TokenUsageStatus::Partial; }
                    let idx = (r_date - first_30d).num_days() as usize;
                    if idx < 30 && !merge_slot(&mut daily[idx], &r.counts) { status = TokenUsageStatus::Partial; }
                }
                if r_date == yesterday_date && !merge_map(&mut yesterday, m, &r.counts) { status = TokenUsageStatus::Partial; }
                if r_date >= first_week && !merge_map(&mut week, m, &r.counts) { status = TokenUsageStatus::Partial; }
                if r_date == now_date && !merge_map(&mut today, m, &r.counts) { status = TokenUsageStatus::Partial; }
                for (w, b) in &mut win_buckets {
                    if r.at >= w.start && w.matches_model(m) && !merge_map(b, m, &r.counts) { status = TokenUsageStatus::Partial; }
                }
            }
        }
        let (today, t_ok) = build_period(today);
        let (yesterday, y_ok) = build_period(yesterday);
        let (month, m_ok) = build_period(month);
        let (week, w_ok) = build_period(week);
        if !(t_ok && y_ok && m_ok && w_ok) { status = TokenUsageStatus::Partial; }
        let daily = daily.into_iter().enumerate().map(|(i, totals)| DailyTokenUsage {
            date: first_30d + chrono::Duration::days(i as i64), totals: totals.unwrap_or_default(),
        }).collect();
        if self.excluded_through.is_some_and(|d| d >= oldest) && status != TokenUsageStatus::Loading {
            status = TokenUsageStatus::Partial;
        }
        let windows = win_buckets.into_iter().map(|(w, b)| {
            let (usage, ok) = build_period(b);
            if !ok { status = TokenUsageStatus::Partial; }
            TokenWindowUsage { kind: w.kind, resets_at: w.reset.to_rfc3339(), group: w.group, label: w.label, usage }
        }).collect();
        let snapshot = TokenUsageSnapshot {
            source: "local_records".into(), as_of: now.to_rfc3339(), status, today, yesterday, week, month, daily, windows,
        };
        *self.summary_cache.borrow_mut() = Some(SummaryCache {
            revision: self.revision, at: now, next_record, status: req_status, windows: rec_windows, snapshot: snapshot.clone(),
        });
        snapshot
    }
}

fn merge_slot(slot: &mut Option<TokenCounts>, c: &TokenCounts) -> bool {
    match slot { Some(e) => e.add(c), None => { *slot = Some(c.clone()); true } }
}
fn merge_map<'a>(map: &mut BTreeMap<Option<&'a str>, TokenCounts>, model: Option<&'a str>, c: &TokenCounts) -> bool {
    match map.get_mut(&model) { Some(e) => e.add(c), None => { map.insert(model, c.clone()); true } }
}
fn build_period(map: BTreeMap<Option<&str>, TokenCounts>) -> (TokenPeriod, bool) {
    let mut models: Vec<_> = map.into_iter().map(|(m, counts)| ModelTokenUsage { model: m.map(str::to_owned), counts }).collect();
    models.sort_by(|a, b| b.counts.total().cmp(&a.counts.total()).then(a.model.cmp(&b.model)));
    let mut totals = models.first().map(|r| r.counts.clone()).unwrap_or_default();
    let valid = models.iter().skip(1).fold(true, |ok, r| ok & totals.add(&r.counts));
    (TokenPeriod { models, totals }, valid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::types::{SnapshotStatus, UsageUnit};
    use chrono::TimeZone;

    fn c(input: u64, read: u64, output: u64) -> TokenCounts {
        TokenCounts { input: Some(input), cache_read: Some(read), output: Some(output), ..Default::default() }
    }
    fn win(kind: WindowKind, reset: DateTime<Local>, group: Option<&str>, label: Option<&str>) -> UsageWindow {
        UsageWindow { group: group.map(Into::into), kind, used: 20., limit: Some(100.), unit: UsageUnit::Percent, resets_at: Some(reset.to_rfc3339()), used_percent: Some(20.), label: label.map(Into::into) }
    }

    #[test]
    fn calendar_boundaries_dedup_pruning_and_validation() {
        let now = Local.with_ymd_and_hms(2026, 11, 1, 12, 0, 0).unwrap();
        let mut l = TokenLedger::default();
        l.upsert("del", "old", now - chrono::Duration::days(40), None, c(10, 0, 1));
        l.upsert("a", "yday", now - chrono::Duration::days(1), None, c(100, 50, 20));
        l.upsert("a", "today", now, Some("m1".into()), c(200, 100, 40));
        l.upsert("copy", "today", now, Some("m1".into()), c(200, 100, 40));
        l.upsert("a", "mon", now - chrono::Duration::days(6), Some("m2".into()), c(10, 0, 1));
        l.upsert("a", "prev_sun", now - chrono::Duration::days(7), None, c(10, 0, 1));
        l.upsert("a", "future", now + chrono::Duration::days(1), None, c(900, 0, 10));
        l.prune(retention_start(now));
        assert!(!l.files.contains_key("del"));
        let s = l.summarize(now, TokenUsageStatus::Ready, &[]);
        assert_eq!(s.yesterday.totals.input, Some(100));
        assert_eq!(s.today.totals.total(), Some(240));
        assert_eq!(s.week.totals.total(), Some(371));
        assert_eq!(s.month.totals.input, Some(320));
        assert_eq!(s.daily.len(), 30);
        assert_eq!(s.daily[28].totals.input, Some(100));
        assert_eq!(s.daily[29].totals.input, Some(200));
        let later = l.summarize(now + chrono::Duration::days(2), TokenUsageStatus::Ready, &[]);
        assert_eq!(later.daily[28].totals.input, Some(900));
        assert_eq!(later.daily[29].totals.input, None);

        assert!(!c(1, 2, 0).valid());
        assert_eq!(c(u64::MAX, 0, 1).total(), None);
        let mut ov = c(u64::MAX, 0, 1);
        assert!(!ov.add(&c(1, 0, 1)) && ov.input.is_none());

        let old = serde_json::json!({"provider_id":"codex","display_name":"Codex","windows":[],"status":"auth_required","source":"unavailable","as_of":"2026-10-18T00:00:00Z","message":null,"primary_resets_at":null,"primary_used_percent":null});
        let snap: crate::domain::types::ProviderSnapshot = serde_json::from_value(old).unwrap();
        assert!(snap.token_usage.is_none() && snap.status == SnapshotStatus::AuthRequired);
    }

    #[test]
    fn cache_windows_family_filters_and_event_versions() {
        let now = Local.with_ymd_and_hms(2026, 10, 31, 12, 0, 0).unwrap();
        let mut l = TokenLedger::default();
        l.upsert("f", "cur", now, None, c(10, 0, 1));
        l.upsert("f", "fut", now + chrono::Duration::hours(1), None, c(20, 0, 2));
        assert_eq!(l.summarize(now, TokenUsageStatus::Ready, &[]).today.totals.total(), Some(11));
        let idle = l.summarize(now + chrono::Duration::seconds(5), TokenUsageStatus::Ready, &[]);
        assert_eq!(idle.today.totals.total(), Some(11));
        assert_eq!(l.summary_cache.borrow().as_ref().unwrap().at, now);
        assert_eq!(l.summarize(now + chrono::Duration::hours(1), TokenUsageStatus::Ready, &[]).today.totals.total(), Some(33));
        l.upsert("f", "cur", now, Some("x".into()), c(30, 0, 3));
        assert_eq!(l.summarize(now + chrono::Duration::hours(1), TokenUsageStatus::Ready, &[]).today.totals.total(), Some(55));
        assert_eq!(l.summarize(now + chrono::Duration::hours(12), TokenUsageStatus::Partial, &[]).status, TokenUsageStatus::Partial);

        let mut ws = vec![win(WindowKind::Rolling5h, now + chrono::Duration::hours(6), None, None)];
        assert!(l.summarize(now, TokenUsageStatus::Ready, &ws).windows.is_empty());
        assert_eq!(l.summarize(now + chrono::Duration::hours(1), TokenUsageStatus::Ready, &ws).windows.len(), 1);
        ws[0].resets_at = Some((now + chrono::Duration::hours(5)).to_rfc3339());
        assert!(l.summarize(now + chrono::Duration::hours(5), TokenUsageStatus::Ready, &ws).windows.is_empty());

        let mut fl = TokenLedger::default();
        for (m, n) in [(Some("claude-opus-4-7"), 100), (Some("claude-sonnet-4-6"), 200), (Some("gemini-3.6-pro"), 300), (Some("gemini-4-argon-high"), 500), (None, 400)] {
            fl.upsert("f", &format!("{m:?}"), now, m.map(String::from), c(n, 0, 0));
        }
        let d1 = now + chrono::Duration::days(1);
        let fws = vec![
            win(WindowKind::Weekly, d1, None, Some("Week")),
            win(WindowKind::Weekly, d1, None, Some("Opus week")),
            win(WindowKind::Weekly, d1, None, Some("Sonnet week")),
            win(WindowKind::Weekly, d1, Some("Gemini"), Some("Week")),
            win(WindowKind::Weekly, d1, Some("Claude"), Some("Week")),
            win(WindowKind::Weekly, d1, Some("Argon"), Some("Week")),
            win(WindowKind::Weekly, d1, Some("Unknown"), Some("Week")),
        ];
        let totals: Vec<_> = fl.summarize(now, TokenUsageStatus::Ready, &fws).windows.iter().map(|w| w.usage.totals.total()).collect();
        assert_eq!(totals, vec![Some(1500), Some(100), Some(200), Some(300), Some(300), Some(500), None]);

        let mut el = TokenLedger::default();
        el.replace_event("orig", "s:p", now, vec![(None, c(100, 0, 0))]);
        el.replace_event("copy", "s:p", now, vec![(Some("a".into()), c(60, 0, 0)), (Some("b".into()), c(40, 0, 0))]);
        let es = el.summarize(now, TokenUsageStatus::Ready, &[]);
        assert_eq!((es.today.totals.total(), es.today.models.len()), (Some(100), 2));
        el.replace_event("orig", "s:p", now + chrono::Duration::seconds(1), vec![(None, c(80, 0, 0))]);
        assert_eq!(el.summarize(now + chrono::Duration::seconds(1), TokenUsageStatus::Ready, &[]).today.totals.total(), Some(80));
    }

    #[test]
    fn retention_limit_and_exclusion_expiry() {
        let now = Local.with_ymd_and_hms(2026, 10, 18, 12, 0, 0).unwrap();
        let mut l = TokenLedger { limit: 2, ..Default::default() };
        for k in ["a", "b", "c"] { l.upsert("f", k, now, None, c(100, 0, 20)); }
        assert_eq!(l.records, 2);
        assert_eq!(l.summarize(now, TokenUsageStatus::Ready, &[]).status, TokenUsageStatus::Partial);
        l.remove_owner("f");
        assert_eq!(l.summarize(now, TokenUsageStatus::Ready, &[]).status, TokenUsageStatus::Partial);
        let fut = now + chrono::Duration::days(40);
        l.prune(retention_start(fut));
        assert_eq!(l.summarize(fut, TokenUsageStatus::Ready, &[]).status, TokenUsageStatus::Ready);
    }
}
