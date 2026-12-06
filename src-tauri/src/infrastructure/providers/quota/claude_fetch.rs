//! HTTP + short cache for Claude OAuth usage (excluded from coverage gate).

use super::http::{check_usage_http, parse_oauth_refresh_body, shared_client, OAuthTokens, TtlBodyCache};
use std::time::Duration;

static CACHE: TtlBodyCache = TtlBodyCache::new(45);

const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const TOKEN_URL: &str = "https://platform.claude.com/v1/oauth/token";

pub fn get_usage_json(access_token: &str) -> Result<String, String> {
    if let Some(body) = CACHE.get() {
        return Ok(body);
    }
    let resp = shared_client()?
        .get(USAGE_URL)
        .timeout(Duration::from_secs(15))
        .header("User-Agent", "claude-cli/token-usage")
        .header("Authorization", format!("Bearer {access_token}"))
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .header("anthropic-beta", "oauth-2025-04-20")
        .header("anthropic-version", "2023-06-01")
        .send()
        .map_err(|e| format!("claude usage request: {e}"))?;
    let status = resp.status();
    let body = resp.text().map_err(|e| format!("claude usage body: {e}"))?;
    check_usage_http("claude", "run `claude` login", status, &body)?;
    CACHE.set(body.clone());
    Ok(body)
}

pub fn refresh_access_token(client_id: &str, refresh_token: &str) -> Result<OAuthTokens, String> {
    let body = serde_json::json!({
        "grant_type": "refresh_token",
        "refresh_token": refresh_token,
        "client_id": client_id,
    });
    let resp = shared_client()?
        .post(TOKEN_URL)
        .timeout(Duration::from_secs(30))
        .header("User-Agent", "claude-cli/token-usage")
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .json(&body)
        .send()
        .map_err(|e| format!("claude token refresh: {e}"))?;
    let status = resp.status();
    let text = resp.text().map_err(|e| format!("claude token body: {e}"))?;
    let tokens = parse_oauth_refresh_body("claude", status, &text, 28_800)?;
    CACHE.clear();
    Ok(tokens)
}
