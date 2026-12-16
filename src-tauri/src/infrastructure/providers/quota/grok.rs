use crate::domain::types::{ProviderId, ProviderSnapshot, SnapshotStatus, WindowKind};
use crate::infrastructure::providers::credentials::grok as grok_creds;
use chrono::{Duration, Utc};
use serde::Deserialize;

use super::{grok_fetch, snapshot};

const MISSING_USAGE: &str = "Usage unavailable — Grok did not report a percentage";

fn find_grok_cli() -> Option<std::path::PathBuf> {
    let names: &[&str] = if cfg!(windows) { &["grok.exe", "grok.cmd", "grok.bat"] } else { &["grok"] };
    let home = dirs::home_dir().map(|h| h.join(".grok").join("bin"));
    let path_dirs = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect::<Vec<_>>()).unwrap_or_default();
    home.into_iter()
        .chain(path_dirs)
        .flat_map(|dir| names.iter().map(move |n| dir.join(n)))
        .find(|p| p.is_file())
}

fn renew_via_cli(cli: &std::path::Path, auth_path: &std::path::Path) -> Result<(), String> {
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(cli);
    cmd.arg("models").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    if let Some(parent) = auth_path.parent() {
        cmd.env("GROK_HOME", parent);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.spawn().map_err(|e| format!("spawn grok CLI: {e}"))?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return Ok(()),
            Ok(None) if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("grok CLI renewal timed out".into());
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(100)),
            Err(e) => return Err(format!("wait grok CLI: {e}")),
        }
    }
}

pub fn fetch() -> Result<ProviderSnapshot, String> {
    if super::http::skip_direct_quota() {
        return Err(super::http::skip_err());
    }
    let mut creds = grok_creds::load()?;
    if grok_creds::needs_refresh(&creds, Duration::minutes(2)) {
        let mut refreshed = false;
        if let (Some(rt), Some(cid)) = (creds.refresh_token.clone(), creds.oidc_client_id.clone()) {
            if let Ok(tok) = grok_fetch::refresh_access_token(&creds.oidc_issuer, &cid, &rt) {
                let secs = tok.expires_in.clamp(60, 365 * 86_400);
                let exp = Utc::now() + Duration::seconds(secs);
                let _ = grok_creds::write_refreshed(&creds.path, &creds.storage_key, &tok.access_token, tok.refresh_token.as_deref().or(Some(rt.as_str())), exp);
                creds.access_token = tok.access_token;
                if let Some(r) = tok.refresh_token { creds.refresh_token = Some(r); }
                creds.expires_at = Some(exp);
                refreshed = true;
            }
        }
        if !refreshed {
            if let Some(cli) = find_grok_cli() {
                if renew_via_cli(&cli, &creds.path).is_ok() {
                    if let Ok(fresh) = grok_creds::load_from_dir(creds.path.parent().unwrap_or(&creds.path)) {
                        if !grok_creds::needs_refresh(&fresh, Duration::zero()) {
                            grok_fetch::clear_cache();
                            creds = fresh;
                            refreshed = true;
                        }
                    }
                }
            }
        }
        if !refreshed && creds.expires_at.is_some_and(|e| e <= Utc::now()) {
            return Err("grok token expired; run `grok login`".into());
        }
    }
    parse_billing_json(&grok_fetch::get_billing_json(&creds.access_token, creds.user_id.as_deref())?)
}

pub fn parse_billing_json(raw: &str) -> Result<ProviderSnapshot, String> {
    let resp: BillingConfigResponse = serde_json::from_str(raw).map_err(|e| format!("grok billing parse: {e}"))?;
    let mut windows = Vec::new();
    if let Some(cfg) = resp.config.as_ref() {
        let pct = cfg.credit_usage_percent.or_else(|| {
            match (cfg.used.as_ref().map(|c| c.val), cfg.monthly_limit.as_ref().map(|c| c.val)) {
                (Some(u), Some(lim)) if lim > 0 => Some((u as f64 / lim as f64) * 100.0),
                _ => None,
            }
        });
        // productUsage (GrokBuild / GrokChat) is intentionally ignored; period alone cannot claim 0%.
        if pct.is_some() || cfg.current_period.is_some() || cfg.billing_period_end.is_some() {
            let (kind, label) = classify_period(cfg.current_period.as_ref());
            let resets_at = cfg
                .current_period
                .as_ref()
                .and_then(|p| p.end.as_deref())
                .filter(|s| !s.is_empty())
                .or_else(|| cfg.billing_period_end.as_deref().filter(|s| !s.is_empty()))
                .map(str::to_string);
            windows.push(snapshot::percent_window(kind, label, pct, resets_at));
        }
    }
    let unified = resp.config.as_ref().and_then(|c| c.is_unified_billing_user).unwrap_or(false);
    let missing_usage = !windows.is_empty() && windows.iter().all(|w| w.used_percent.is_none());
    let message = if missing_usage {
        Some(MISSING_USAGE.into())
    } else if windows.is_empty() && unified {
        Some("unified billing — vendor omitted weekly %".into())
    } else {
        resp.subscription_tier.filter(|s| !s.is_empty())
    };
    let mut snap = snapshot::finish_snapshot(ProviderId::Grok, windows, message, Utc::now());
    if missing_usage {
        snap.status = SnapshotStatus::Degraded;
    }
    Ok(snap)
}

fn classify_period(period: Option<&UsagePeriod>) -> (WindowKind, &'static str) {
    let t = period.and_then(|p| p.period_type.as_deref()).unwrap_or("").to_ascii_uppercase();
    if t.contains("MONTH") { (WindowKind::Monthly, "Month") }
    else if t.contains("DAY") { (WindowKind::Daily, "Daily") }
    else { (WindowKind::Weekly, "Week") }
}

#[derive(Debug, Deserialize)]
struct BillingConfigResponse {
    #[serde(default)]
    config: Option<BillingConfig>,
    #[serde(default, rename = "subscriptionTier")]
    subscription_tier: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BillingConfig {
    #[serde(default)] credit_usage_percent: Option<f64>,
    #[serde(default)] current_period: Option<UsagePeriod>,
    #[serde(default)] monthly_limit: Option<Cent>,
    #[serde(default)] used: Option<Cent>,
    #[serde(default)] billing_period_end: Option<String>,
    #[serde(default)] is_unified_billing_user: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct Cent { #[serde(default)] val: i64 }

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UsagePeriod {
    #[serde(rename = "type", default)] period_type: Option<String>,
    #[serde(default)] end: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::types::DataSource;

    #[test]
    fn parses_weekly_ignores_product_usage_and_handles_legacy_cents() {
        let live = r#"{"config":{"currentPeriod":{"type":"USAGE_PERIOD_TYPE_WEEKLY","end":"2026-08-06T12:36:54Z"},"creditUsagePercent":12.0,"productUsage":[{"product":"GrokBuild","usagePercent":40.0},{"product":"GrokChat","usagePercent":8.0}],"isUnifiedBillingUser":true}}"#;
        let snap = parse_billing_json(live).unwrap();
        assert_eq!((snap.provider_id, snap.source, snap.windows.len(), snap.windows[0].kind), (ProviderId::Grok, DataSource::Vendor, 1, WindowKind::Weekly));
        assert!((snap.primary_used_percent.unwrap() - 12.0).abs() < 0.01);
        assert!(snap.primary_resets_at.as_deref().unwrap().starts_with("2026-08-06"));

        let legacy = r#"{"config":{"monthlyLimit":{"val":2000},"used":{"val":500},"billingPeriodEnd":"2026-05-01T00:00:00Z"},"subscriptionTier":"SuperGrok"}"#;
        let l = parse_billing_json(legacy).unwrap();
        assert!((l.primary_used_percent.unwrap() - 25.0).abs() < 0.01);
        assert_eq!(l.message.as_deref(), Some("SuperGrok"));

        let zero = parse_billing_json(r#"{"config":{"creditUsagePercent":0,"currentPeriod":{"type":"USAGE_PERIOD_TYPE_WEEKLY","end":"2026-10-08T12:36:54Z"}}}"#).unwrap();
        assert_eq!((zero.status, zero.primary_used_percent), (SnapshotStatus::Ok, Some(0.0)));
    }

    #[test]
    fn omitted_percent_empty_and_unified_degrade_without_claiming_zero() {
        assert_eq!(parse_billing_json(r#"{"config":null}"#).unwrap().status, SnapshotStatus::Degraded);

        let omitted = parse_billing_json(r#"{"config":{"billingPeriodEnd":"2026-10-08T12:36:54Z","productUsage":[{"product":"GrokBuild","usagePercent":75}]}}"#).unwrap();
        assert_eq!((omitted.status, omitted.windows.len(), omitted.primary_used_percent), (SnapshotStatus::Degraded, 1, None));
        assert_eq!(omitted.primary_resets_at.as_deref(), Some("2026-10-08T12:36:54Z"));
        assert!(omitted.message.as_deref().unwrap().contains("unavailable"));

        let unified = parse_billing_json(r#"{"config":{"isUnifiedBillingUser":true,"prepaidBalance":{"val":0}}}"#).unwrap();
        assert_eq!((unified.status, unified.windows.is_empty()), (SnapshotStatus::Degraded, true));
        assert!(unified.message.as_deref().unwrap().to_ascii_lowercase().contains("unified"));
    }
}
