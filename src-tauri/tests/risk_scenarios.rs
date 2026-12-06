use std::{fs, sync::Once};
use tempfile::tempdir;
use token_usage_lib::application::service::AppCore;
use token_usage_lib::domain::token_usage::TokenUsageStatus;
use token_usage_lib::domain::types::{AppTheme, DataSource, PersistedState, ProviderId};
use token_usage_lib::infrastructure::store::{default_state, load_state, save_state, state_path};

static SKIP_NETWORK: Once = Once::new();
fn skip_network() { SKIP_NETWORK.call_once(|| std::env::set_var("TOKENUSAGE_SKIP_DIRECT_QUOTA", "1")); }

#[test]
fn risk_corrupt_and_empty_state_files_are_backed_up() {
    skip_network();
    for bad in ["{ not valid json !!!", ""] {
        let dir = tempdir().unwrap();
        let path = state_path(dir.path());
        fs::write(&path, bad).unwrap();
        let err = load_state(dir.path()).unwrap_err();
        assert!(err.contains("corrupt"), "{err}");
        assert!(!path.exists());
        assert!(path.with_file_name(format!("{}.corrupt", path.file_name().unwrap().to_string_lossy())).exists());
    }
}

#[test]
fn risk_legacy_partial_and_theme_migrations() {
    let dir = tempdir().unwrap();
    fs::write(state_path(dir.path()), r#"{"version":1,"settings":{"theme":"system","opacity":0.5,"window":{"x":1,"y":2,"width":300,"height":400},"hotkey":"Ctrl+Shift+U","autostart":true,"refresh_secs":45,"show_period":true,"use_tokscale":true,"claude":{"enabled":true,"limits":{"five_hour_tokens":1}}}}"#).unwrap();
    let loaded = load_state(dir.path()).unwrap();
    assert!(loaded.settings.autostart && loaded.settings.claude.enabled && (loaded.settings.opacity - 0.5).abs() < 0.001);
    assert_eq!(loaded.settings.notch, Default::default());
    save_state(dir.path(), &loaded).unwrap();
    let saved: serde_json::Value = serde_json::from_str(&fs::read_to_string(state_path(dir.path())).unwrap()).unwrap();
    assert!(saved["settings"].get("window").is_none()
        && saved["settings"].get("show_period").is_none()
        && saved["settings"].get("refresh_secs").is_none()
        && saved["settings"].get("hotkey").is_none()
        && saved["settings"].get("use_tokscale").is_none());
    assert_eq!(load_state(dir.path()).unwrap(), loaded);

    for (legacy, expected) in [(None, "liquid"), (Some("system"), "dark"), (Some("light"), "dark"), (Some("future"), "dark"), (Some("glass"), "glass"), (Some("liquid"), "liquid")] {
        let d = tempdir().unwrap();
        let mut v = serde_json::json!({"version":1,"settings":{"opacity":0.77,"autostart":true,"hover_detail":true}});
        if let Some(t) = legacy { v["settings"]["theme"] = serde_json::json!(t); }
        fs::write(state_path(d.path()), v.to_string()).unwrap();
        let s = load_state(d.path()).unwrap();
        assert_eq!((s.settings.opacity, s.settings.hover_detail), (0.77, true));
        save_state(d.path(), &s).unwrap();
        let out: serde_json::Value = serde_json::from_str(&fs::read_to_string(state_path(d.path())).unwrap()).unwrap();
        assert_eq!(out["settings"]["theme"], expected);
    }

    let d2 = tempdir().unwrap();
    let mut s = PersistedState { version: 2, settings: default_state().settings };
    s.settings.opacity = 0.05;
    save_state(d2.path(), &s).unwrap();
    let r = load_state(d2.path()).unwrap();
    assert!(r.version == 2 && r.settings.opacity >= 0.35);
}

#[test]
fn risk_appcore_settings_persistence_and_provider_rules() {
    skip_network();
    let dir = tempdir().unwrap();
    let core = AppCore::new(default_state(), dir.path().into());
    assert!(core.is_visible());
    core.set_visible(false);
    assert!(!core.is_visible());

    let snaps = core.refresh_all();
    assert!(!snaps.is_empty());
    assert!(snaps.iter().all(|s| {
        let vendor_only = match s.source {
            DataSource::Vendor => false,
            DataSource::Unavailable => true,
        };
        vendor_only
            && s.windows.is_empty()
            && s.primary_used_percent.is_none()
            && s.token_usage.as_ref().is_some_and(|t| {
                t.source == "local_records"
                    && t.status == TokenUsageStatus::Ready
                    && t.today.models.is_empty()
            })
    }));
    assert!(core.diagnostics().lines.iter().any(|l| l.contains("refreshed")));

    for theme in [AppTheme::Glass, AppTheme::Liquid, AppTheme::Dark] {
        core.set_theme(theme).unwrap();
        assert_eq!(load_state(dir.path()).unwrap().settings.theme, theme);
    }
    for v in [true, false] {
        core.set_always_show_notch(v).unwrap();
        assert_eq!(load_state(dir.path()).unwrap().settings.always_show_notch, v);
        core.set_show_animation(!v).unwrap();
        let st = load_state(dir.path()).unwrap().settings;
        assert_eq!((st.show_orbit, st.show_icon_glow), (!v, !v));
    }

    core.set_provider_enabled(ProviderId::Grok, false).unwrap();
    assert!(core.refresh_all().iter().all(|s| s.provider_id != ProviderId::Grok));
    core.set_provider_enabled(ProviderId::Codex, false).unwrap();
    core.set_provider_enabled(ProviderId::Agy, false).unwrap();
    assert!(core.set_provider_enabled(ProviderId::Claude, false).unwrap_err().to_ascii_lowercase().contains("at least one"));
}

#[test]
fn risk_failed_writes_preserve_memory_and_snapshots() {
    skip_network();
    let dir = tempdir().unwrap();
    let blocked = dir.path().join("blocked");
    fs::write(&blocked, "file").unwrap();
    let initial = default_state();
    type Mutation = fn(&AppCore) -> Result<(), String>;
    let mutations: [Mutation; 7] = [
        |c| c.set_opacity(0.5).map(|_| ()),
        |c| c.set_autostart(!default_state().settings.autostart),
        |c| c.set_hover_detail(!default_state().settings.hover_detail),
        |c| c.set_always_show_notch(true),
        |c| c.set_show_animation(false),
        |c| c.set_theme(AppTheme::Glass),
        |c| c.set_theme(AppTheme::Dark),
    ];
    for mutate in mutations {
        let core = AppCore::new(initial.clone(), blocked.clone());
        assert!(mutate(&core).is_err() && core.get_state() == initial);
    }
    let core = AppCore::new(initial.clone(), blocked);
    let snaps = core.refresh_all();
    assert!(core.set_provider_enabled(ProviderId::Grok, false).is_err());
    assert_eq!((core.get_state(), core.get_snapshots()), (initial, snaps));
}
