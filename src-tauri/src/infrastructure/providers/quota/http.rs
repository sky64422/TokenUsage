//! Shared skip flag, body cache, and usage-HTTP status mapping.

use reqwest::StatusCode;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub fn shared_client() -> Result<&'static reqwest::blocking::Client, String> {
    static CLIENT: OnceLock<Result<reqwest::blocking::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::blocking::Client::builder()
                .pool_idle_timeout(Duration::from_secs(90))
                .pool_max_idle_per_host(2)
                .connect_timeout(Duration::from_secs(10))
                .build()
                .map_err(|e| format!("http client: {e}"))
        })
        .as_ref()
        .map_err(Clone::clone)
}

pub fn skip_direct_quota() -> bool {
    std::env::var("TOKENUSAGE_SKIP_DIRECT_QUOTA")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

pub fn skip_err() -> String {
    "skipped by TOKENUSAGE_SKIP_DIRECT_QUOTA".into()
}

pub struct TtlBodyCache {
    inner: Mutex<Option<(Instant, String)>>,
    ttl: Duration,
}

impl TtlBodyCache {
    pub const fn new(ttl_secs: u64) -> Self {
        Self { inner: Mutex::new(None), ttl: Duration::from_secs(ttl_secs) }
    }

    pub fn get(&self) -> Option<String> {
        let guard = self.inner.lock().ok()?;
        let (at, body) = guard.as_ref()?;
        (at.elapsed() < self.ttl).then(|| body.clone())
    }

    pub fn set(&self, body: String) {
        if let Ok(mut guard) = self.inner.lock() {
            *guard = Some((Instant::now(), body));
        }
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            *guard = None;
        }
    }
}

pub struct OAuthTokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub id_token: Option<String>,
    pub expires_in: i64,
}

pub fn parse_oauth_refresh_body(
    provider: &str,
    status: StatusCode,
    text: &str,
    default_expires: i64,
) -> Result<OAuthTokens, String> {
    if !status.is_success() {
        let snippet: String = text.chars().take(120).collect();
        return Err(format!("{provider} refresh HTTP {status}: {snippet}"));
    }
    let v: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("{provider} refresh parse: {e}"))?;
    let str_field = |k| v.get(k).and_then(|x| x.as_str()).filter(|s| !s.is_empty()).map(str::to_string);
    Ok(OAuthTokens {
        access_token: str_field("access_token")
            .ok_or_else(|| format!("{provider} refresh missing access_token"))?,
        refresh_token: str_field("refresh_token"),
        id_token: str_field("id_token"),
        expires_in: v.get("expires_in").and_then(|x| x.as_i64()).unwrap_or(default_expires),
    })
}

/// Map vendor usage HTTP status/body to a short UI-safe error.
pub fn check_usage_http(
    provider: &str,
    login_hint: &str,
    status: StatusCode,
    body: &str,
) -> Result<(), String> {
    match status.as_u16() {
        401 | 403 => Err(format!("{provider} auth rejected ({status}); {login_hint}")),
        429 => Err(format!("{provider} usage rate limited (retry later)")),
        _ if !status.is_success() => {
            let snippet: String = body.chars().take(160).collect();
            Err(format!("{provider} usage HTTP {status}: {snippet}"))
        }
        _ if body.trim().is_empty() => Err(format!("{provider} usage empty body")),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_http_and_oauth_helpers() {
        let cache = TtlBodyCache::new(60);
        assert!(cache.get().is_none());
        cache.set("body".into());
        assert_eq!(cache.get().as_deref(), Some("body"));
        cache.clear();
        assert!(cache.get().is_none());

        let zero = TtlBodyCache::new(0);
        zero.set("stale".into());
        assert!(zero.get().is_none());

        assert!(check_usage_http("claude", "run `claude` login", StatusCode::UNAUTHORIZED, "").unwrap_err().contains("auth rejected"));
        assert!(check_usage_http("grok", "login", StatusCode::OK, "  ").is_err());
        assert!(check_usage_http("codex", "login", StatusCode::OK, "{}").is_ok());
        assert!(check_usage_http("claude", "login", StatusCode::TOO_MANY_REQUESTS, "").is_err());

        let tok = parse_oauth_refresh_body("codex", StatusCode::OK, r#"{"access_token":"a","refresh_token":"r"}"#, 3600).unwrap();
        assert_eq!((tok.access_token.as_str(), tok.refresh_token.as_deref(), tok.expires_in), ("a", Some("r"), 3600));
        assert!(parse_oauth_refresh_body("codex", StatusCode::BAD_REQUEST, "bad", 3600).is_err());
    }
}
