//! HTTP + short cache for Codex wham/usage (excluded from coverage gate).

use super::http::{check_usage_http, parse_oauth_refresh_body, shared_client, OAuthTokens, TtlBodyCache};
use std::time::Duration;

static CACHE: TtlBodyCache = TtlBodyCache::new(45);
const TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";

pub fn get_usage_json(url: &str, access_token: &str, account_id: Option<&str>) -> Result<String, String> {
    if let Some(body) = CACHE.get() {
        return Ok(body);
    }
    let mut req = shared_client()?
        .get(url)
        .timeout(Duration::from_secs(20))
        .header("User-Agent", "TokenUsage/0.1 (personal quota; Codex OAuth)")
        .header("Authorization", format!("Bearer {access_token}"))
        .header("Accept", "application/json");
    if let Some(id) = account_id {
        req = req.header("ChatGPT-Account-ID", id);
    }
    let resp = req.send().map_err(|e| format!("codex usage request: {e}"))?;
    let status = resp.status();
    let body = resp.text().map_err(|e| format!("codex usage body: {e}"))?;
    check_usage_http("codex", "run `codex` login again", status, &body)?;
    let body = anchor_relative_resets(&body, chrono::Utc::now())?;
    CACHE.set(body.clone());
    Ok(body)
}

/// Cache an absolute reset once, so a relative countdown cannot drift on replay.
fn anchor_relative_resets(raw: &str, fetched: chrono::DateTime<chrono::Utc>) -> Result<String, String> {
    fn visit(val: &mut serde_json::Value, fetched: chrono::DateTime<chrono::Utc>) {
        match val {
            serde_json::Value::Object(obj) => {
                if obj.get("reset_at").is_none_or(serde_json::Value::is_null) {
                    if let Some(reset) = obj
                        .get("reset_after_seconds")
                        .and_then(serde_json::Value::as_i64)
                        .filter(|after| *after >= 0)
                        .and_then(chrono::Duration::try_seconds)
                        .and_then(|d| fetched.checked_add_signed(d))
                    {
                        obj.insert("reset_at".into(), reset.to_rfc3339().into());
                    }
                }
                obj.values_mut().for_each(|c| visit(c, fetched));
            }
            serde_json::Value::Array(arr) => arr.iter_mut().for_each(|c| visit(c, fetched)),
            _ => {}
        }
    }
    let mut value = serde_json::from_str(raw).map_err(|e| format!("codex usage parse: {e}"))?;
    visit(&mut value, fetched);
    serde_json::to_string(&value).map_err(|e| format!("codex usage parse: {e}"))
}

pub fn refresh_access_token(refresh_token: &str) -> Result<OAuthTokens, String> {
    let body = serde_json::json!({
        "client_id": CLIENT_ID,
        "grant_type": "refresh_token",
        "refresh_token": refresh_token,
    });
    let resp = shared_client()?
        .post(TOKEN_URL)
        .timeout(Duration::from_secs(30))
        .header("User-Agent", "TokenUsage/0.1 (personal quota; Codex OAuth)")
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .json(&body)
        .send()
        .map_err(|e| format!("codex token refresh: {e}"))?;
    let status = resp.status();
    let text = resp.text().map_err(|e| format!("codex token body: {e}"))?;
    let tokens = parse_oauth_refresh_body("codex", status, &text, 0)?;
    CACHE.clear();
    Ok(tokens)
}

#[cfg(test)]
mod tests {
    use super::anchor_relative_resets;

    #[test]
    fn cached_relative_resets_match_completed_token_worker_periods() {
        use crate::domain::token_usage::{TokenLedger, TokenUsageStatus};
        use chrono::{TimeZone, Utc};
        let fetched = Utc.with_ymd_and_hms(2026, 10, 18, 12, 0, 0).unwrap();
        let body = anchor_relative_resets(r#"{"rate_limit":{"primary_window":{"used_percent":40,"limit_window_seconds":18000,"reset_after_seconds":3600}}}"#, fetched).unwrap();
        let first = super::super::codex::parse_wham_usage(&body).unwrap();
        let completed = TokenLedger::default().summarize(fetched.with_timezone(&chrono::Local), TokenUsageStatus::Ready, &first.windows);
        let refreshed = super::super::codex::parse_wham_usage(&body).unwrap();
        assert_eq!(first.windows[0].resets_at, refreshed.windows[0].resets_at);
        assert_eq!(chrono::DateTime::parse_from_rfc3339(&completed.windows[0].resets_at).unwrap(), fetched + chrono::Duration::hours(1));
        assert_eq!(refreshed.windows[0].resets_at.as_deref(), Some("2026-10-18T13:00:00+00:00"));
    }
}
