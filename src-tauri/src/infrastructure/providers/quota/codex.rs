//! Codex / ChatGPT subscription quota via `chatgpt.com/backend-api/wham/usage`.

use crate::domain::types::{ProviderId, ProviderSnapshot, UsageWindow, WindowKind};
use crate::infrastructure::providers::credentials::codex::{self as codex_creds, CodexCredentials};
use chrono::{Duration, Utc};
use serde::Deserialize;
use serde_json::Value;

use super::{codex_fetch, snapshot};

const USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";

pub fn fetch() -> Result<ProviderSnapshot, String> {
    if super::http::skip_direct_quota() {
        return Err(super::http::skip_err());
    }
    let mut creds = codex_creds::load()?;
    if codex_creds::needs_refresh(&creds, Duration::minutes(2)) {
        refresh_creds(&mut creds)?;
    }
    let raw = match codex_fetch::get_usage_json(USAGE_URL, &creds.access_token, creds.account_id.as_deref()) {
        Ok(body) => body,
        Err(e) if is_auth_error(&e) && creds.refresh_token.is_some() => {
            refresh_creds(&mut creds)?;
            codex_fetch::get_usage_json(USAGE_URL, &creds.access_token, creds.account_id.as_deref())?
        }
        Err(e) => return Err(e),
    };
    parse_wham_usage(&raw)
}

fn is_auth_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("auth rejected") || lower.contains("401") || lower.contains("403")
}

fn refresh_creds(creds: &mut CodexCredentials) -> Result<(), String> {
    let rt = creds.refresh_token.clone().ok_or("codex token expired; run `codex` login again")?;
    let tok = codex_fetch::refresh_access_token(&rt)
        .map_err(|e| format!("codex token expired ({e}); run `codex` login again"))?;
    let _ = codex_creds::write_refreshed(
        &creds.path,
        &tok.access_token,
        tok.refresh_token.as_deref().or(Some(rt.as_str())),
        tok.id_token.as_deref(),
    );
    creds.access_token = tok.access_token;
    if let Some(r) = tok.refresh_token {
        creds.refresh_token = Some(r);
    }
    Ok(())
}

/// Pure parse of wham/usage JSON (unit-tested).
pub fn parse_wham_usage(raw: &str) -> Result<ProviderSnapshot, String> {
    let v: WhamUsage = serde_json::from_str(raw).map_err(|e| format!("codex usage parse: {e}"))?;
    let mut windows = Vec::new();
    if let Some(rl) = v.rate_limit.as_ref() {
        windows.extend(window_from_rate(rl.primary_window.as_ref(), "primary"));
        windows.extend(window_from_rate(rl.secondary_window.as_ref(), "secondary"));
    }
    if let Some(extra) = v.additional_rate_limits.as_ref() {
        push_additional(&mut windows, extra);
    }
    Ok(snapshot::finish_snapshot(
        ProviderId::Codex,
        windows,
        v.plan_type.filter(|p| !p.is_empty()),
        Utc::now(),
    ))
}

#[derive(Debug, Deserialize)]
struct WhamUsage {
    #[serde(default)] plan_type: Option<String>,
    #[serde(default)] rate_limit: Option<RateLimitBlock>,
    #[serde(default)] additional_rate_limits: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct RateLimitBlock {
    #[serde(default)] primary_window: Option<RateWindow>,
    #[serde(default)] secondary_window: Option<RateWindow>,
}

#[derive(Debug, Deserialize)]
struct RateWindow {
    #[serde(default)] used_percent: Option<f64>,
    #[serde(default)] limit_window_seconds: Option<i64>,
    #[serde(default)] reset_at: Option<Value>,
    #[serde(default)] reset_after_seconds: Option<i64>,
}

fn window_from_rate(w: Option<&RateWindow>, fallback: &str) -> Option<UsageWindow> {
    let w = w?;
    let pct = w.used_percent?;
    let kind = classify_window_seconds(w.limit_window_seconds);
    let label = kind_label(kind, w.limit_window_seconds, fallback);
    let resets_at = w
        .reset_at
        .as_ref()
        .and_then(|v| snapshot::parse_timestamp_value(v, false, false))
        .or_else(|| {
            w.reset_after_seconds
                .filter(|&s| s >= 0)
                .map(|s| (Utc::now() + Duration::seconds(s)).to_rfc3339())
        });
    Some(snapshot::percent_window(kind, label, Some(pct), resets_at))
}

fn push_additional(windows: &mut Vec<UsageWindow>, extra: &Value) {
    let items: Vec<&Value> = match extra {
        Value::Array(arr) => arr.iter().collect(),
        Value::Object(_) => vec![extra],
        _ => return,
    };
    for item in items {
        let candidate = serde_json::from_value::<RateWindow>(item.clone())
            .ok()
            .filter(|rw| rw.used_percent.is_some())
            .or_else(|| {
                item.get("primary_window")
                    .and_then(|inner| serde_json::from_value::<RateWindow>(inner.clone()).ok())
            });
        windows.extend(window_from_rate(candidate.as_ref(), "extra"));
    }
}

fn classify_window_seconds(secs: Option<i64>) -> WindowKind {
    match secs {
        Some(14_000..=22_000) => WindowKind::Rolling5h,
        Some(80_000..=100_000) => WindowKind::Daily,
        Some(500_000..=700_000) => WindowKind::Weekly,
        Some(2_000_000..=3_200_000) => WindowKind::Monthly,
        _ => WindowKind::Unknown,
    }
}

fn kind_label(kind: WindowKind, secs: Option<i64>, fallback: &str) -> String {
    match kind {
        WindowKind::Rolling5h => "5h".into(),
        WindowKind::Weekly => "Week".into(),
        WindowKind::Daily => "Daily".into(),
        WindowKind::Monthly => "30d".into(),
        WindowKind::Session => "Session".into(),
        WindowKind::Unknown => match secs {
            Some(s) if s >= 2_000_000 => "30d".into(),
            Some(s) if s >= 80_000 => format!("{}d", (s as f64 / 86_400.0).round() as i64),
            Some(s) if s >= 3600 => format!("{}h", (s as f64 / 3600.0).round() as i64),
            _ => fallback.into(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::types::DataSource;

    #[test]
    fn parses_free_30d_and_dual_5h_week_windows() {
        let free = parse_wham_usage(r#"{"plan_type":"free","rate_limit":{"primary_window":{"used_percent":100,"limit_window_seconds":2592000,"reset_at":1787320522}}}"#).unwrap();
        assert_eq!((free.provider_id, free.source, free.message.as_deref(), free.windows.len()), (ProviderId::Codex, DataSource::Vendor, Some("free"), 1));
        assert_eq!(free.windows[0].label.as_deref(), Some("30d"));
        assert!((free.primary_used_percent.unwrap() - 100.0).abs() < 0.01);
        assert!(free.windows[0].resets_at.is_some());

        let dual = parse_wham_usage(r#"{"plan_type":"plus","rate_limit":{"primary_window":{"used_percent":40.5,"limit_window_seconds":18000,"reset_at":1780000000},"secondary_window":{"used_percent":12.0,"limit_window_seconds":604800,"reset_at":1781000000}}}"#).unwrap();
        assert_eq!((dual.windows.len(), dual.windows[0].kind, dual.windows[1].kind), (2, WindowKind::Rolling5h, WindowKind::Weekly));
        assert!((dual.primary_used_percent.unwrap() - 40.5).abs() < 0.01);
        assert_eq!((classify_window_seconds(Some(18000)), classify_window_seconds(Some(604800)), classify_window_seconds(Some(2592000))), (WindowKind::Rolling5h, WindowKind::Weekly, WindowKind::Monthly));
    }
}
