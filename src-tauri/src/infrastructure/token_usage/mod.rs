pub mod reader;
mod recorded;

use crate::domain::token_usage::{TokenLedger, TokenUsageSnapshot, TokenUsageStatus};
use crate::domain::types::{ProviderId, UsageWindow};
use crate::infrastructure::providers::paths;
use chrono::Local;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const REFRESH: Duration = Duration::from_secs(5);
struct State {
    reader: Option<reader::TokenReader>,
    cached: TokenUsageSnapshot,
    running: bool,
    completed: Option<Instant>,
    last_windows: Vec<UsageWindow>,
}
static STATES: OnceLock<HashMap<ProviderId, Arc<Mutex<State>>>> = OnceLock::new();

/// Native root plus WSL roots, merged into one ledger. The root list is re-resolved on every rediscovery,
/// so WSL distros that start later are picked up.
fn reader_for(id: ProviderId, resolve: impl Fn() -> Vec<std::path::PathBuf> + Send + 'static) -> Option<reader::TokenReader> {
    let roots = resolve();
    (!roots.is_empty()).then(|| reader::TokenReader::for_roots(id, roots).with_resolver(Box::new(resolve)))
}

fn empty_snap(status: TokenUsageStatus) -> TokenUsageSnapshot {
    TokenLedger::default().summarize(Local::now(), status, &[])
}

pub fn snapshot(provider: ProviderId, windows: &[UsageWindow]) -> TokenUsageSnapshot {
    if crate::infrastructure::providers::quota::http::skip_direct_quota() { return empty_snap(TokenUsageStatus::Ready); }
    let states = STATES.get_or_init(|| ProviderId::all().into_iter().map(|id| {
        let reader = match id {
            ProviderId::Codex => reader_for(id, || paths::with_wsl(paths::codex_home().map(|p| p.join("sessions")), ".codex/sessions")),
            ProviderId::Claude => reader_for(id, || paths::with_wsl(paths::claude_home().map(|p| p.join("projects")), ".claude/projects")),
            ProviderId::Grok => reader_for(id, || paths::with_wsl(paths::grok_home().map(|p| p.join("sessions")), ".grok/sessions")),
            ProviderId::Agy => reader_for(id, || paths::with_wsl(paths::gemini_home(), ".gemini")),
        };
        (id, Arc::new(Mutex::new(State { reader, cached: empty_snap(TokenUsageStatus::Loading), running: false, completed: None, last_windows: Vec::new() })))
    }).collect());
    let state = &states[&provider];
    let Ok(mut guard) = state.lock() else { return empty_snap(TokenUsageStatus::Unavailable); };
    let windows_changed = guard.last_windows != windows;
    if !guard.running && (windows_changed || guard.completed.is_none_or(|t| t.elapsed() >= REFRESH)) {
        guard.running = true;
        guard.last_windows = windows.to_vec();
        let (mut reader, state, windows) = (guard.reader.take(), Arc::clone(state), windows.to_vec());
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let now = Local::now();
                reader.as_mut().map_or_else(|| empty_snap(TokenUsageStatus::Unavailable), |r| { r.scan(now); r.summary(now, &windows) })
            }));
            let mut changed = false;
            if let Ok(mut g) = state.lock() {
                let next = result.unwrap_or_else(|_| empty_snap(TokenUsageStatus::Unavailable));
                changed = g.cached.source != next.source || g.cached.status != next.status
                    || g.cached.today != next.today || g.cached.yesterday != next.yesterday
                    || g.cached.week != next.week || g.cached.month != next.month
                    || g.cached.daily != next.daily || g.cached.windows != next.windows;
                g.cached = next; g.reader = reader; g.running = false; g.completed = Some(Instant::now());
            }
            if changed { crate::infrastructure::poll::notify_refresh(); }
        });
    }
    guard.cached.clone()
}
