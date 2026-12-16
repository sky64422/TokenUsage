use crate::domain::constants::clamp_opacity;
use crate::domain::types::{
    AppSettings, AppTheme, DataSource, DiagnosticsSnapshot, PersistedState,
    ProviderId, ProviderSnapshot, SnapshotStatus,
};
use crate::infrastructure::store::save_state;
use chrono::Utc;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

const DIAG_CAP: usize = 40;

fn encode_theme(theme: AppTheme) -> u8 {
    match theme {
        AppTheme::Dark => 0,
        AppTheme::Glass => 1,
        AppTheme::Liquid => 2,
    }
}

fn decode_theme(code: u8) -> AppTheme {
    match code {
        1 => AppTheme::Glass,
        2 => AppTheme::Liquid,
        _ => AppTheme::Dark,
    }
}

pub struct AppCore {
    inner: Mutex<CoreInner>,
    visible: AtomicBool,
    theme: AtomicU8,
    always_show_notch: AtomicBool,
}

struct CoreInner {
    state: PersistedState,
    app_data_dir: PathBuf,
    snapshots: HashMap<ProviderId, ProviderSnapshot>,
    diag: VecDeque<String>,
    settings_rev: u64,
}

impl AppCore {
    pub fn new(state: PersistedState, app_data_dir: PathBuf) -> Arc<Self> {
        let theme = encode_theme(state.settings.theme);
        let always_show = state.settings.always_show_notch;
        Arc::new(Self {
            inner: Mutex::new(CoreInner {
                state,
                app_data_dir,
                snapshots: HashMap::new(),
                diag: VecDeque::new(),
                settings_rev: 0,
            }),
            visible: AtomicBool::new(true),
            theme: AtomicU8::new(theme),
            always_show_notch: AtomicBool::new(always_show),
        })
    }

    fn lock(&self) -> MutexGuard<'_, CoreInner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn get_state(&self) -> PersistedState {
        self.lock().state.clone()
    }

    pub fn get_snapshots(&self) -> Vec<ProviderSnapshot> {
        ordered_snapshots(&self.lock().snapshots)
    }

    pub fn set_visible(&self, visible: bool) {
        self.visible.store(visible, Ordering::Relaxed);
    }

    #[inline]
    pub fn is_visible(&self) -> bool {
        self.visible.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn theme(&self) -> AppTheme {
        decode_theme(self.theme.load(Ordering::Acquire))
    }

    #[inline]
    pub fn always_show_notch(&self) -> bool {
        self.always_show_notch.load(Ordering::Acquire)
    }

    #[inline]
    pub fn is_live_glass_visible(&self) -> bool {
        self.is_visible() && matches!(self.theme(), AppTheme::Glass | AppTheme::Liquid)
    }

    pub fn refresh_all(&self) -> Vec<ProviderSnapshot> {
        let (enabled, app_data_dir, rev) = {
            let guard = self.lock();
            let enabled = guard.state.settings.enabled_provider_ids();
            (enabled, guard.app_data_dir.clone(), guard.settings_rev)
        };

        let fetched: Vec<(ProviderId, Result<ProviderSnapshot, String>)> =
            std::thread::scope(|scope| {
                let handles: Vec<_> = enabled
                    .iter()
                    .copied()
                    .map(|id| {
                        scope.spawn(move || {
                            (
                                id,
                                crate::infrastructure::providers::quota::fetch(id),
                            )
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .zip(enabled.iter().copied())
                    .map(|(h, id)| {
                        h.join()
                            .unwrap_or_else(|_| (id, Err("refresh panicked".into())))
                    })
                    .collect()
            });

        let mut next = HashMap::new();
        let mut source_notes: Vec<String> = Vec::new();
        for (id, result) in fetched {
            match result {
                Ok(snap) => {
                    source_notes.push(format!("{}:vendor", id.as_str()));
                    next.insert(id, snap);
                }
                Err(e) => {
                    let safe = sanitize_error_message(&e);
                    source_notes.push(format!("{}:vendor_fail({})", id.as_str(), safe));
                    source_notes.push(format!("{}:unavailable", id.as_str()));
                    next.insert(id, missing_quota_snapshot(id, Some(safe.as_str())));
                }
            }
        }

        for (id, snapshot) in &mut next {
            snapshot.token_usage = Some(crate::infrastructure::token_usage::snapshot(*id, &snapshot.windows));
        }
        let mut guard = self.lock();
        let current_enabled = guard.state.settings.enabled_provider_ids();
        next.retain(|id, _| current_enabled.contains(id));
        if guard.settings_rev != rev {
            for (id, snap) in next {
                guard.snapshots.entry(id).or_insert(snap);
            }
            guard.snapshots.retain(|id, _| current_enabled.contains(id));
        } else {
            guard.snapshots = next;
        }
        let count = guard.snapshots.len();
        push_diag(
            &mut guard.diag,
            format!(
                "{} refreshed {} providers · [{}] (dir={})",
                Utc::now().to_rfc3339(),
                count,
                source_notes.join(" "),
                app_data_dir.display()
            ),
        );
        ordered_snapshots(&guard.snapshots)
    }

    pub fn persist(&self) -> Result<(), String> {
        let guard = self.lock();
        save_state(&guard.app_data_dir, &guard.state)
    }

    fn mutate_settings<T>(
        &self,
        f: impl FnOnce(&mut AppSettings) -> T,
    ) -> Result<T, String> {
        let mut guard = self.lock();
        let mut next = guard.state.clone();
        let out = f(&mut next.settings);
        save_state(&guard.app_data_dir, &next)?;
        guard.state = next;
        guard.settings_rev = guard.settings_rev.wrapping_add(1);
        self.theme
            .store(encode_theme(guard.state.settings.theme), Ordering::Release);
        self.always_show_notch
            .store(guard.state.settings.always_show_notch, Ordering::Release);
        Ok(out)
    }

    pub fn set_opacity(&self, opacity: f64) -> Result<f64, String> {
        let opacity = clamp_opacity(opacity);
        self.mutate_settings(|s| {
            s.opacity = opacity;
            opacity
        })
    }

    pub fn set_autostart(&self, enabled: bool) -> Result<(), String> {
        self.mutate_settings(|s| {
            s.autostart = enabled;
        })
    }

    pub fn set_theme(&self, theme: AppTheme) -> Result<(), String> {
        self.mutate_settings(|s| s.theme = theme)
    }

    pub fn set_hover_detail(&self, enabled: bool) -> Result<(), String> {
        self.mutate_settings(|s| {
            s.hover_detail = enabled;
        })
    }

    pub fn set_always_show_notch(&self, enabled: bool) -> Result<(), String> {
        self.mutate_settings(|s| {
            s.always_show_notch = enabled;
        })
    }

    pub fn set_show_animation(&self, enabled: bool) -> Result<(), String> {
        self.mutate_settings(|s| {
            s.show_orbit = enabled;
            s.show_icon_glow = enabled;
        })
    }

    pub fn set_notch_placement(
        &self,
        placement: crate::domain::notch::NotchPlacement,
    ) -> Result<(), String> {
        placement.validate()?;
        let mut guard = self.lock();
        let mut next = guard.state.clone();
        next.settings.notch = placement;
        save_state(&guard.app_data_dir, &next)?;
        guard.state = next;
        Ok(())
    }

    pub fn set_provider_enabled(
        &self,
        id: ProviderId,
        enabled: bool,
    ) -> Result<Vec<ProviderSnapshot>, String> {
        {
            let mut guard = self.lock();
            if !enabled {
                let others_on = ProviderId::all().into_iter().any(|other| {
                    other != id && guard.state.settings.provider_config(other).enabled
                });
                if !others_on {
                    return Err("Keep at least one provider visible".into());
                }
            }
            let mut next = guard.state.clone();
            next.settings.provider_config_mut(id).enabled = enabled;
            save_state(&guard.app_data_dir, &next)?;
            guard.state = next;
            guard.settings_rev = guard.settings_rev.wrapping_add(1);
            if !enabled {
                guard.snapshots.remove(&id);
            }
        }
        Ok(self.refresh_all())
    }

    pub fn diagnostics(&self) -> DiagnosticsSnapshot {
        let guard = self.lock();
        let mut lines: Vec<String> = guard.diag.iter().cloned().collect();
        for (id, snap) in &guard.snapshots {
            lines.push(format!(
                "{}: status={:?} source={:?} windows={} msg={}",
                id.as_str(),
                snap.status,
                snap.source,
                snap.windows.len(),
                snap.message.clone().unwrap_or_default()
            ));
        }
        DiagnosticsSnapshot { lines }
    }

    pub fn note_diag(&self, message: impl Into<String>) {
        let mut guard = self.lock();
        push_diag(&mut guard.diag, message.into());
    }
}

fn sanitize_error_message(err: &str) -> String {
    let safe = err.replace('\n', " ");
    safe.chars().take(120).collect()
}

fn push_diag(diag: &mut VecDeque<String>, message: String) {
    if diag.len() >= DIAG_CAP {
        diag.pop_front();
    }
    diag.push_back(message);
}

fn ordered_snapshots(map: &HashMap<ProviderId, ProviderSnapshot>) -> Vec<ProviderSnapshot> {
    ProviderId::all()
        .into_iter()
        .filter_map(|id| map.get(&id).cloned())
        .collect()
}

fn missing_quota_snapshot(id: ProviderId, vendor_err: Option<&str>) -> ProviderSnapshot {
    let err = vendor_err.unwrap_or("");
    let lower = err.to_ascii_lowercase();
    let auth = lower.contains("auth")
        || lower.contains("login")
        || lower.contains("expired")
        || lower.contains("credentials");
    let message = if !err.is_empty() {
        err.to_string()
    } else {
        match id {
            ProviderId::Claude => "No Claude quota — login with `claude` CLI".into(),
            ProviderId::Codex => "No Codex quota — login with `codex` CLI".into(),
            ProviderId::Agy => "No Antigravity quota - sign in with `agy`".into(),
            ProviderId::Grok => "No Grok quota — login with `grok` CLI".into(),
        }
    };
    ProviderSnapshot {
        token_usage: None,
        provider_id: id,
        display_name: id.display_name().into(),
        windows: vec![],
        status: if auth {
            SnapshotStatus::AuthRequired
        } else {
            SnapshotStatus::Unavailable
        },
        source: DataSource::Unavailable,
        as_of: Utc::now().to_rfc3339(),
        message: Some(message),
        primary_resets_at: None,
        primary_used_percent: None,
    }
}
