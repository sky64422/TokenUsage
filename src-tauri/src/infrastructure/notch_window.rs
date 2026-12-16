use crate::{domain::{notch::*, reveal::{folded_rect, NotchReveal}}, state::AppHandleState};
use std::{sync::Mutex, time::{Duration, Instant}};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
#[cfg(not(windows))] use tauri::{PhysicalPosition, PhysicalSize};

const IDLE_POINTER_INTERVAL: Duration = Duration::from_millis(32);
const DRAG_POINTER_INTERVAL: Duration = Duration::from_millis(8);
const DISPLAY_CHECK_INTERVAL: Duration = Duration::from_secs(1);

#[cfg(windows)]
#[link(name = "winmm")]
extern "system" { fn timeBeginPeriod(uPeriod: u32) -> u32; fn timeEndPeriod(uPeriod: u32) -> u32; }

#[derive(Default)]
pub struct NotchController(Mutex<Runtime>);
#[derive(Default)]
struct Runtime {
    revision: u64, expanded: bool, height: f64, target: Option<f64>, toast_active: bool,
    layout: Option<NotchLayout>, ignoring: bool, drag: Option<DragSession>, last_drag_id: u64,
    pump_pending: bool, reveal: NotchReveal, focused: bool,
    #[cfg(windows)] timer_period_active: bool,
}
impl Runtime {
    #[cfg(windows)]
    fn set_timer_period(&mut self, active: bool) {
        if self.timer_period_active == active { return; }
        unsafe { if active { timeBeginPeriod(1); } else { timeEndPeriod(1); } }
        self.timer_period_active = active;
    }
    fn end_drag(&mut self) -> Option<DragSession> {
        #[cfg(windows)] self.set_timer_period(false);
        self.drag.take()
    }
}
#[cfg(windows)]
impl Drop for Runtime { fn drop(&mut self) { self.set_timer_period(false); } }

fn with_rt<T>(app: &AppHandle, f: impl FnOnce(&mut Runtime) -> T) -> Result<T, String> {
    let ctl = app.state::<NotchController>();
    let mut rt = ctl.0.lock().map_err(|_| "Notch lock poisoned")?;
    Ok(f(&mut rt))
}

pub fn set_toast(app: &AppHandle, active: bool) -> Result<NotchLayout, String> {
    if let Some(shown) = with_rt(app, |rt| { rt.toast_active = active; active.then(|| rt.reveal.open()).flatten() })? {
        app.emit("notch-reveal", shown).map_err(|e| e.to_string())?;
    }
    apply(app, None)
}
pub fn get_reveal(app: &AppHandle) -> Result<bool, String> { with_rt(app, |rt| rt.reveal.shown()) }
pub fn set_focus(app: &AppHandle, focused: bool) -> Result<bool, String> {
    let (emit, shown) = with_rt(app, |rt| { rt.focused = focused; (focused.then(|| rt.reveal.open()).flatten(), rt.reveal.shown()) })?;
    if let Some(s) = emit { app.emit("notch-reveal", s).map_err(|e| e.to_string())?; }
    Ok(shown)
}

pub fn monitors(app: &AppHandle) -> Result<Vec<MonitorArea>, String> {
    let primary = app.primary_monitor().map_err(|e| e.to_string())?;
    let mut list = app.available_monitors().map_err(|e| e.to_string())?;
    if let Some(p) = primary { list.sort_by_key(|m| m.position() != p.position()); }
    Ok(list.into_iter().map(|m| {
        let (pos, size, work) = (m.position(), m.size(), m.work_area());
        MonitorArea {
            name: m.name().cloned().unwrap_or_else(|| format!("{},{}", pos.x, pos.y)),
            bounds: Rect { x: pos.x as f64, y: pos.y as f64, width: size.width as f64, height: size.height as f64 },
            work: Rect { x: work.position.x as f64, y: work.position.y as f64, width: work.size.width as f64, height: work.size.height as f64 },
            scale: m.scale_factor(),
        }
    }).collect())
}

pub fn apply(app: &AppHandle, request: Option<(u64, bool, f64, Option<f64>)>) -> Result<NotchLayout, String> {
    let controller = app.state::<NotchController>();
    let mut rt = controller.0.lock().map_err(|_| "Notch lock poisoned")?;
    if let Some((revision, expanded, height, target)) = request {
        if revision <= rt.revision { return rt.layout.clone().ok_or("Notch not ready".into()); }
        if !height.is_finite() { return Err("Invalid detail height".into()); }
        rt.revision = revision; rt.expanded = expanded; rt.height = height; rt.target = target;
        if expanded { if let Some(shown) = rt.reveal.open() { app.emit("notch-reveal", shown).map_err(|e| e.to_string())?; } }
    }
    let state = app.state::<AppHandleState>();
    let settings = state.core.get_state().settings;
    let placement = rt.drag.as_ref().filter(|d| d.motion.active).map(|d| &d.motion.placement).unwrap_or(&settings.notch);
    let owned_areas;
    let areas: &[MonitorArea] = match rt.drag.as_ref() {
        Some(drag) => &drag.monitors,
        None => { owned_areas = monitors(app)?; &owned_areas }
    };
    let monitor = find_monitor(areas, placement.monitor_hint.as_deref()).ok_or("No monitor available")?;
    let visible = state.core.is_visible();
    let layout = calculate_layout_full(
        monitor, placement, settings.enabled_provider_ids().len(),
        rt.expanded && !rt.drag.as_ref().is_some_and(|d| d.motion.active) && visible,
        rt.height, rt.target, rt.toast_active && visible,
    )?;
    if rt.layout.as_ref() != Some(&layout) {
        if rt.layout.as_ref().is_none_or(|p| p.window != layout.window) {
            let win = super::window_ctl::main_window(app)?;
            #[cfg(windows)]
            unsafe {
                use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::{SetWindowPos, SWP_NOACTIVATE, SWP_NOCOPYBITS, SWP_NOZORDER}};
                let hwnd = win.hwnd().map_err(|e| e.to_string())?;
                SetWindowPos(HWND(hwnd.0), None, layout.window.x as i32, layout.window.y as i32,
                    layout.window.width as i32, layout.window.height as i32,
                    SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOCOPYBITS).map_err(|e| e.to_string())?;
            }
            #[cfg(not(windows))]
            {
                win.set_size(PhysicalSize::new(layout.window.width as u32, layout.window.height as u32)).map_err(|e| e.to_string())?;
                win.set_position(PhysicalPosition::new(layout.window.x as i32, layout.window.y as i32)).map_err(|e| e.to_string())?;
            }
        }
        if rt.layout.as_ref().is_none_or(|p| frontend_layout_changed(p, &layout)) || rt.drag.is_none() {
            app.emit("notch-layout", &layout).map_err(|e| e.to_string())?;
        }
        rt.layout = Some(layout.clone());
    }
    Ok(layout)
}

fn frontend_layout_changed(p: &NotchLayout, n: &NotchLayout) -> bool {
    p.edge != n.edge || p.anchor_x != n.anchor_x || p.anchor_y != n.anchor_y || p.scale != n.scale
        || p.monitor != n.monitor || p.window.width != n.window.width || p.window.height != n.window.height
        || p.notch.x - p.window.x != n.notch.x - n.window.x || p.notch.y - p.window.y != n.notch.y - n.window.y
        || p.notch.width != n.notch.width || p.notch.height != n.notch.height || p.detail != n.detail
        || p.toast != n.toast
}

pub fn reset_on_load(view: &tauri::Webview) {
    if let Some(controller) = view.try_state::<NotchController>() {
        if let Ok(mut rt) = controller.0.lock() {
            rt.revision = 0;
            rt.last_drag_id = 0;
            rt.end_drag();
        }
    }
}

pub fn start(app: AppHandle) {
    std::thread::spawn(move || {
        let (started, mut last_display, mut last_error) = (Instant::now(), Instant::now(), String::new());
        loop {
            let (is_dragging, queue_drag) = with_rt(&app, |rt| {
                let dragging = rt.drag.is_some();
                let queue = dragging && !rt.pump_pending;
                if queue { rt.pump_pending = true; }
                (dragging, queue)
            }).expect("Notch lock poisoned");
            if !is_dragging && last_display.elapsed() >= DISPLAY_CHECK_INTERVAL {
                last_display = Instant::now();
                let h = app.clone();
                let _ = app.run_on_main_thread(move || {
                    if let Ok(win) = super::window_ctl::main_window(&h) {
                        if win.is_visible().unwrap_or(false) && super::topmost::is_out_of_topmost_band(&win) {
                            super::topmost::reassert(&win);
                        }
                    }
                    let _ = apply(&h, None);
                });
            }
            if queue_drag {
                let h = app.clone();
                if app.run_on_main_thread(move || {
                    let _ = pump_drag(&h);
                    h.state::<NotchController>().0.lock().expect("Notch lock poisoned").pump_pending = false;
                }).is_err() {
                    app.state::<NotchController>().0.lock().expect("Notch lock poisoned").pump_pending = false;
                }
            }
            if !is_dragging && app.try_state::<AppHandleState>().is_none_or(|s| s.core.is_visible()) {
                let res = (|| -> Result<(), String> {
                    let win = super::window_ctl::main_window(&app)?;
                    let pos = win.cursor_position().map_err(|e| e.to_string())?;
                    let always_show = app.try_state::<AppHandleState>().is_some_and(|s| s.core.always_show_notch());
                    let (emit_shown, set_ignore) = with_rt(&app, |rt| {
                        let hit_at = |l: &NotchLayout, shown: bool| if shown { l.hit(pos.x, pos.y) } else { folded_rect(l).contains(pos.x, pos.y) };
                        let was_shown = rt.reveal.shown();
                        let inside = rt.layout.as_ref().is_some_and(|l| hit_at(l, was_shown));
                        let held = rt.expanded || rt.focused || rt.drag.is_some() || rt.toast_active || always_show;
                        let emit_shown = rt.reveal.update(started.elapsed(), inside, held);
                        let ignore = if rt.drag.is_some() { false }
                            else if emit_shown.is_none() { !inside }
                            else { let s = rt.reveal.shown(); rt.layout.as_ref().is_none_or(|l| !hit_at(l, s)) };
                        let set_ignore = (ignore != rt.ignoring).then_some(ignore);
                        if set_ignore.is_some() { rt.ignoring = ignore; }
                        (emit_shown, set_ignore)
                    })?;
                    if let Some(shown) = emit_shown { app.emit("notch-reveal", shown).map_err(|e| e.to_string())?; }
                    if let Some(ignore) = set_ignore {
                        if let Err(e) = win.set_ignore_cursor_events(ignore) {
                            if let Ok(mut rt) = app.state::<NotchController>().0.lock() { rt.ignoring = !ignore; }
                            return Err(e.to_string());
                        }
                    }
                    Ok(())
                })();
                if let Err(e) = res { if e != last_error { eprintln!("notch input: {e}"); last_error = e; } }
            }
            std::thread::sleep(if is_dragging { DRAG_POINTER_INTERVAL } else { IDLE_POINTER_INTERVAL });
        }
    });
}

struct DragSession { id: u64, motion: NotchDrag, monitors: Vec<MonitorArea>, last_pos: Option<(f64, f64)> }
#[derive(Clone, serde::Serialize)]
pub struct DragNotice { id: u64, active: bool, finished: bool, placement: NotchPlacement, error: Option<String> }

pub fn begin_drag(app: &AppHandle, id: u64) -> Result<(), String> {
    let pos = super::window_ctl::main_window(app)?.cursor_position().map_err(|e| e.to_string())?;
    let areas = monitors(app)?;
    let settings = app.state::<AppHandleState>().core.get_state().settings;
    with_rt(app, |rt| -> Result<(), String> {
        if id <= rt.last_drag_id || rt.drag.is_some() { return Err("Drag session is stale or already active".into()); }
        let layout = rt.layout.as_ref().ok_or("Notch not ready")?;
        let mut motion = NotchDrag::new(layout, pos.x, pos.y, settings.enabled_provider_ids().len());
        motion.placement.offset = settings.notch.offset;
        if motion.placement.monitor_hint.is_none() { motion.placement.monitor_hint = settings.notch.monitor_hint.clone(); }
        rt.last_drag_id = id;
        #[cfg(windows)] rt.set_timer_period(true);
        rt.drag = Some(DragSession { id, motion, monitors: areas, last_pos: None });
        Ok(())
    })?
}

fn update_drag(app: &AppHandle, id: u64) -> Result<(), String> {
    let pos = super::window_ctl::main_window(app)?.cursor_position().map_err(|e| e.to_string())?;
    let (notice, moved) = with_rt(app, |rt| -> Result<_, String> {
        let Some(drag) = rt.drag.as_mut().filter(|d| d.id == id) else { return Ok((None, false)); };
        if drag.last_pos == Some((pos.x, pos.y)) { return Ok((None, false)); }
        drag.last_pos = Some((pos.x, pos.y));
        let was_active = drag.motion.active;
        drag.motion.update(&drag.monitors, pos.x, pos.y)?;
        let active = drag.motion.active;
        Ok(((!was_active && active).then(|| DragNotice { id, active, finished: false, placement: drag.motion.placement.clone(), error: None }), active))
    })??;
    if let Some(n) = notice { app.emit("notch-drag", n).map_err(|e| e.to_string())?; }
    if moved { apply(app, None)?; }
    Ok(())
}

pub fn finish_drag(app: &AppHandle, id: u64, cancel: bool) -> Result<(), String> { complete_drag(app, id, cancel, None) }
fn complete_drag(app: &AppHandle, id: u64, cancel: bool, mut error: Option<String>) -> Result<(), String> {
    if !cancel { if let Err(e) = update_drag(app, id) { error = Some(e); } }
    let Some(session) = with_rt(app, |rt| rt.drag.as_ref().is_some_and(|d| d.id == id).then(|| rt.end_drag().unwrap()))? else { return Ok(()); };
    let core = &app.state::<AppHandleState>().core;
    if !cancel && error.is_none() && session.motion.active {
        if let Ok(areas) = monitors(app) {
            if find_monitor(&areas, session.motion.placement.monitor_hint.as_deref()).is_none() {
                error = Some("Target display is no longer available".into());
            }
        }
        if error.is_none() { if let Err(e) = core.set_notch_placement(session.motion.placement) { error = Some(e); } }
    }
    if let Err(e) = apply(app, None) { error = Some(error.map_or(e.clone(), |f| format!("{f}; {e}"))); }
    if let Ok(main) = super::window_ctl::main_window(app) {
        let _ = super::liquid_glass::release_liquid_backdrop_sync(main.clone());
        let _ = yield_focus(&main, false);
    }
    app.emit("notch-drag", DragNotice { id, active: session.motion.active, finished: true, placement: core.get_state().settings.notch, error }).map_err(|e| e.to_string())
}

fn pump_drag(app: &AppHandle) -> Result<(), String> {
    let Some(id) = app.state::<NotchController>().0.lock().map_err(|_| "Notch lock poisoned")?.drag.as_ref().map(|d| d.id) else { return Ok(()); };
    #[cfg(windows)]
    if unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(windows::Win32::UI::Input::KeyboardAndMouse::VK_LBUTTON.0 as i32) } >= 0 {
        return complete_drag(app, id, false, None);
    }
    if let Err(e) = update_drag(app, id) { return complete_drag(app, id, true, Some(e)); }
    Ok(())
}

pub fn is_companion_widget_title(title: &str) -> bool {
    let lower = title.to_lowercase();
    ["token usage", "tokenusage", "economy war room", "economywarroom"].iter().any(|s| lower.contains(s))
}

#[cfg(windows)]
pub fn yield_focus(window: &WebviewWindow, forward_escape: bool) -> Result<(), String> {
    use windows::core::BOOL;
    use windows::Win32::{Foundation::{HWND, LPARAM, RECT, WPARAM}, UI::{Input::KeyboardAndMouse::VK_ESCAPE, WindowsAndMessaging::*}};
    let Ok(raw) = window.hwnd() else { return Ok(()); };
    let our_hwnd = HWND(raw.0 as _);
    unsafe fn win_title(h: HWND) -> String {
        let mut buf = [0u16; 128];
        let n = GetWindowTextW(h, &mut buf);
        String::from_utf16_lossy(&buf[..n as usize])
    }
    unsafe fn post_esc(h: HWND) {
        let _ = PostMessageW(Some(h), WM_KEYDOWN, WPARAM(VK_ESCAPE.0 as usize), LPARAM(0x00010001));
        let _ = PostMessageW(Some(h), WM_KEYUP, WPARAM(VK_ESCAPE.0 as usize), LPARAM(0xC0010001));
    }
    unsafe {
        let _ = AllowSetForegroundWindow(0xFFFFFFFF);
        struct Search { our_hwnd: isize, our_pid: u32, target: Option<HWND> }
        let mut our_pid = 0u32;
        GetWindowThreadProcessId(our_hwnd, Some(&mut our_pid));
        unsafe extern "system" fn enum_cb(h: HWND, l: LPARAM) -> BOOL {
            let s = &mut *(l.0 as *mut Search);
            if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() || h.0 as isize == s.our_hwnd { return BOOL(1); }
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid == s.our_pid { return BOOL(1); }
            let mut r = RECT::default();
            let _ = GetWindowRect(h, &mut r);
            if r.right - r.left > 50 && r.bottom - r.top > 50 && !is_companion_widget_title(&win_title(h)) {
                s.target = Some(h); return BOOL(0);
            }
            BOOL(1)
        }
        let mut search = Search { our_hwnd: our_hwnd.0 as isize, our_pid, target: None };
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut search as *mut _ as isize));
        let fg = GetForegroundWindow();
        let fg_other = (!fg.0.is_null() && fg.0 as isize != our_hwnd.0 as isize).then_some(fg);
        let candidate = search.target.or_else(|| fg_other.filter(|h| !is_companion_widget_title(&win_title(*h))));
        if let Some(target) = candidate {
            let _ = SetForegroundWindow(target);
            if forward_escape { post_esc(target); }
        } else if forward_escape {
            if let Some(h) = fg_other { post_esc(h); }
        }
    }
    Ok(())
}
#[cfg(not(windows))]
pub fn yield_focus(_window: &WebviewWindow, _forward_escape: bool) -> Result<(), String> { Ok(()) }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn drag_canvas_updates_and_companion_titles() {
        let mon = MonitorArea { name: "main".into(), bounds: Rect { x: 0., y: 0., width: 2560., height: 1440. }, work: Rect { x: 0., y: 0., width: 2560., height: 1392. }, scale: 1. };
        for edge in [NotchEdge::Left, NotchEdge::Right] {
            let a = calculate_layout(&mon, &NotchPlacement { edge, offset: 0.4, monitor_hint: None }, 1, false, 100.).unwrap();
            let b = calculate_layout(&mon, &NotchPlacement { edge, offset: 0.6, monitor_hint: None }, 1, false, 100.).unwrap();
            assert_eq!(a.window, b.window);
            assert!(frontend_layout_changed(&a, &b));
        }
        let before = calculate_layout(&mon, &NotchPlacement::default(), 1, false, 100.).unwrap();
        let mut after = before.clone();
        after.notch.x += 20.; after.notch.y += 30.; after.window.x += 20.; after.window.y += 30.;
        assert!(!frontend_layout_changed(&before, &after));
        for t in ["Token Usage", "TokenUsage - Floating Notch", "Economy War Room", "EconomyWarRoom"] { assert!(is_companion_widget_title(t)); }
        for t in ["Snipping Tool", "ShareX", "Visual Studio Code", "Google Chrome", ""] { assert!(!is_companion_widget_title(t)); }
    }
}
