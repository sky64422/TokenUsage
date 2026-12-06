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
struct State { reader: Option<reader::TokenReader>, cached: TokenUsageSnapshot, running: bool, completed: Option<Instant> }
static STATES: OnceLock<HashMap<ProviderId, Arc<Mutex<State>>>> = OnceLock::new();

fn empty_snap(status: TokenUsageStatus) -> TokenUsageSnapshot {
    TokenLedger::default().summarize(Local::now(), status, &[])
}

pub fn snapshot(provider: ProviderId, windows: &[UsageWindow]) -> TokenUsageSnapshot {
    if std::env::var("TOKENUSAGE_SKIP_DIRECT_QUOTA").as_deref() == Ok("1") { return empty_snap(TokenUsageStatus::Ready); }
    let states = STATES.get_or_init(|| ProviderId::all().into_iter().map(|id| {
        let reader = match id {
            ProviderId::Codex => paths::codex_home().map(|p| reader::TokenReader::new(p.join("sessions"))),
            ProviderId::Claude => paths::claude_home().map(|p| reader::TokenReader::for_provider(id, p.join("projects"))),
            ProviderId::Grok => paths::grok_home().map(|p| reader::TokenReader::for_provider(id, p.join("sessions"))),
            ProviderId::Agy => paths::gemini_home().map(|p| reader::TokenReader::for_provider(id, p)),
        };
        (id, Arc::new(Mutex::new(State { reader, cached: empty_snap(TokenUsageStatus::Loading), running: false, completed: None })))
    }).collect());
    let state = &states[&provider];
    let Ok(mut guard) = state.lock() else { return empty_snap(TokenUsageStatus::Unavailable); };
    if !guard.running && guard.completed.is_none_or(|t| t.elapsed() >= REFRESH) {
        guard.running = true;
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
                    || g.cached.today != next.today || g.cached.week != next.week
                    || g.cached.month != next.month || g.cached.windows != next.windows;
                g.cached = next; g.reader = reader; g.running = false; g.completed = Some(Instant::now());
            }
            if changed { crate::infrastructure::poll::notify_refresh(); }
        });
    }
    guard.cached.clone()
}
