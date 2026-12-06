//! Recorded token metadata; independent of vendor quota and activity.
use super::types::{UsageWindow, WindowKind};
use chrono::{DateTime, Datelike, Local, NaiveDate};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};

#[derive(Default)]
struct FxHasher(u64);

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        const K: u64 = 0x517c_c1b7_2722_0a95;
        let mut h = self.0;
        while bytes.len() >= 8 {
            let word = u64::from_ne_bytes(bytes[..8].try_into().unwrap());
            h = (h.rotate_left(5) ^ word).wrapping_mul(K);
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            let word = u32::from_ne_bytes(bytes[..4].try_into().unwrap()) as u64;
            h = (h.rotate_left(5) ^ word).wrapping_mul(K);
            bytes = &bytes[4..];
        }
        for &b in bytes {
            h = (h.rotate_left(5) ^ u64::from(b)).wrapping_mul(K);
        }
        self.0 = h;
    }
}

type FxHashSet<T> = HashSet<T, BuildHasherDefault<FxHasher>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenUsageStatus {
    Loading,
    Ready,
    Partial,
    Unavailable,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenCounts {
    pub input: Option<u64>,
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
    pub output: Option<u64>,
    pub reasoning: Option<u64>,
}

impl TokenCounts {
    pub fn total(&self) -> Option<u64> {
        self.input?.checked_add(self.output?)
    }

    pub fn valid(&self) -> bool {
        self.input.zip(self.cache_read).is_none_or(|(i, c)| c <= i)
            && self.output.zip(self.reasoning).is_none_or(|(o, r)| r <= o)
            && self
                .input
                .zip(self.output)
                .is_none_or(|(i, o)| i.checked_add(o).is_some())
    }

    pub fn add(&mut self, other: &Self) -> bool {
        let mut valid = true;
        for (a, b) in [
            (&mut self.input, other.input),
            (&mut self.cache_read, other.cache_read),
            (&mut self.cache_write, other.cache_write),
            (&mut self.output, other.output),
            (&mut self.reasoning, other.reasoning),
        ] {
            let next = a.zip(b).and_then(|(x, y)| x.checked_add(y));
            if a.is_some() && b.is_some() && next.is_none() {
                valid = false;
            }
            *a = next;
        }
        valid
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelTokenUsage {
    pub model: Option<String>,
    pub counts: TokenCounts,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TokenPeriod {
    pub models: Vec<ModelTokenUsage>,
    pub totals: TokenCounts,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TokenUsageSnapshot {
    pub source: String,
    pub as_of: String,
    pub status: TokenUsageStatus,
    pub today: TokenPeriod,
    #[serde(default)]
    pub yesterday: TokenPeriod,
    pub week: TokenPeriod,
    pub month: TokenPeriod,
    #[serde(default)]
    pub daily: Vec<DailyTokenUsage>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<TokenWindowUsage>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DailyTokenUsage {
    pub date: NaiveDate,
    pub totals: TokenCounts,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TokenWindowUsage {
    pub kind: WindowKind,
    pub resets_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub usage: TokenPeriod,
}

#[derive(Clone, PartialEq)]
struct Contribution {
    key: String,
    event: Option<String>,
    at: DateTime<Local>,
    date: NaiveDate,
    model: Option<String>,
    counts: TokenCounts,
}

const MAX_RETAINED_RECORDS: usize = 100_000;
const MAX_LINEAGE_DEPTH: usize = 64;
pub fn recent_30d_start(now: DateTime<Local>) -> NaiveDate {
    now.date_naive() - chrono::Duration::days(29)
}
pub fn month_start(now: DateTime<Local>) -> NaiveDate {
    now.date_naive().with_day(1).expect("first day of month")
}
pub fn week_start(now: DateTime<Local>) -> NaiveDate {
    now.date_naive() - chrono::Duration::days(now.weekday().num_days_from_monday() as i64)
}
pub fn retention_start(now: DateTime<Local>) -> NaiveDate {
    recent_30d_start(now)
}

pub struct TokenLedger {
    files: BTreeMap<String, BTreeMap<String, Contribution>>,
    lineage: BTreeMap<String, String>,
    records: usize,
    event_records: usize,
    limit: usize,
    excluded_through: Option<NaiveDate>,
    revision: u64,
    pruned_through: Option<NaiveDate>,
    summary_cache: RefCell<Option<SummaryCache>>,
}

struct SummaryCache {
    revision: u64,
    at: DateTime<Local>,
    next_record: Option<DateTime<Local>>,
    status: TokenUsageStatus,
    windows: Vec<RecordedWindow>,
    snapshot: TokenUsageSnapshot,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModelFilter {
    Any,
    Gemini,
    Argon,
    ClaudeOrGpt,
    ClaudeOpus,
    ClaudeSonnet,
    Reject,
}

fn starts_with_ci(s: &str, prefix: &str) -> bool {
    s.len() >= prefix.len()
        && s.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

fn contains_ci(haystack: &str, needle: &str) -> bool {
    let n = needle.as_bytes();
    let h = haystack.as_bytes();
    if n.is_empty() {
        return true;
    }
    if h.len() < n.len() {
        return false;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

#[derive(Clone, PartialEq)]
struct RecordedWindow {
    kind: WindowKind,
    reset: DateTime<Local>,
    start: DateTime<Local>,
    group: Option<String>,
    label: Option<String>,
    filter: ModelFilter,
}
impl RecordedWindow {
    fn new(
        kind: WindowKind,
        reset: DateTime<Local>,
        start: DateTime<Local>,
        group: Option<String>,
        label: Option<String>,
    ) -> Self {
        let filter = match group.as_deref() {
            Some(g) if g.eq_ignore_ascii_case("gemini") => ModelFilter::Gemini,
            Some(g) if g.eq_ignore_ascii_case("argon") => ModelFilter::Argon,
            Some(g)
                if g.eq_ignore_ascii_case("claude")
                    || g.eq_ignore_ascii_case("claude/gpt")
                    || g.eq_ignore_ascii_case("claude and gpt") =>
            {
                ModelFilter::ClaudeOrGpt
            }
            Some(_) => ModelFilter::Reject,
            None => match label.as_deref() {
                Some(l) if starts_with_ci(l, "opus ") => ModelFilter::ClaudeOpus,
                Some(l) if starts_with_ci(l, "sonnet ") => ModelFilter::ClaudeSonnet,
                _ => ModelFilter::Any,
            },
        };
        Self {
            kind,
            reset,
            start,
            group,
            label,
            filter,
        }
    }

    #[inline]
    fn matches_model(&self, model: Option<&str>) -> bool {
        let m = model.unwrap_or("");
        match self.filter {
            ModelFilter::Any => true,
            ModelFilter::Reject => false,
            ModelFilter::Gemini => starts_with_ci(m, "gemini-") && !contains_ci(m, "argon"),
            ModelFilter::Argon => contains_ci(m, "argon"),
            ModelFilter::ClaudeOrGpt => {
                starts_with_ci(m, "claude-") || starts_with_ci(m, "gpt-")
            }
            ModelFilter::ClaudeOpus => starts_with_ci(m, "claude-") && contains_ci(m, "opus"),
            ModelFilter::ClaudeSonnet => starts_with_ci(m, "claude-") && contains_ci(m, "sonnet"),
        }
    }
}
impl Default for TokenLedger {
    fn default() -> Self {
        Self {
            files: BTreeMap::new(),
            lineage: BTreeMap::new(),
            records: 0,
            event_records: 0,
            limit: MAX_RETAINED_RECORDS,
            excluded_through: None,
            revision: 0,
            pruned_through: None,
            summary_cache: RefCell::new(None),
        }
    }
}

impl TokenLedger {
    pub fn remove_owner(&mut self, owner: &str) {
        if let Some(rows) = self.files.remove(owner) {
            self.records -= rows.len();
            if self.event_records > 0 {
                let removed_events = rows.values().filter(|r| r.event.is_some()).count();
                self.event_records -= removed_events;
            }
            self.revision = self.revision.wrapping_add(1);
        }
    }

    pub fn register_lineage(&mut self, session: &str, parent: &str) {
        if session != parent
            && self.lineage.len() < MAX_RETAINED_RECORDS
            && self.lineage.get(session).is_none_or(|old| old != parent)
        {
            self.lineage.insert(session.into(), parent.into());
            self.revision = self.revision.wrapping_add(1);
        }
    }

    #[inline]
    fn logical_key<'a>(&self, key: &'a str) -> Cow<'a, str> {
        if self.lineage.is_empty() {
            return Cow::Borrowed(key);
        }
        let Some((session, rest)) = key.split_once(':') else {
            return Cow::Borrowed(key);
        };
        let Some(first_parent) = self.lineage.get(session) else {
            return Cow::Borrowed(key);
        };
        let mut root = first_parent.as_str();
        let mut seen = Vec::with_capacity(4);
        seen.push(session);
        for _ in 1..MAX_LINEAGE_DEPTH {
            if seen.contains(&root) {
                break;
            }
            seen.push(root);
            let Some(parent) = self.lineage.get(root) else {
                break;
            };
            root = parent.as_str();
        }
        Cow::Owned(format!("{root}:{rest}"))
    }

    pub fn upsert(
        &mut self,
        owner: &str,
        key: &str,
        at: DateTime<Local>,
        model: Option<String>,
        counts: TokenCounts,
    ) {
        self.upsert_inner(owner, key, None, at, model, counts);
    }

    fn upsert_inner(
        &mut self,
        owner: &str,
        key: &str,
        event: Option<&str>,
        at: DateTime<Local>,
        model: Option<String>,
        counts: TokenCounts,
    ) {
        if let Some(rows) = self.files.get_mut(owner) {
            if let Some(existing) = rows.get_mut(key) {
                let changed = existing.at != at
                    || existing.model != model
                    || existing.counts != counts
                    || existing.event.as_deref() != event;
                if changed {
                    if existing.event.is_some() && event.is_none() {
                        self.event_records -= 1;
                    } else if existing.event.is_none() && event.is_some() {
                        self.event_records += 1;
                    }
                    existing.event = event.map(str::to_owned);
                    existing.at = at;
                    existing.date = at.date_naive();
                    existing.model = model;
                    existing.counts = counts;
                    self.revision = self.revision.wrapping_add(1);
                }
                return;
            }
            if self.records >= self.limit {
                self.record_exclusion(at);
                return;
            }
            self.records += 1;
            if event.is_some() {
                self.event_records += 1;
            }
            rows.insert(
                key.to_owned(),
                Contribution {
                    key: key.to_owned(),
                    event: event.map(str::to_owned),
                    at,
                    date: at.date_naive(),
                    model,
                    counts,
                },
            );
            self.revision = self.revision.wrapping_add(1);
            return;
        }
        if self.records >= self.limit {
            self.record_exclusion(at);
            return;
        }
        self.records += 1;
        if event.is_some() {
            self.event_records += 1;
        }
        let mut rows = BTreeMap::new();
        rows.insert(
            key.to_owned(),
            Contribution {
                key: key.to_owned(),
                event: event.map(str::to_owned),
                at,
                date: at.date_naive(),
                model,
                counts,
            },
        );
        self.files.insert(owner.to_owned(), rows);
        self.revision = self.revision.wrapping_add(1);
    }

    fn record_exclusion(&mut self, at: DateTime<Local>) {
        // Preserve missing coverage until its latest event date expires,
        // including future records; freeing a slot cannot recover a lost row.
        let date = at.date_naive();
        let excluded_through = Some(self.excluded_through.map_or(date, |old| old.max(date)));
        if self.excluded_through != excluded_through {
            self.excluded_through = excluded_through;
            self.revision = self.revision.wrapping_add(1);
        }
    }

    pub fn prune(&mut self, oldest: NaiveDate) {
        if self.excluded_through.is_some_and(|date| date < oldest) {
            self.excluded_through = None;
            self.revision = self.revision.wrapping_add(1);
        }
        if self
            .pruned_through
            .is_some_and(|previous| oldest <= previous)
        {
            return;
        }
        self.pruned_through = Some(oldest);
        let mut removed_events = 0usize;
        self.files.retain(|_, rows| {
            rows.retain(|_, r| {
                let keep = r.date >= oldest;
                if !keep && r.event.is_some() {
                    removed_events += 1;
                }
                keep
            });
            !rows.is_empty()
        });
        self.event_records -= removed_events;
        let previous = self.records;
        self.records = self.files.values().map(BTreeMap::len).sum();
        if previous != self.records {
            self.revision = self.revision.wrapping_add(1);
        }
    }

    /// A completed turn can be re-emitted with a corrected set of model rows.
    pub fn replace_event(&mut self, owner: &str, event: &str, at: DateTime<Local>, rows: Vec<(Option<String>, TokenCounts)>) {
        let prefix = format!("{event}:");
        if let Some(existing) = self.files.get_mut(owner) {
            let keys: Vec<_> = existing
                .range(prefix.clone()..)
                .take_while(|(key, _)| key.starts_with(&prefix))
                .map(|(key, _)| key.clone())
                .collect();
            if !keys.is_empty() {
                self.records -= keys.len();
                self.revision = self.revision.wrapping_add(1);
                for key in keys {
                    if let Some(old) = existing.remove(&key) {
                        if old.event.is_some() {
                            self.event_records -= 1;
                        }
                    }
                }
            }
        }
        for (model, counts) in rows {
            let key = format!("{prefix}{}", model.as_deref().unwrap_or(""));
            self.upsert_inner(owner, &key, Some(event), at, model, counts);
        }
    }

    pub fn summarize(
        &self,
        now: DateTime<Local>,
        mut status: TokenUsageStatus,
        windows: &[UsageWindow],
    ) -> TokenUsageSnapshot {
        let requested_status = status;
        let now_date = now.date_naive();
        let oldest = retention_start(now);
        let first_30d_date = recent_30d_start(now);
        let first_week_date = week_start(now);
        let yesterday_date = now_date - chrono::Duration::days(1);
        let mut window_models: Vec<_> = windows
            .iter()
            .filter_map(|window| {
                let duration = match window.kind {
                    WindowKind::Rolling5h => chrono::Duration::hours(5),
                    WindowKind::Weekly => chrono::Duration::weeks(1),
                    _ => return None,
                };
                let reset = DateTime::parse_from_rfc3339(window.resets_at.as_ref()?)
                    .ok()?
                    .with_timezone(&Local);
                let start = reset.checked_sub_signed(duration)?;
                if reset <= now || start > now {
                    return None;
                }
                Some(RecordedWindow::new(
                    window.kind,
                    reset,
                    start,
                    window.group.clone(),
                    window.label.clone(),
                ))
            })
            .collect();
        if let Some(cache) = self.summary_cache.borrow().as_ref() {
            if cache.revision == self.revision
                && cache.status == status
                && cache.at.date_naive() == now_date
                && now >= cache.at
                && cache.next_record.is_none_or(|at| now < at)
                && cache.windows == window_models
            {
                let mut snapshot = cache.snapshot.clone();
                snapshot.as_of = now.to_rfc3339();
                return snapshot;
            }
        }
        let window_keys = window_models.clone();
        let mut model_names: Vec<Option<&str>> = Vec::with_capacity(8);
        let mut model_win_masks: Vec<u64> = Vec::with_capacity(8);
        let mut today: Vec<Option<TokenCounts>> = Vec::with_capacity(8);
        let mut yesterday: Vec<Option<TokenCounts>> = Vec::with_capacity(8);
        let mut daily: [Option<TokenCounts>; 30] = Default::default();
        let mut week: Vec<Option<TokenCounts>> = Vec::with_capacity(8);
        let mut month: Vec<Option<TokenCounts>> = Vec::with_capacity(8);
        let mut window_buckets: Vec<(RecordedWindow, Vec<Option<TokenCounts>>)> = window_models
            .drain(..)
            .map(|window| (window, Vec::with_capacity(8)))
            .collect();
        let need_dedup = self.files.len() > 1 || !self.lineage.is_empty();
        let use_borrowed_seen = need_dedup && self.lineage.is_empty();
        let mut seen_borrowed: FxHashSet<&str> = if use_borrowed_seen {
            FxHashSet::with_capacity_and_hasher(self.records, Default::default())
        } else {
            FxHashSet::default()
        };
        let mut seen_owned: FxHashSet<Cow<'_, str>> = if need_dedup && !use_borrowed_seen {
            FxHashSet::with_capacity_and_hasher(self.records, Default::default())
        } else {
            FxHashSet::default()
        };
        let mut last_model_cache: Option<(Option<&str>, usize)> = None;
        let mut next_record = None;
        // Copies of a turn with different model maps must select one complete
        // observation, rather than combining the unknown and named versions.
        let event_owners: BTreeMap<&str, &str> = if self.event_records > 0 {
            let mut event_versions =
                BTreeMap::<&str, BTreeMap<&str, (DateTime<Local>, usize)>>::new();
            for (owner, rows) in &self.files {
                for row in rows.values() {
                    if let Some(event) = row.event.as_deref() {
                        if row.at <= now && row.date >= oldest {
                            let version = event_versions
                                .entry(event)
                                .or_default()
                                .entry(owner.as_str())
                                .or_insert((row.at, 0));
                            version.0 = version.0.max(row.at);
                            version.1 += usize::from(row.model.is_some());
                        }
                    }
                }
            }
            event_versions
                .into_iter()
                .filter_map(|(event, versions)| {
                    versions
                        .into_iter()
                        .max_by_key(|(owner, version)| (*version, *owner))
                        .map(|(owner, _)| (event, owner))
                })
                .collect()
        } else {
            BTreeMap::new()
        };
        let has_events = !event_owners.is_empty();
        let use_win_mask = window_buckets.len() <= 64;
        for (owner, rows) in &self.files {
            for r in rows.values() {
                if r.at > now {
                    next_record =
                        Some(next_record.map_or(r.at, |at: DateTime<Local>| at.min(r.at)));
                    continue;
                }
                let date = r.date;
                if date < oldest {
                    continue;
                }
                if has_events
                    && r.event.as_deref().is_some_and(|event| {
                        event_owners
                            .get(event)
                            .is_some_and(|selected| *selected != owner.as_str())
                    })
                {
                    continue;
                }
                if use_borrowed_seen {
                    if !seen_borrowed.insert(r.key.as_str()) {
                        continue;
                    }
                } else if need_dedup && !seen_owned.insert(self.logical_key(&r.key)) {
                    continue;
                }
                if !r.counts.valid() {
                    status = TokenUsageStatus::Partial;
                    continue;
                }
                let model_ref = r.model.as_deref();
                let model_id = if let Some((cached_ref, cached_id)) = last_model_cache {
                    if cached_ref == model_ref {
                        cached_id
                    } else {
                        let id = intern_model(
                            model_ref,
                            &mut model_names,
                            &mut model_win_masks,
                            &mut today,
                            &mut yesterday,
                            &mut week,
                            &mut month,
                            &mut window_buckets,
                            use_win_mask,
                        );
                        last_model_cache = Some((model_ref, id));
                        id
                    }
                } else {
                    let id = intern_model(
                        model_ref,
                        &mut model_names,
                        &mut model_win_masks,
                        &mut today,
                        &mut yesterday,
                        &mut week,
                        &mut month,
                        &mut window_buckets,
                        use_win_mask,
                    );
                    last_model_cache = Some((model_ref, id));
                    id
                };
                if date >= first_30d_date {
                    if !merge_slot(&mut month[model_id], &r.counts) {
                        status = TokenUsageStatus::Partial;
                    }
                    let idx = (date - first_30d_date).num_days() as usize;
                    if idx < 30 && !merge_slot(&mut daily[idx], &r.counts) {
                        status = TokenUsageStatus::Partial;
                    }
                }
                if date == yesterday_date && !merge_slot(&mut yesterday[model_id], &r.counts) {
                    status = TokenUsageStatus::Partial;
                }
                if date >= first_week_date && !merge_slot(&mut week[model_id], &r.counts) {
                    status = TokenUsageStatus::Partial;
                }
                if date == now_date && !merge_slot(&mut today[model_id], &r.counts) {
                    status = TokenUsageStatus::Partial;
                }
                if use_win_mask {
                    let mut mask = model_win_masks[model_id];
                    while mask != 0 {
                        let wi = mask.trailing_zeros() as usize;
                        mask &= mask - 1;
                        let (window, bucket) = &mut window_buckets[wi];
                        if r.at >= window.start && !merge_slot(&mut bucket[model_id], &r.counts) {
                            status = TokenUsageStatus::Partial;
                        }
                    }
                } else {
                    for (window, bucket) in &mut window_buckets {
                        if r.at >= window.start
                            && window.matches_model(model_ref)
                            && !merge_slot(&mut bucket[model_id], &r.counts)
                        {
                            status = TokenUsageStatus::Partial;
                        }
                    }
                }
            }
        }
        let (today, today_ok) = period_indexed(&model_names, today);
        let (yesterday, yesterday_ok) = period_indexed(&model_names, yesterday);
        let (month, month_ok) = period_indexed(&model_names, month);
        let (week, week_ok) = period_indexed(&model_names, week);
        if !today_ok || !yesterday_ok || !month_ok || !week_ok {
            status = TokenUsageStatus::Partial;
        }
        let daily = daily
            .into_iter()
            .enumerate()
            .map(|(offset, totals)| DailyTokenUsage {
                date: first_30d_date + chrono::Duration::days(offset as i64),
                totals: totals.unwrap_or_default(),
            })
            .collect();
        if self.excluded_through.is_some_and(|date| date >= oldest)
            && status != TokenUsageStatus::Loading
        {
            status = TokenUsageStatus::Partial;
        }
        let windows = window_buckets
            .into_iter()
            .map(|(window, bucket)| {
                let (usage, valid) = period_indexed(&model_names, bucket);
                if !valid {
                    status = TokenUsageStatus::Partial;
                }
                TokenWindowUsage {
                    kind: window.kind,
                    resets_at: window.reset.to_rfc3339(),
                    group: window.group,
                    label: window.label,
                    usage,
                }
            })
            .collect();
        let snapshot = TokenUsageSnapshot {
            source: "local_records".into(),
            as_of: now.to_rfc3339(),
            status,
            today,
            yesterday,
            week,
            month,
            daily,
            windows,
        };
        *self.summary_cache.borrow_mut() = Some(SummaryCache {
            revision: self.revision,
            at: now,
            next_record,
            status: requested_status,
            windows: window_keys,
            snapshot: snapshot.clone(),
        });
        snapshot
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn intern_model<'a>(
    model_ref: Option<&'a str>,
    model_names: &mut Vec<Option<&'a str>>,
    model_win_masks: &mut Vec<u64>,
    today: &mut Vec<Option<TokenCounts>>,
    yesterday: &mut Vec<Option<TokenCounts>>,
    week: &mut Vec<Option<TokenCounts>>,
    month: &mut Vec<Option<TokenCounts>>,
    window_buckets: &mut [(RecordedWindow, Vec<Option<TokenCounts>>)],
    use_win_mask: bool,
) -> usize {
    if let Some(idx) = model_names.iter().position(|&m| m == model_ref) {
        return idx;
    }
    let idx = model_names.len();
    model_names.push(model_ref);
    today.push(None);
    yesterday.push(None);
    week.push(None);
    month.push(None);
    let mut mask = 0u64;
    for (wi, (window, bucket)) in window_buckets.iter_mut().enumerate() {
        bucket.push(None);
        if use_win_mask && window.matches_model(model_ref) {
            mask |= 1u64 << wi;
        }
    }
    model_win_masks.push(mask);
    idx
}

#[inline]
fn merge_slot(slot: &mut Option<TokenCounts>, counts: &TokenCounts) -> bool {
    match slot {
        Some(existing) => existing.add(counts),
        None => {
            *slot = Some(counts.clone());
            true
        }
    }
}

fn period_indexed(
    model_names: &[Option<&str>],
    buckets: Vec<Option<TokenCounts>>,
) -> (TokenPeriod, bool) {
    let mut models: Vec<_> = model_names
        .iter()
        .zip(buckets)
        .filter_map(|(&model, counts)| {
            counts.map(|counts| ModelTokenUsage {
                model: model.map(str::to_owned),
                counts,
            })
        })
        .collect();
    models.sort_by(|a, b| {
        b.counts
            .total()
            .cmp(&a.counts.total())
            .then(a.model.cmp(&b.model))
    });
    let mut totals = models.first().map(|r| r.counts.clone()).unwrap_or_default();
    let mut valid = true;
    for row in models.iter().skip(1) {
        valid &= totals.add(&row.counts);
    }
    (TokenPeriod { models, totals }, valid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn counts(input: u64, read: u64, output: u64) -> TokenCounts {
        TokenCounts {
            input: Some(input),
            cache_read: Some(read),
            output: Some(output),
            ..Default::default()
        }
    }

    #[test]
    fn pruning_expired_usage_releases_empty_owner_maps() {
        let now = Local.with_ymd_and_hms(2026, 10, 18, 12, 0, 0).unwrap();
        let mut ledger = TokenLedger::default();
        ledger.upsert(
            "deleted-file",
            "old",
            now - chrono::Duration::days(40),
            None,
            counts(10, 0, 1),
        );
        ledger.prune(retention_start(now));
        assert!(ledger.files.is_empty());
    }

    #[test]
    fn calendar_summary_keeps_yesterday_across_month_boundary_and_daily_gaps_unknown() {
        let now = Local.with_ymd_and_hms(2026, 11, 1, 12, 0, 0).unwrap();
        let mut ledger = TokenLedger::default();
        ledger.upsert("a", "yesterday", now - chrono::Duration::days(1), None, counts(100, 50, 20));
        ledger.upsert("a", "today", now, None, counts(200, 100, 40));
        ledger.upsert("copy", "today", now, None, counts(200, 100, 40));
        ledger.upsert("a", "future", now + chrono::Duration::days(1), None, counts(900, 0, 10));
        ledger.prune(retention_start(now));
        let json = serde_json::to_value(ledger.summarize(now, TokenUsageStatus::Ready, &[])).unwrap();
        assert_eq!(json["yesterday"]["totals"]["input"], 100);
        assert_eq!(json["month"]["totals"]["input"], 300);
        assert_eq!(json["daily"].as_array().unwrap().len(), 30);
        assert_eq!(json["daily"][28]["date"], "2026-10-31");
        assert_eq!(json["daily"][28]["totals"]["input"], 100);
        assert_eq!(json["daily"][29]["date"], "2026-11-01");
        assert_eq!(json["daily"][29]["totals"]["input"], 200);
        let later = now + chrono::Duration::days(2);
        let json = serde_json::to_value(ledger.summarize(later, TokenUsageStatus::Ready, &[])).unwrap();
        assert_eq!(json["daily"].as_array().unwrap().len(), 30);
        assert_eq!(json["daily"][28]["totals"]["input"], 900);
        assert!(json["daily"][29]["totals"]["input"].is_null());
    }

    #[test]
    fn summary_cache_reuses_idle_totals_but_expires_for_records_dates_and_revisions() {
        let now = Local.with_ymd_and_hms(2026, 10, 31, 12, 0, 0).unwrap();
        let mut ledger = TokenLedger::default();
        ledger.upsert("file", "current", now, None, counts(10, 0, 1));
        ledger.upsert(
            "file",
            "future",
            now + chrono::Duration::hours(1),
            None,
            counts(20, 0, 2),
        );
        assert_eq!(
            ledger
                .summarize(now, TokenUsageStatus::Ready, &[])
                .today
                .totals
                .total(),
            Some(11)
        );
        let idle = now + chrono::Duration::seconds(5);
        let snapshot = ledger.summarize(idle, TokenUsageStatus::Ready, &[]);
        assert_eq!(snapshot.as_of, idle.to_rfc3339());
        assert_eq!(snapshot.today.totals.total(), Some(11));
        assert_eq!(ledger.summary_cache.borrow().as_ref().unwrap().at, now);
        let later = now + chrono::Duration::hours(1);
        assert_eq!(
            ledger
                .summarize(later, TokenUsageStatus::Ready, &[])
                .today
                .totals
                .total(),
            Some(33)
        );
        ledger.upsert(
            "file",
            "current",
            now,
            Some("corrected-model".into()),
            counts(30, 0, 3),
        );
        assert_eq!(
            ledger
                .summarize(later, TokenUsageStatus::Ready, &[])
                .today
                .totals
                .total(),
            Some(55)
        );
        assert_eq!(
            ledger
                .summarize(now, TokenUsageStatus::Ready, &[])
                .today
                .totals
                .total(),
            Some(33)
        );
        let tomorrow = now + chrono::Duration::hours(12);
        let snapshot = ledger.summarize(tomorrow, TokenUsageStatus::Ready, &[]);
        assert_eq!(snapshot.today.totals.total(), None);
        assert_eq!(snapshot.month.totals.total(), Some(55));
        assert_eq!(snapshot.week.totals.total(), Some(55));
        assert_eq!(
            ledger
                .summarize(tomorrow, TokenUsageStatus::Partial, &[])
                .status,
            TokenUsageStatus::Partial
        );
    }

    #[test]
    fn summary_cache_tracks_quota_window_activation_expiration_and_reset_changes() {
        use crate::domain::types::UsageUnit;
        let now = Local.with_ymd_and_hms(2026, 10, 18, 12, 0, 0).unwrap();
        let mut ledger = TokenLedger::default();
        ledger.upsert("file", "event", now, None, counts(10, 0, 1));
        let mut windows = vec![UsageWindow {
            group: None,
            kind: WindowKind::Rolling5h,
            used: 0.,
            limit: None,
            unit: UsageUnit::Percent,
            resets_at: Some((now + chrono::Duration::hours(6)).to_rfc3339()),
            used_percent: None,
            label: None,
        }];
        assert!(ledger
            .summarize(now, TokenUsageStatus::Ready, &windows)
            .windows
            .is_empty());
        let active = now + chrono::Duration::hours(1);
        assert_eq!(
            ledger
                .summarize(active, TokenUsageStatus::Ready, &windows)
                .windows
                .len(),
            1
        );
        windows[0].resets_at = Some((now + chrono::Duration::hours(5)).to_rfc3339());
        assert_eq!(
            ledger
                .summarize(active, TokenUsageStatus::Ready, &windows)
                .windows[0]
                .usage
                .totals
                .total(),
            Some(11)
        );
        assert!(ledger
            .summarize(
                now + chrono::Duration::hours(5),
                TokenUsageStatus::Ready,
                &windows
            )
            .windows
            .is_empty());
    }

    #[test]
    fn main_bar_models_use_vendor_reset_periods_instead_of_calendar_tabs() {
        use crate::domain::types::{UsageUnit, UsageWindow, WindowKind};
        let now = Local.with_ymd_and_hms(2026, 11, 2, 12, 0, 0).unwrap();
        let reset = now + chrono::Duration::hours(2);
        let windows = vec![
            UsageWindow {
                group: None,
                kind: WindowKind::Rolling5h,
                used: 60.,
                limit: Some(100.),
                unit: UsageUnit::Percent,
                resets_at: Some(reset.to_rfc3339()),
                used_percent: Some(60.),
                label: Some("5h".into()),
            },
            UsageWindow {
                group: None,
                kind: WindowKind::Weekly,
                used: 20.,
                limit: Some(100.),
                unit: UsageUnit::Percent,
                resets_at: Some((now + chrono::Duration::days(1)).to_rfc3339()),
                used_percent: Some(20.),
                label: Some("Week".into()),
            },
        ];
        let mut ledger = TokenLedger::default();
        for (key, at, input) in [
            ("previous-cycle", now - chrono::Duration::hours(4), 1000),
            ("current-cycle", now - chrono::Duration::hours(2), 200),
            ("week-before-month", now - chrono::Duration::days(4), 300),
        ] {
            ledger.upsert("file", key, at, Some(key.into()), counts(input, 0, 0));
        }
        ledger.prune(retention_start(now));
        let snapshot = ledger.summarize(now, TokenUsageStatus::Ready, &windows);
        assert_eq!(snapshot.windows[0].usage.totals.total(), Some(200));
        assert_eq!(snapshot.windows[1].usage.totals.total(), Some(1500));
        assert_eq!(snapshot.windows[0].resets_at, reset.to_rfc3339());
        assert_eq!(snapshot.today.totals.total(), Some(1200));
        assert_eq!(snapshot.month.totals.total(), Some(1500));
        assert_eq!(snapshot.week.totals.total(), Some(1200));
        let mut expired = windows;
        expired[0].resets_at = Some(now.to_rfc3339());
        expired[1].resets_at = None;
        assert!(ledger
            .summarize(now, TokenUsageStatus::Ready, &expired)
            .windows
            .is_empty());
    }

    #[test]
    fn copied_event_versions_choose_a_complete_model_map_without_double_counting() {
        let now = Local.with_ymd_and_hms(2026, 10, 19, 12, 0, 0).unwrap();
        let mut ledger = TokenLedger::default();
        ledger.replace_event("original", "session:prompt", now, vec![(None, counts(100, 0, 0))]);
        ledger.replace_event("copy", "session:prompt", now,
            vec![(Some("grok-a".into()), counts(60, 0, 0)), (Some("grok-b".into()), counts(40, 0, 0))]);
        let summary = ledger.summarize(now, TokenUsageStatus::Ready, &[]);
        assert_eq!(summary.today.totals.total(), Some(100));
        assert_eq!(summary.today.models.len(), 2);
        ledger.replace_event("copy", "session:prompt", now, vec![(Some("grok-b".into()), counts(90, 0, 0))]);
        let summary = ledger.summarize(now, TokenUsageStatus::Ready, &[]);
        assert_eq!(summary.today.totals.total(), Some(90));
        assert_eq!(summary.today.models.len(), 1);
        ledger.replace_event("original", "session:prompt", now + chrono::Duration::seconds(1), vec![(None, counts(80, 0, 0))]);
        assert_eq!(ledger.summarize(now, TokenUsageStatus::Ready, &[]).today.totals.total(), Some(90));
        let later = ledger.summarize(now + chrono::Duration::seconds(1), TokenUsageStatus::Ready, &[]);
        assert_eq!(later.today.totals.total(), Some(80));
        assert_eq!(later.today.models[0].model, None);
    }

    #[test]
    fn matching_windows_keep_families_and_model_buckets_independent() {
        use crate::domain::types::UsageUnit;
        let now = Local.with_ymd_and_hms(2026, 10, 19, 12, 0, 0).unwrap();
        let base = UsageWindow { group: None, kind: WindowKind::Weekly, used: 20., limit: Some(100.),
            unit: UsageUnit::Percent, resets_at: Some((now + chrono::Duration::days(1)).to_rfc3339()),
            used_percent: Some(20.), label: Some("Week".into()) };
        let mut windows = vec![base.clone(); 5];
        windows[1].label = Some("Opus week".into());
        windows[2].label = Some("Sonnet week".into());
        windows[3].group = Some("Gemini".into());
        windows[4].group = Some("Claude".into());
        let mut argon_win = base.clone();
        argon_win.group = Some("Argon".into());
        windows.push(argon_win);
        let mut ledger = TokenLedger::default();
        for (model, amount) in [(Some("claude-opus-4-7"), 100), (Some("claude-sonnet-4-6"), 200),
            (Some("gemini-3.6-pro"), 300), (Some("gemini-4-argon-high"), 500), (None, 400)] {
            ledger.upsert("file", &format!("{model:?}"), now, model.map(String::from), counts(amount, 0, 0));
        }
        let result = ledger.summarize(now, TokenUsageStatus::Ready, &windows);
        let amounts: Vec<_> = result.windows.iter().map(|w| w.usage.totals.total()).collect();
        assert_eq!(amounts, vec![Some(1500), Some(100), Some(200), Some(300), Some(300), Some(500)]);
        assert_eq!(result.windows[1].label.as_deref(), Some("Opus week"));
        assert_eq!(result.windows[3].group.as_deref(), Some("Gemini"));
        windows[0].label = Some("Sonnet week".into());
        assert_eq!(ledger.summarize(now, TokenUsageStatus::Ready, &windows).windows[0].usage.totals.total(), Some(200));
        windows[0].group = Some("Unrecognized".into());
        assert!(ledger.summarize(now, TokenUsageStatus::Ready, &windows).windows[0].usage.models.is_empty());
    }

    #[test]
    fn repeated_records_and_subsets_do_not_inflate_totals() {
        let now = Local.with_ymd_and_hms(2026, 10, 18, 12, 0, 0).unwrap();
        let mut ledger = TokenLedger::default();
        for owner in ["original", "copy"] {
            ledger.upsert(
                owner,
                "event1",
                now,
                Some("model-a".into()),
                counts(100, 80, 20),
            );
            ledger.upsert(
                owner,
                "event2",
                now,
                Some("model-b".into()),
                counts(150, 100, 20),
            );
        }
        let snap = ledger.summarize(now, TokenUsageStatus::Ready, &[]);
        assert_eq!(snap.today.totals.input, Some(250));
        assert_eq!(snap.today.totals.output, Some(40));
        assert_eq!(snap.today.totals.total(), Some(290));
        assert_eq!(snap.today.models.len(), 2);
        assert_eq!(snap.today.totals.cache_write, None);
    }

    #[test]
    fn periods_use_local_dates_and_exclude_future_records() {
        let now = Local.with_ymd_and_hms(2026, 10, 18, 0, 0, 1).unwrap();
        let mut ledger = TokenLedger::default();
        for (key, at) in [
            ("today", now),
            ("yesterday", now - chrono::Duration::seconds(2)),
            (
                "recent_30d_start",
                Local
                    .from_local_datetime(&recent_30d_start(now).and_hms_opt(0, 0, 0).unwrap())
                    .unwrap(),
            ),
            (
                "too_old",
                Local
                    .from_local_datetime(&recent_30d_start(now).and_hms_opt(0, 0, 0).unwrap())
                    .unwrap()
                    - chrono::Duration::seconds(1),
            ),
            ("future", now + chrono::Duration::hours(1)),
        ] {
            ledger.upsert("file", key, at, None, counts(10, 0, 1));
        }
        let snap = ledger.summarize(now, TokenUsageStatus::Ready, &[]);
        assert_eq!(snap.today.totals.input, Some(10));
        assert_eq!(snap.month.totals.input, Some(30));
        assert!(snap.today.models[0].model.is_none());
    }

    #[test]
    fn invalid_subsets_and_overflow_are_not_healthy_zero() {
        assert!(!counts(1, 2, 0).valid());
        assert_eq!(counts(u64::MAX, 0, 1).total(), None);
        let mut a = counts(u64::MAX, 0, 1);
        assert!(!a.add(&counts(1, 0, 1)));
        assert_eq!(a.input, None);
    }

    #[test]
    fn old_quota_cache_deserializes_without_token_details() {
        let old = serde_json::json!({"provider_id":"codex","display_name":"Codex","windows":[],
            "status":"auth_required","source":"unavailable","as_of":"2026-10-18T00:00:00Z",
            "message":null,"primary_resets_at":null,"primary_used_percent":null});
        let mut snap: crate::domain::types::ProviderSnapshot = serde_json::from_value(old).unwrap();
        assert!(snap.token_usage.is_none());
        snap.token_usage =
            Some(TokenLedger::default().summarize(Local::now(), TokenUsageStatus::Ready, &[]));
        assert_eq!(
            snap.status,
            crate::domain::types::SnapshotStatus::AuthRequired
        );
        assert!(snap.primary_used_percent.is_none());
    }

    #[test]
    fn retention_budget_is_bounded_and_excluded_data_is_partial() {
        let now = Local::now();
        let mut ledger = TokenLedger {
            limit: 2,
            ..Default::default()
        };
        for key in ["a", "b", "c"] {
            ledger.upsert("file", key, now, None, counts(10, 0, 1));
        }
        assert_eq!(ledger.records, 2);
        assert_eq!(
            ledger.summarize(now, TokenUsageStatus::Ready, &[]).status,
            TokenUsageStatus::Partial
        );
        assert_eq!(
            ledger
                .summarize(now, TokenUsageStatus::Ready, &[])
                .today
                .totals
                .total(),
            Some(22)
        );
    }

    #[test]
    fn rejected_record_coverage_expires_before_new_complete_period() {
        let now = Local.with_ymd_and_hms(2026, 10, 18, 12, 0, 0).unwrap();
        let mut ledger = TokenLedger {
            limit: 2,
            ..Default::default()
        };
        for key in ["a", "b", "excluded"] {
            ledger.upsert("old-file", key, now, None, counts(100, 0, 20));
        }
        assert_eq!(
            ledger.summarize(now, TokenUsageStatus::Ready, &[]).status,
            TokenUsageStatus::Partial
        );
        let later = now + chrono::Duration::days(40);
        ledger.prune(retention_start(later));
        ledger.upsert("new-file", "new", later, None, counts(100, 0, 20));
        let summary = ledger.summarize(later, TokenUsageStatus::Ready, &[]);
        assert_eq!(summary.today.totals.total(), Some(120));
        assert_eq!(summary.status, TokenUsageStatus::Ready);
    }

    #[test]
    fn freeing_same_day_slots_does_not_erase_excluded_record_coverage() {
        let now = Local.with_ymd_and_hms(2026, 10, 18, 12, 0, 0).unwrap();
        let mut ledger = TokenLedger {
            limit: 2,
            ..Default::default()
        };
        for owner in ["a", "b", "excluded"] {
            ledger.upsert(owner, owner, now, None, counts(100, 0, 20));
        }
        ledger.remove_owner("a");
        ledger.prune(retention_start(now));
        ledger.upsert("new-file", "new", now, None, counts(100, 0, 20));
        let summary = ledger.summarize(now, TokenUsageStatus::Ready, &[]);
        assert_eq!(summary.today.totals.total(), Some(240));
        assert_eq!(summary.status, TokenUsageStatus::Partial);
    }

    #[test]
    fn latest_rejected_date_preserves_future_coverage_until_its_own_expiry() {
        let now = Local.with_ymd_and_hms(2026, 10, 18, 12, 0, 0).unwrap();
        let future = now + chrono::Duration::days(40);
        let mut ledger = TokenLedger {
            limit: 2,
            ..Default::default()
        };
        for key in ["a", "b", "old-excluded"] {
            ledger.upsert("old-file", key, now, None, counts(100, 0, 20));
        }
        ledger.upsert(
            "future-file",
            "future-excluded",
            future,
            None,
            counts(100, 0, 20),
        );
        ledger.prune(retention_start(future));
        ledger.upsert("new-file", "new", future, None, counts(100, 0, 20));
        assert_eq!(
            ledger
                .summarize(future, TokenUsageStatus::Ready, &[])
                .status,
            TokenUsageStatus::Partial
        );
        let expired = future + chrono::Duration::days(40);
        ledger.prune(retention_start(expired));
        ledger.upsert("final-file", "final", expired, None, counts(100, 0, 20));
        let summary = ledger.summarize(expired, TokenUsageStatus::Ready, &[]);
        assert_eq!(summary.status, TokenUsageStatus::Ready);
        assert_eq!(summary.today.totals.total(), Some(120));
    }

    #[test]
    fn expiring_coverage_invalidates_cached_summary_even_without_pruned_rows() {
        let now = Local.with_ymd_and_hms(2026, 10, 18, 12, 0, 0).unwrap();
        let mut ledger = TokenLedger {
            limit: 2,
            ..Default::default()
        };
        for key in ["a", "b", "excluded"] {
            ledger.upsert("file", key, now, None, counts(100, 0, 20));
        }
        ledger.remove_owner("file");
        assert_eq!(ledger.records, 0);
        assert_eq!(
            ledger.summarize(now, TokenUsageStatus::Ready, &[]).status,
            TokenUsageStatus::Partial
        );
        let cached_revision = ledger.summary_cache.borrow().as_ref().unwrap().revision;
        let expired = now + chrono::Duration::days(40);
        ledger.prune(retention_start(expired));
        assert_ne!(ledger.revision, cached_revision);
        assert_eq!(ledger.records, 0);
        assert_eq!(
            ledger
                .summarize(expired, TokenUsageStatus::Ready, &[])
                .status,
            TokenUsageStatus::Ready
        );
    }

    #[test]
    fn calendar_week_starts_monday_and_can_cross_a_month_boundary() {
        let now = Local.with_ymd_and_hms(2026, 11, 1, 12, 0, 0).unwrap();
        let mut ledger = TokenLedger::default();
        for (key, at) in [
            ("today", now),
            ("monday", now - chrono::Duration::days(6)),
            ("previous_sunday", now - chrono::Duration::days(7)),
        ] {
            ledger.upsert("file", key, at, None, counts(10, 0, 1));
        }
        let summary = ledger.summarize(now, TokenUsageStatus::Ready, &[]);
        assert_eq!(summary.today.totals.total(), Some(11));
        assert_eq!(summary.week.totals.total(), Some(22));
        assert_eq!(summary.month.totals.total(), Some(33));
    }
}
