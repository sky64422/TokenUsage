//! Window-event hints for the backdrop; WGC frame arrival also notifies here.
use super::liquid_capture::FrameKey;
use std::sync::{atomic::{AtomicU64, Ordering}, Mutex, OnceLock};
use std::time::Instant;
use tauri::Emitter;

static APP: OnceLock<tauri::AppHandle> = OnceLock::new();
static EPOCH: OnceLock<Instant> = OnceLock::new();
static LAST_FRAME_NOTIFY_MS: AtomicU64 = AtomicU64::new(0);
static REGIONS: Mutex<[Option<FrameKey>; 2]> = Mutex::new([None, None]);
const FRAME_NOTIFY_MIN_MS: u64 = 12;

pub fn notify_frame() {
    let Some(app) = APP.get() else { return; };
    let now = EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1;
    let prev = LAST_FRAME_NOTIFY_MS.load(Ordering::Relaxed);
    if prev != 0 && now.saturating_sub(prev) < FRAME_NOTIFY_MIN_MS { return; }
    if LAST_FRAME_NOTIFY_MS.compare_exchange(prev, now, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
        let _ = app.emit("liquid-backdrop-changed", ());
    }
}

pub fn record_region(slot: usize, key: FrameKey) {
    if let Ok(mut regions) = REGIONS.lock() { regions[slot] = Some(key); }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::{cell::RefCell, collections::HashMap, time::{Duration, Instant}};
    use tauri::{Emitter, Manager};
    use windows::Win32::{Foundation::{HWND, RECT}, UI::{Accessibility::*, WindowsAndMessaging::*}};

    const EVENT_INTERVAL: Duration = Duration::from_millis(33);
    const MAX_TRACKED_WINDOWS: usize = 512;
    struct Watcher { app: tauri::AppHandle, previous: HashMap<isize, RECT>, last_emit: Option<Instant>, timer: usize }
    thread_local! { static WATCHER: RefCell<Option<Watcher>> = const { RefCell::new(None) }; }

    fn emit(w: &mut Watcher) {
        w.last_emit = Some(Instant::now());
        let _ = w.app.emit("liquid-backdrop-changed", ());
    }
    unsafe extern "system" fn trailing(_: HWND, _: u32, id: usize, _: u32) {
        let _ = KillTimer(None, id);
        WATCHER.with(|c| if let Some(w) = c.borrow_mut().as_mut() { w.timer = 0; emit(w); });
    }
    fn overlaps(a: RECT, b: FrameKey) -> bool {
        i64::from(a.left) < i64::from(b.x) + i64::from(b.width) && i64::from(a.right) > i64::from(b.x)
            && i64::from(a.top) < i64::from(b.y) + i64::from(b.height) && i64::from(a.bottom) > i64::from(b.y)
    }

    unsafe extern "system" fn changed(_: HWINEVENTHOOK, event: u32, hwnd: HWND, obj: i32, child: i32, _: u32, _: u32) {
        if hwnd.0.is_null() || obj != OBJID_WINDOW.0 || child != 0
            || !matches!(event, EVENT_SYSTEM_FOREGROUND | EVENT_OBJECT_SHOW | EVENT_OBJECT_HIDE | EVENT_OBJECT_DESTROY | EVENT_OBJECT_LOCATIONCHANGE)
            || (event != EVENT_OBJECT_DESTROY && GetAncestor(hwnd, GA_ROOT) != hwnd)
        { return; }
        WATCHER.with(|cell| {
            let Ok(mut guard) = cell.try_borrow_mut() else { return; };
            let Some(w) = guard.as_mut() else { return; };
            let mut rect = RECT::default();
            let current = (event != EVENT_OBJECT_DESTROY && GetWindowRect(hwnd, &mut rect).is_ok()).then_some(rect);
            let old = w.previous.remove(&(hwnd.0 as isize));
            if let Some(r) = current {
                if w.previous.len() >= MAX_TRACKED_WINDOWS { w.previous.clear(); }
                w.previous.insert(hwnd.0 as isize, r);
            }
            if !w.app.state::<crate::state::AppHandleState>().core.is_live_glass_visible() { return; }
            let Ok(regions) = REGIONS.lock() else { return; };
            let relevant = old.is_none() || regions.iter().flatten().any(|k| old.is_some_and(|r| overlaps(r, *k)) || current.is_some_and(|r| overlaps(r, *k)));
            drop(regions);
            if !relevant || w.timer != 0 { return; }
            if let Some(rem) = w.last_emit.and_then(|t| EVENT_INTERVAL.checked_sub(t.elapsed())) {
                w.timer = SetTimer(None, 0, rem.as_millis() as u32 + 1, Some(trailing));
                if w.timer != 0 { return; }
            }
            emit(w);
        });
    }

    pub fn start(app: tauri::AppHandle) {
        let _ = APP.set(app.clone());
        let _ = std::thread::Builder::new().name("liquid-events".into()).spawn(move || unsafe {
            WATCHER.with(|c| *c.borrow_mut() = Some(Watcher { app, previous: HashMap::new(), last_emit: None, timer: 0 }));
            let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
            let hooks = [
                SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(changed), 0, 0, flags),
                SetWinEventHook(EVENT_OBJECT_DESTROY, EVENT_OBJECT_LOCATIONCHANGE, None, Some(changed), 0, 0, flags),
            ];
            if hooks.iter().all(|h| !h.0.is_null()) {
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            for h in hooks { if !h.0.is_null() { let _ = UnhookWinEvent(h); } }
            WATCHER.with(|c| *c.borrow_mut() = None);
        });
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn overlap_handles_negative_monitors_and_excludes_touching_edges() {
            let key = FrameKey { x: -100, y: 20, width: 64, height: 100, generation: 0 };
            let r = |left, right| RECT { left, right, top: 30, bottom: 60 };
            assert!(overlaps(r(-80, -40), key));
            assert!(!overlaps(r(-36, 10), key));
            assert!(!overlaps(r(-200, -100), key));
        }
    }
}

#[cfg(windows)] pub use platform::start;
#[cfg(not(windows))] pub fn start(_: tauri::AppHandle) {}
