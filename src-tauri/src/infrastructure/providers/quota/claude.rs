//! Claude Code subscription rate limits via `GET /api/oauth/usage`.

use crate::domain::types::{ProviderId, ProviderSnapshot, UsageWindow, WindowKind};
use crate::infrastructure::providers::credentials::claude as claude_creds;
use chrono::{Duration, Utc};
use serde_json::Value;

use super::{claude_fetch, snapshot};

pub fn fetch() -> Result<ProviderSnapshot, String> {
    if super::http::skip_direct_quota() {
        return Err(super::http::skip_err());
    }
    let mut creds = claude_creds::load()?;
    if claude_creds::needs_refresh(&creds, Duration::minutes(2)) {
        let rt = creds.refresh_token.clone().ok_or("claude token expired; run `claude` login")?;
        let client_id = std::env::var("CLAUDE_CODE_OAUTH_CLIENT_ID")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| claude_creds::DEFAULT_CLIENT_ID.into());
        match claude_fetch::refresh_access_token(&client_id, &rt) {
            Ok(tok) => {
                let exp_ms = Utc::now().timestamp_millis() + tok.expires_in.max(60) * 1000;
                let _ = claude_creds::write_refreshed(&creds.path, &tok.access_token, tok.refresh_token.as_deref().or(Some(rt.as_str())), exp_ms);
                creds.access_token = tok.access_token;
                if let Some(r) = tok.refresh_token { creds.refresh_token = Some(r); }
                creds.expires_at_ms = Some(exp_ms);
            }
            Err(e) => {
                if creds.access_token.is_empty() || claude_creds::expires_at_utc(&creds).is_none_or(|t| t <= Utc::now()) {
                    return Err(format!("claude token expired ({e}); run `claude` login"));
                }
            }
        }
    }
    if creds.access_token.is_empty() {
        return Err("claude access token missing; run `claude` login".into());
    }
    let mut snap = parse_oauth_usage(&claude_fetch::get_usage_json(&creds.access_token)?)?;
    if snap.message.is_none() {
        snap.message = creds.subscription_type.clone();
    }
    Ok(snap)
}

/// Pure parse of Anthropic OAuth usage JSON (unit-tested).
pub fn parse_oauth_usage(raw: &str) -> Result<ProviderSnapshot, String> {
    let v: Value = serde_json::from_str(raw).map_err(|e| format!("claude usage parse: {e}"))?;
    let rl = v.get("rate_limits").unwrap_or(&v);
    let mut windows = Vec::new();
    for (kind, label, snake, camel, fallback_top) in [
        (WindowKind::Rolling5h, "5h", "five_hour", "fiveHour", true),
        (WindowKind::Weekly, "Week", "seven_day", "sevenDay", true),
        (WindowKind::Weekly, "Opus week", "seven_day_opus", "sevenDayOpus", false),
        (WindowKind::Weekly, "Sonnet week", "seven_day_sonnet", "sevenDaySonnet", false),
    ] {
        let obj = rl.get(snake).or_else(|| rl.get(camel)).or_else(|| fallback_top.then(|| v.get(snake)).flatten());
        push_window(&mut windows, kind, label, obj);
    }
    let plan = v
        .get("subscription_type")
        .or_else(|| v.get("subscriptionType"))
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Ok(snapshot::finish_snapshot(ProviderId::Claude, windows, plan, Utc::now()))
}

fn push_window(out: &mut Vec<UsageWindow>, kind: WindowKind, label: &str, obj: Option<&Value>) {
    let Some(obj) = obj.filter(|o| !o.is_null()) else { return };
    let pct = obj
        .get("used_percentage")
        .or_else(|| obj.get("usedPercentage"))
        .and_then(|x| x.as_f64())
        .or_else(|| {
            obj.get("utilization")
                .and_then(|x| x.as_f64())
                .map(|u| if (0.0..=1.5).contains(&u) { u * 100.0 } else { u })
        });
    let Some(pct) = pct else { return };
    let resets_at = obj
        .get("resets_at")
        .or_else(|| obj.get("resetsAt"))
        .or_else(|| obj.get("reset_at"))
        .and_then(|v| snapshot::parse_timestamp_value(v, true, true));
    out.push(snapshot::percent_window(kind, label, Some(pct), resets_at));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::types::{DataSource, SnapshotStatus};

    #[test]
    fn parses_utilization_rate_limits_and_empty_degraded() {
        let a = parse_oauth_usage(r#"{"five_hour":{"utilization":0.42,"resets_at":1780000000},"seven_day":{"utilization":0.15,"resets_at":1781000000},"subscription_type":"max"}"#).unwrap();
        assert_eq!((a.source, a.windows.len(), a.windows[0].kind, a.windows[1].kind, a.message.as_deref()), (DataSource::Vendor, 2, WindowKind::Rolling5h, WindowKind::Weekly, Some("max")));
        assert!((a.windows[0].used_percent.unwrap() - 42.0).abs() < 0.01);

        let b = parse_oauth_usage(r#"{"rate_limits":{"five_hour":{"used_percentage":40.0,"resets_at":"2026-08-01T12:00:00Z"},"seven_day":{"used_percentage":22.5,"resets_at":"2026-08-05T00:00:00Z"}}}"#).unwrap();
        assert_eq!(b.windows.len(), 2);
        assert!((b.primary_used_percent.unwrap() - 40.0).abs() < 0.01);

        assert_eq!(parse_oauth_usage("{}").unwrap().status, SnapshotStatus::Degraded);
    }
}
