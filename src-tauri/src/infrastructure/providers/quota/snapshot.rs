use crate::domain::types::{
    DataSource, ProviderId, ProviderSnapshot, SnapshotStatus, UsageUnit, UsageWindow, WindowKind,
};
use chrono::{DateTime, TimeZone, Utc};
use serde_json::Value;

pub fn percent_window(
    kind: WindowKind,
    label: impl Into<String>,
    raw_pct: Option<f64>,
    resets_at: Option<String>,
) -> UsageWindow {
    let label = label.into();
    let finite_pct = raw_pct.filter(|v| v.is_finite());
    let over = finite_pct.is_some_and(|v| v > 100.0);
    let used_percent = finite_pct.map(|v| v.clamp(0.0, 100.0));
    UsageWindow {
        group: None,
        kind,
        used: used_percent.unwrap_or(0.0),
        limit: Some(100.0),
        unit: UsageUnit::Percent,
        resets_at,
        used_percent,
        label: Some(if over { format!("{label} · over") } else { label }),
    }
}

pub fn parse_timestamp_value(v: &Value, accept_ms: bool, accept_any_str: bool) -> Option<String> {
    let to_rfc = |n: i64| {
        let secs = if accept_ms && n > 10_000_000_000 { n / 1000 } else { n };
        Utc.timestamp_opt(secs, 0).single().map(|d| d.to_rfc3339())
    };
    if let Some(n) = v.as_i64() {
        return to_rfc(n);
    }
    if let Some(n) = v.as_f64() {
        return to_rfc(n as i64);
    }
    let s = v.as_str().filter(|s| !s.is_empty())?;
    if let Ok(n) = s.parse::<i64>() {
        return to_rfc(n);
    }
    (accept_any_str || DateTime::parse_from_rfc3339(s).is_ok()).then(|| s.to_string())
}

pub fn finish_snapshot(
    id: ProviderId,
    windows: Vec<UsageWindow>,
    message: Option<String>,
    now: DateTime<Utc>,
) -> ProviderSnapshot {
    let primary = windows.iter().find(|w| w.used_percent.is_some());
    let primary_used_percent = primary.and_then(|w| w.used_percent);
    let primary_resets_at = primary
        .map(|w| w.resets_at.clone())
        .unwrap_or_else(|| windows.iter().find_map(|w| w.resets_at.clone()));
    let status = if windows.is_empty() { SnapshotStatus::Degraded } else { SnapshotStatus::Ok };
    ProviderSnapshot {
        token_usage: None,
        provider_id: id,
        display_name: id.display_name().into(),
        windows,
        status,
        source: DataSource::Vendor,
        as_of: now.to_rfc3339(),
        message,
        primary_resets_at,
        primary_used_percent,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_is_degraded_and_primary_picks_top_window() {
        let now = Utc.with_ymd_and_hms(2026, 8, 1, 0, 0, 0).unwrap();
        let empty = finish_snapshot(ProviderId::Grok, vec![], None, now);
        assert_eq!((empty.status, empty.source, empty.primary_used_percent), (SnapshotStatus::Degraded, DataSource::Vendor, None));

        let snap = finish_snapshot(
            ProviderId::Claude,
            vec![
                percent_window(WindowKind::Weekly, "Week", Some(20.0), Some("2026-08-10T00:00:00Z".into())),
                percent_window(WindowKind::Weekly, "Week", Some(55.0), Some("2026-08-02T00:00:00Z".into())),
            ],
            Some("top".into()),
            now,
        );
        assert_eq!(snap.status, SnapshotStatus::Ok);
        assert!((snap.primary_used_percent.unwrap() - 20.0).abs() < 0.01);
        assert!(snap.primary_resets_at.as_deref().unwrap().starts_with("2026-08-10"));
        assert_eq!(snap.message.as_deref(), Some("top"));
    }
}
