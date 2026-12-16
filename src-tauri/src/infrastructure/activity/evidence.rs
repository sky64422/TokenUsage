use crate::domain::{
    activity::{ActivityState, ProviderActivity},
    types::ProviderId,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::borrow::Cow;

const RUNNING_TTL_SECONDS: i64 = 120;
const CLAUDE_RECENT_SECONDS: i64 = 15;
pub(super) const IDLE_EVIDENCE_SECONDS: i64 = 86_400;

#[derive(Default)]
pub(super) struct Evidence {
    pub(super) last: Option<DateTime<Utc>>,
    pub(super) state: Option<ActivityState>,
}

// Deliberately omit content, prompt, message text, paths, identities and usage.
#[derive(Deserialize)]
struct Record<'a> {
    #[serde(default)]
    timestamp: Option<DateTime<Utc>>,
    #[serde(default)]
    ts: Option<DateTime<Utc>>,
    #[serde(rename = "type", borrow)]
    kind: Cow<'a, str>,
    #[serde(borrow)]
    payload: Option<Payload<'a>>,
    #[serde(borrow)]
    message: Option<Message<'a>>,
}

#[derive(Deserialize)]
struct Payload<'a> {
    #[serde(rename = "type", borrow)]
    kind: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct Message<'a> {
    #[serde(borrow)]
    role: Option<Cow<'a, str>>,
    #[serde(borrow)]
    stop_reason: Option<Cow<'a, str>>,
}

impl Evidence {
    pub(super) fn ingest(&mut self, provider: ProviderId, bytes: &[u8]) -> usize {
        let mut invalidations = 0;
        for line in bytes.split_inclusive(|b| *b == b'\n').filter(|l| l.ends_with(b"\n")) {
            let Ok(rec) = serde_json::from_slice::<Record>(line) else { continue };
            let Some(ts) = rec.timestamp.or(rec.ts) else { continue };
            if ts > chrono::Utc::now() + chrono::Duration::minutes(5) {
                continue;
            }
            if self.last.is_some_and(|last| ts < last) {
                continue;
            }
            let next = match provider {
                ProviderId::Codex if rec.kind == "event_msg" => {
                    match rec.payload.and_then(|p| p.kind).as_deref() {
                        Some("task_started") => Some(ActivityState::Running),
                        Some("task_complete" | "turn_aborted") => Some(ActivityState::Idle),
                        Some(
                            "agent_message" | "agent_reasoning" | "exec_command_begin"
                            | "exec_command_end" | "item_started" | "item_completed",
                        ) if self.state == Some(ActivityState::Running) => self.state,
                        _ => None,
                    }
                }
                ProviderId::Claude => match rec.message {
                    Some(m)
                        if (rec.kind == "user" && m.role.as_deref() == Some("user"))
                            || (rec.kind == "assistant" && m.role.as_deref() == Some("assistant")) =>
                    {
                        Some(if matches!(m.stop_reason.as_deref(), Some("end_turn" | "stop_sequence" | "max_tokens")) {
                            ActivityState::Idle
                        } else {
                            ActivityState::Recent
                        })
                    }
                    _ => None,
                },
                ProviderId::Grok => match rec.kind.as_ref() {
                    "turn_started" | "loop_started" | "phase_changed" | "tool_started" | "first_token" => {
                        Some(ActivityState::Running)
                    }
                    "turn_ended" => {
                        invalidations += 1;
                        Some(ActivityState::Idle)
                    }
                    "tool_completed" if self.state == Some(ActivityState::Running) => self.state,
                    _ => None,
                },
                _ => None,
            };
            if let Some(state) = next {
                self.state = Some(state);
                self.last = Some(ts);
            }
        }
        invalidations
    }

    pub(super) fn state(&self, now: DateTime<Utc>) -> ActivityState {
        let (Some(last), Some(state)) = (self.last, self.state) else {
            return ActivityState::Unknown;
        };
        let age = now.signed_duration_since(last).num_seconds();
        let ttl = match state {
            ActivityState::Running => RUNNING_TTL_SECONDS,
            ActivityState::Recent => CLAUDE_RECENT_SECONDS,
            ActivityState::Idle => IDLE_EVIDENCE_SECONDS,
            ActivityState::Unknown => return ActivityState::Unknown,
        };
        if (0..=ttl).contains(&age) { state } else { ActivityState::Unknown }
    }
}

pub(super) fn aggregate<'a>(
    provider: ProviderId,
    evidence: impl Iterator<Item = &'a Evidence>,
    now: DateTime<Utc>,
) -> ProviderActivity {
    let rank = |s| match s {
        ActivityState::Running => 3,
        ActivityState::Recent => 2,
        ActivityState::Idle => 1,
        ActivityState::Unknown => 0,
    };
    let mut res = ProviderActivity { provider_id: provider, state: ActivityState::Unknown, observed_at: None };
    for item in evidence {
        let state = item.state(now);
        if rank(state) > rank(res.state)
            || (state != ActivityState::Unknown && state == res.state && item.last > res.observed_at)
        {
            res.state = state;
            res.observed_at = item.last;
        }
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn now() -> DateTime<Utc> {
        "2026-10-02T00:00:10Z".parse().unwrap()
    }

    #[test]
    fn priority_and_codex_lifecycle() {
        let active = Evidence { last: Some(now() - Duration::seconds(5)), state: Some(ActivityState::Running) };
        let idle = Evidence { last: Some(now()), state: Some(ActivityState::Idle) };
        assert_eq!(aggregate(ProviderId::Codex, [&idle, &active].into_iter(), now()).state, ActivityState::Running);

        let mut ev = Evidence::default();
        ev.ingest(ProviderId::Codex, b"{\"timestamp\":\"2026-10-02T00:00:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\"}}\n");
        assert_eq!(ev.state(now()), ActivityState::Running);
        ev.ingest(ProviderId::Codex, b"{\"timestamp\":\"2026-10-02T00:00:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\"}}\n");
        assert_eq!(ev.state(now()), ActivityState::Idle);

        let mut stale = Evidence::default();
        stale.ingest(ProviderId::Codex, b"{\"timestamp\":\"2026-10-01T00:00:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\"}}\n");
        assert_eq!(stale.state(now()), ActivityState::Unknown);
        stale.ingest(ProviderId::Codex, b"{\"timestamp\":\"2026-10-02T00:00:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"turn_aborted\"}}\n");
        assert_eq!(stale.state(now()), ActivityState::Idle);
    }

    #[test]
    fn claude_malformed_and_grok_rules() {
        let mut claude = Evidence::default();
        claude.ingest(ProviderId::Claude, b"{\"timestamp\":\"2026-10-02T00:00:00Z\",\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"x\"}}\n");
        assert_eq!(claude.state(now()), ActivityState::Recent);
        assert_eq!(claude.state(now() + Duration::minutes(5)), ActivityState::Unknown);
        claude.ingest(ProviderId::Claude, b"{\"timestamp\":\"2026-10-02T00:00:05Z\",\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"stop_reason\":\"end_turn\"}}\n");
        assert_eq!(claude.state(now()), ActivityState::Idle);

        for bad in [
            b"not json\n".as_slice(),
            b"{\"type\":\"summary\"}\n",
            b"{\"timestamp\":\"2099-01-01T00:00:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\"}}\n",
            b"{\"timestamp\":\"2026-10-02T00:00:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\"}}",
        ] {
            let mut ev = Evidence::default();
            ev.ingest(ProviderId::Codex, bad);
            assert_eq!(ev.state(now()), ActivityState::Unknown);
        }

        let mut grok = Evidence::default();
        let recs = b"{\"ts\":\"2026-10-02T00:00:05Z\",\"type\":\"turn_started\"}\n{\"ts\":\"2026-10-02T00:00:04Z\",\"type\":\"turn_ended\"}\n{\"ts\":\"2026-10-02T00:00:05Z\",\"type\":\"turn_ended\"}\n{\"ts\":\"2026-10-02T00:00:06Z\",\"type\":\"turn_ended\"}\n{\"ts\":\"2026-10-02T00:00:07Z\",\"type\":\"turn_ended\"}";
        assert_eq!(grok.ingest(ProviderId::Grok, recs), 2);
        assert_eq!(grok.state(now()), ActivityState::Idle);
        assert_eq!(grok.ingest(ProviderId::Grok, recs), 1);
        assert_eq!(grok.ingest(ProviderId::Codex, recs), 0);
    }
}
