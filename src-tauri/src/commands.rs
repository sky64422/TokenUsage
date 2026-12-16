use crate::domain::types::{
    AppTheme, DiagnosticsSnapshot, PersistedState, ProviderId, ProviderSnapshot,
};
use crate::infrastructure::window_ctl;
use crate::state::AppHandleState;
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};

#[tauri::command]
pub fn get_provider_activity(app: AppHandle) -> Vec<crate::domain::activity::ProviderActivity> {
    crate::infrastructure::activity::get(&app)
}

#[tauri::command]
pub fn get_notch_reveal(app: AppHandle) -> Result<bool, String> {
    crate::infrastructure::notch_window::get_reveal(&app)
}

#[tauri::command]
pub fn set_notch_focus(app: AppHandle, focused: bool) -> Result<bool, String> {
    crate::infrastructure::notch_window::set_focus(&app, focused)
}

#[tauri::command]
pub fn get_notch_monitors(
    app: AppHandle,
) -> Result<Vec<crate::domain::notch::MonitorArea>, String> {
    crate::infrastructure::notch_window::monitors(&app)
}

#[tauri::command]
pub fn set_notch_placement(
    app: AppHandle,
    state: State<'_, AppHandleState>,
    placement: crate::domain::notch::NotchPlacement,
) -> Result<crate::domain::notch::NotchLayout, String> {
    let prev = state.core.get_state().settings.notch;
    state.core.set_notch_placement(placement)?;
    match crate::infrastructure::notch_window::apply(&app, None) {
        Ok(layout) => Ok(layout),
        Err(e) => {
            let _ = state.core.set_notch_placement(prev);
            Err(e)
        }
    }
}

#[tauri::command]
pub fn begin_notch_drag(app: AppHandle, id: u64) -> Result<(), String> {
    crate::infrastructure::notch_window::begin_drag(&app, id)
}
#[tauri::command]
pub fn finish_notch_drag(app: AppHandle, id: u64, cancel: bool) -> Result<(), String> {
    crate::infrastructure::notch_window::finish_drag(&app, id, cancel)
}

#[tauri::command]
pub fn yield_notch_focus(
    window: WebviewWindow,
    forward_escape: Option<bool>,
) -> Result<(), String> {
    crate::infrastructure::notch_window::yield_focus(&window, forward_escape.unwrap_or(false))
}

#[tauri::command]
pub fn set_notch_toast(
    app: AppHandle,
    active: bool,
) -> Result<crate::domain::notch::NotchLayout, String> {
    crate::infrastructure::notch_window::set_toast(&app, active)
}

#[tauri::command]
pub fn set_notch_surface(
    app: AppHandle,
    revision: u64,
    expanded: bool,
    height: f64,
    target: Option<f64>,
) -> Result<crate::domain::notch::NotchLayout, String> {
    crate::infrastructure::notch_window::apply(&app, Some((revision, expanded, height, target)))
}

#[tauri::command]
pub fn get_state(state: State<'_, AppHandleState>) -> PersistedState {
    state.core.get_state()
}

#[tauri::command]
pub fn get_snapshots(state: State<'_, AppHandleState>) -> Vec<ProviderSnapshot> {
    state.core.get_snapshots()
}

#[tauri::command]
pub fn set_opacity(state: State<'_, AppHandleState>, opacity: f64) -> Result<f64, String> {
    state.core.set_opacity(opacity)
}

#[tauri::command]
pub fn set_theme(state: State<'_, AppHandleState>, theme: AppTheme) -> Result<(), String> {
    state.core.set_theme(theme)
}

pub(crate) const fn should_enable_os_autostart(is_debug: bool, enabled: bool) -> bool {
    !is_debug && enabled
}

// Release-only enable: registering target/debug breaks login when Vite is not running.
pub(crate) fn sync_os_autostart(app: &AppHandle, enabled: bool) -> Result<(), String> {
    use tauri_plugin_autostart::ManagerExt;
    let autostart = app.autolaunch();
    if cfg!(debug_assertions) {
        if !enabled {
            let _ = autostart.disable();
        }
        return Ok(());
    }
    if should_enable_os_autostart(false, enabled) {
        autostart.enable().map_err(|e| e.to_string())?;
    } else {
        autostart.disable().map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
pub fn set_autostart(
    app: AppHandle,
    state: State<'_, AppHandleState>,
    enabled: bool,
) -> Result<(), String> {
    sync_os_autostart(&app, enabled)?;
    state.core.set_autostart(enabled)
}

#[tauri::command]
pub fn set_hover_detail(state: State<'_, AppHandleState>, enabled: bool) -> Result<(), String> {
    state.core.set_hover_detail(enabled)
}

#[tauri::command]
pub fn set_always_show_notch(
    app: AppHandle,
    state: State<'_, AppHandleState>,
    enabled: bool,
) -> Result<(), String> {
    state.core.set_always_show_notch(enabled)?;
    if enabled {
        let _ = crate::infrastructure::notch_window::set_focus(&app, true);
    }
    Ok(())
}

#[tauri::command]
pub fn set_show_animation(state: State<'_, AppHandleState>, enabled: bool) -> Result<(), String> {
    state.core.set_show_animation(enabled)
}

#[tauri::command]
pub async fn set_provider_enabled(
    app: AppHandle,
    state: State<'_, AppHandleState>,
    provider: ProviderId,
    enabled: bool,
) -> Result<Vec<ProviderSnapshot>, String> {
    let core = Arc::clone(&state.core);
    let snaps = tokio::task::spawn_blocking(move || core.set_provider_enabled(provider, enabled))
        .await
        .map_err(|e| e.to_string())??;
    let _ = app.emit("snapshots-updated", &snaps);
    Ok(snaps)
}

#[tauri::command]
pub fn quit_app(app: AppHandle) {
    app.exit(0);
}

#[tauri::command]
pub fn get_diagnostics(state: State<'_, AppHandleState>) -> DiagnosticsSnapshot {
    state.core.diagnostics()
}

#[tauri::command]
pub async fn check_for_updates(app: AppHandle) -> Result<bool, String> {
    crate::infrastructure::updater::check_and_install_update(&app).await
}

#[tauri::command]
pub fn get_pending_update(app: AppHandle) -> Option<crate::infrastructure::updater::UpdateInfo> {
    crate::infrastructure::updater::get_pending_update_info(&app)
}

pub fn show_from_handle(app: &AppHandle) {
    let Some(state) = app.try_state::<AppHandleState>() else {
        return;
    };
    let Ok(window) = window_ctl::main_window(app) else {
        return;
    };
    let _ = window_ctl::show_window(&window);
    state.core.set_visible(true);
    let _ = app.emit("widget-visibility", true);
    let app = app.clone();
    let core = Arc::clone(&state.core);
    tauri::async_runtime::spawn(async move {
        crate::infrastructure::poll::refresh_and_emit(&app, core).await;
    });
}

#[cfg(test)]
mod tests {
    use super::should_enable_os_autostart;

    #[test]
    fn debug_builds_never_enable_os_autostart() {
        assert!(!should_enable_os_autostart(true, true));
        assert!(!should_enable_os_autostart(true, false));
        assert!(should_enable_os_autostart(false, true));
        assert!(!should_enable_os_autostart(false, false));
    }
}
