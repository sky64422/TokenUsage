use super::liquid_capture::{CapturePadding, CaptureWorker, FrameKey};
use crate::state::AppHandleState;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{Manager, State, WebviewWindow};

const MAX_CAPTURE_PIXELS: u64 = super::liquid_capture::MAX_FRAME_PIXELS;
const CAPTURE_LEASE: Duration = Duration::from_millis(80);
const LEASE_CHECK: Duration = Duration::from_millis(20);

#[derive(Default)]
pub struct LiquidBackdrop(Mutex<BackdropState>, CaptureWorker);
#[derive(Default)]
struct BackdropState { lease: Option<Lease>, watching: bool, in_flight: usize, release_pending: bool }
struct Lease { hwnd: usize, original: u32, renewed: Instant }

pub fn reset_on_load(view: &tauri::Webview) {
    let Some(window) = view.get_webview_window("main") else { return; };
    #[cfg(windows)]
    if super::liquid_wgc::enabled() {
        if let Err(e) = destroy_liquid_backdrop(window) { eprintln!("WGC navigation reset: {e}"); }
        return;
    }
    if let Err(e) = release_liquid_backdrop_sync(window) { eprintln!("Liquid backdrop reset: {e}"); }
}

#[tauri::command]
pub fn log_capture_event(state: State<'_, AppHandleState>, tag: String, message: String) -> Result<(), String> {
    crate::infrastructure::capture_log::log_event(&tag, &message);
    state.core.note_diag(format!("[{tag}] {message}"));
    Ok(())
}

pub(crate) fn release_liquid_backdrop_sync(window: WebviewWindow) -> Result<(), String> {
    #[cfg(windows)]
    if super::liquid_wgc::enabled() { return Ok(()); }
    if let Some(state) = window.try_state::<LiquidBackdrop>() {
        let mut g = state.0.lock().map_err(|e| e.to_string())?;
        if g.in_flight > 0 { g.release_pending = true; return Ok(()); }
        if let Some(l) = g.lease.as_ref() {
            set_affinity(l.hwnd, l.original, "release_backdrop")?;
            g.lease = None;
        }
        g.release_pending = false;
    }
    Ok(())
}

#[tauri::command]
pub async fn release_liquid_backdrop(window: WebviewWindow) -> Result<(), String> { release_liquid_backdrop_sync(window) }

#[tauri::command]
pub fn destroy_liquid_backdrop(window: WebviewWindow) -> Result<(), String> {
    release_liquid_backdrop_sync(window.clone())?;
    if let Some(state) = window.try_state::<LiquidBackdrop>() { state.1.reset()?; }
    Ok(())
}

#[cfg(windows)]
struct InFlight(WebviewWindow);
#[cfg(windows)]
impl Drop for InFlight {
    fn drop(&mut self) {
        let pending = match self.0.state::<LiquidBackdrop>().0.lock() {
            Ok(mut g) => { g.in_flight = g.in_flight.saturating_sub(1); g.release_pending && g.in_flight == 0 }
            Err(_) => false,
        };
        if pending { let _ = release_liquid_backdrop_sync(self.0.clone()); }
    }
}

#[cfg(windows)]
fn set_affinity(hwnd: usize, value: u32, reason: &str) -> Result<(), String> {
    use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::{SetWindowDisplayAffinity, WINDOW_DISPLAY_AFFINITY}};
    crate::infrastructure::capture_log::log_event("AFFINITY", &format!("SetWindowDisplayAffinity(0x{value:02X}) reason={reason} hwnd=0x{hwnd:X}"));
    unsafe { SetWindowDisplayAffinity(HWND(hwnd as *mut _), WINDOW_DISPLAY_AFFINITY(value)) }.map_err(|e| format!("Liquid capture exclusion: {e}"))
}
#[cfg(not(windows))]
fn set_affinity(_: usize, _: u32, _: &str) -> Result<(), String> { Ok(()) }

#[cfg(windows)]
fn live_window(hwnd: usize) -> bool {
    unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(windows::Win32::Foundation::HWND(hwnd as *mut _))).as_bool() }
}
#[cfg(not(windows))]
fn live_window(_: usize) -> bool { false }

fn watch_lease(window: WebviewWindow) {
    std::thread::spawn(move || loop {
        std::thread::sleep(LEASE_CHECK);
        let state = window.state::<LiquidBackdrop>();
        let mut g = state.0.lock().unwrap_or_else(|p| p.into_inner());
        if g.in_flight > 0 || g.lease.as_ref().is_some_and(|l| l.renewed.elapsed() < CAPTURE_LEASE) { continue; }
        if let Some(l) = g.lease.as_ref() {
            let (hwnd, original) = (l.hwnd, l.original);
            match set_affinity(hwnd, original, "lease_expired") {
                Ok(()) => { g.lease = None; }
                Err(e) => {
                    window.state::<AppHandleState>().core.note_diag(e);
                    if live_window(hwnd) { continue; }
                    g.lease = None;
                }
            }
        }
        g.watching = false;
        break;
    });
}

fn valid_region(x: u32, y: u32, width: u32, height: u32, cw: u32, ch: u32) -> Result<bool, String> {
    let (Some(r), Some(b)) = (x.checked_add(width), y.checked_add(height)) else {
        return Err("Liquid capture region overflow".into());
    };
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_CAPTURE_PIXELS {
        return Err("Invalid Liquid capture dimensions".into());
    }
    Ok(r <= cw && b <= ch)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn capture_liquid_backdrop(
    window: WebviewWindow, state: State<'_, AppHandleState>,
    x: u32, y: u32, width: u32, height: u32, surface: Option<u8>, generation: Option<u64>,
    dragging: Option<bool>, padding: Option<u32>, cache_padding: Option<u32>, active_surfaces: Option<u8>,
) -> Result<tauri::ipc::Response, String> {
    if !state.core.is_live_glass_visible() { return Err("Desktop capture requires a live glass theme".into()); }
    if surface.is_some_and(|s| s > 1) || (surface.is_some() && generation.is_none()) {
        return Err("Invalid Liquid surface generation".into());
    }
    let image = padding.unwrap_or(0);
    let pad = CapturePadding { image, cache: cache_padding.unwrap_or(image) };
    super::liquid_capture::padded_key(FrameKey { x: 0, y: 0, width, height, generation: 0 }, pad.image)?;
    let size = window.inner_size().map_err(|e| e.to_string())?;
    if !valid_region(x, y, width, height, size.width, size.height)? {
        return Ok(tauri::ipc::Response::new(Vec::<u8>::new()));
    }
    #[cfg(windows)]
    {
        let hwnd = window.hwnd().map_err(|e| e.to_string())?.0 as usize;
        let backdrop = window.state::<LiquidBackdrop>();
        let (drag, active, gen) = (dragging.unwrap_or(false), active_surfaces.unwrap_or(3), generation.unwrap_or(0));
        if super::liquid_wgc::enabled() {
            let bytes = backdrop.1.frame(hwnd, FrameKey { x: x as i32, y: y as i32, width, height, generation: gen }, surface, drag, pad, active)
                .await.inspect_err(|e| state.core.note_diag(e.clone()))?;
            return Ok(tauri::ipc::Response::new(bytes));
        }
        let pos = window.inner_position().map_err(|e| e.to_string())?;
        {
            let mut g = backdrop.0.lock().map_err(|e| e.to_string())?;
            if g.lease.is_none() {
                set_affinity(hwnd, windows::Win32::UI::WindowsAndMessaging::WDA_EXCLUDEFROMCAPTURE.0, "capture_start")
                    .inspect_err(|e| state.core.note_diag(e.clone()))?;
                g.lease = Some(Lease { hwnd, original: 0, renewed: Instant::now() });
                if !g.watching { g.watching = true; watch_lease(window.clone()); }
                unsafe { windows::Win32::Graphics::Dwm::DwmFlush().map_err(|e| e.to_string())?; }
            }
            g.lease.as_mut().unwrap().renewed = Instant::now();
            g.release_pending = false;
            g.in_flight += 1;
        }
        let _flight = InFlight(window.clone());
        let gx = i32::try_from(x).ok().and_then(|dx| pos.x.checked_add(dx)).ok_or("Liquid capture coordinate overflow")?;
        let gy = i32::try_from(y).ok().and_then(|dy| pos.y.checked_add(dy)).ok_or("Liquid capture coordinate overflow")?;
        let bytes = backdrop.1.frame(hwnd, FrameKey { x: gx, y: gy, width, height, generation: gen }, surface, drag, pad, active)
            .await.inspect_err(|e| state.core.note_diag(e.clone()))?;
        Ok(tauri::ipc::Response::new(bytes))
    }
    #[cfg(not(windows))]
    Err("Live Liquid backdrop requires Windows".into())
}

#[derive(Clone, Debug, serde::Deserialize, PartialEq)]
pub struct BackdropSurface { pub slot: u8, pub x: f32, pub y: f32, pub width: f32, pub height: f32, pub edge: Option<String>, pub radius: f32, pub blur: f32 }
#[tauri::command]
pub async fn begin_liquid_backdrop() -> Result<u64, String> { Ok(1) }
#[tauri::command]
pub async fn sync_liquid_backdrop(_session: u64, _revision: u64, _surfaces: Vec<BackdropSurface>) -> Result<(), String> { Ok(()) }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounds_and_lease_invariants() {
        assert_eq!(valid_region(268, 372, 56, 376, 324, 1120), Ok(true));
        assert_eq!(valid_region(300, 0, 56, 1, 324, 1120), Ok(false));
        for (x, y, w, h) in [(0, 0, 0, 1), (u32::MAX, 0, 1, 1), (0, 0, 2048, 2048)] {
            assert!(valid_region(x, y, w, h, 324, 1120).is_err());
        }
        assert!(CAPTURE_LEASE <= Duration::from_millis(100) && LEASE_CHECK < CAPTURE_LEASE);
    }
}
