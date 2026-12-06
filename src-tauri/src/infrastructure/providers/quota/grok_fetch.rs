//! HTTP + short cache for Grok billing (excluded from coverage gate).

use super::http::{check_usage_http, parse_oauth_refresh_body, shared_client, OAuthTokens, TtlBodyCache};
use std::time::Duration;

static CACHE: TtlBodyCache = TtlBodyCache::new(15);

pub fn clear_cache() {
    CACHE.clear();
}

const BILLING_URL: &str = "https://cli-chat-proxy.grok.com/v1/billing?format=credits";
const TOKEN_URL_DEFAULT: &str = "https://auth.x.ai/oauth2/token";

pub fn get_billing_json(access_token: &str, user_id: Option<&str>) -> Result<String, String> {
    if let Some(body) = CACHE.get() {
        return Ok(body);
    }
    let mut req = shared_client()?
        .get(BILLING_URL)
        .timeout(Duration::from_secs(20))
        .header("User-Agent", "TokenUsage/0.1 (personal quota; Grok OAuth)")
        .header("Authorization", format!("Bearer {access_token}"))
        .header("X-XAI-Token-Auth", "xai-grok-cli")
        .header("Accept", "application/json")
        .header("x-grok-client-version", "0.1")
        .header("x-grok-client-mode", "cli");
    if let Some(uid) = user_id {
        req = req.header("x-userid", uid);
    }
    let resp = req.send().map_err(|e| format!("grok billing request: {e}"))?;
    let status = resp.status();
    let body = resp.text().map_err(|e| format!("grok billing body: {e}"))?;
    check_usage_http("grok", "run `grok login` again", status, &body)?;
    CACHE.set(body.clone());
    Ok(body)
}

/// OIDC refresh_token grant against auth.x.ai (or issuer-derived token URL).
pub fn refresh_access_token(issuer: &str, client_id: &str, refresh_token: &str) -> Result<OAuthTokens, String> {
    let base = issuer.trim_end_matches('/');
    let token_url = if base.eq_ignore_ascii_case("https://auth.x.ai") {
        TOKEN_URL_DEFAULT.to_string()
    } else {
        format!("{base}/oauth2/token")
    };
    let resp = shared_client()?
        .post(&token_url)
        .timeout(Duration::from_secs(20))
        .header("User-Agent", "TokenUsage/0.1")
        .header("Accept", "application/json")
        .form(&[("grant_type", "refresh_token"), ("refresh_token", refresh_token), ("client_id", client_id)])
        .send()
        .map_err(|e| format!("grok token refresh: {e}"))?;
    let status = resp.status();
    let body = resp.text().map_err(|e| format!("grok token body: {e}"))?;
    let tokens = parse_oauth_refresh_body("grok", status, &body, 21_600)?;
    CACHE.clear();
    Ok(tokens)
}
