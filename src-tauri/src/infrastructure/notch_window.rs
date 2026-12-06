//! Owns physical geometry and transparent input; frontend never moves the HWND.
use crate::{
    domain::{
        notch::*,
        reveal::{folded_rect, NotchReveal},
    },
    state::AppHandleState,
};
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
#[cfg(not(windows))]
use tauri::{PhysicalPosition, PhysicalSize};

const IDLE_POINTER_INTERVAL: Duration = Duration::from_millis(32);
const DRAG_POINTER_INTERVAL: Duration = Duration::from_millis(8);
const DISPLAY_CHECK_INTERVAL: Duration = Duration::from_secs(1);

#[cfg(windows)]
#[link(name = "winmm")]
extern "system" {
    fn timeBeginPeriod(uPeriod: u32) -> u32;
    fn timeEndPeriod(uPeriod: u32) -> u32;
}

#[derive(Default)]
pub struct NotchController(Mutex<Runtime>);
#[derive(Default)]
struct Runtime {
    revision: u64,
    expanded: bool,
    height: f64,
    target: Option<f64>,
    toast_active: bool,
    layout: Option<NotchLayout>,
    ignoring: bool,
    drag: Option<DragSession>,
    last_drag_id: u64,
    pump_pending: bool,
    reveal: NotchReveal,
    focused: bool,
    #[cfg(windows)]
    timer_period_active: bool,
}

impl Runtime {
    #[cfg(windows)]
    fn start_timer_period(&mut self) {
        if !self.timer_period_active {
            unsafe {
                timeBeginPeriod(1);
            }
            self.timer_period_active = true;
        }
    }

    #[cfg(windows)]
    fn stop_timer_period(&mut self) {
        if self.timer_period_active {
            unsafe {
                timeEndPeriod(1);
            }
            self.timer_period_active = false;
        }
    }

    fn end_drag(&mut self) -> Option<DragSession> {
        #[cfg(windows)]
        self.stop_timer_period();
        self.drag.take()
    }
}

#[cfg(windows)]
impl Drop for Runtime {
    fn drop(&mut self) {
        self.stop_timer_period();
    }
}

pub fn set_toast(app: &AppHandle, active: bool) -> Result<NotchLayout, String> {
    let controller = app.state::<NotchController>();
    let mut rt = controller.0.lock().map_err(|_| "Notch lock poisoned")?;
    rt.toast_active = active;
    if active {
        if let Some(shown) = rt.reveal.open() {
            app.emit("notch-reveal", shown).map_err(|e| e.to_string())?;
        }
    }
    drop(rt);
    apply(app, None)
}

pub fn get_reveal(app: &AppHandle) -> Result<bool, String> {
    Ok(app
        .state::<NotchController>()
        .0
        .lock()
        .map_err(|_| "Notch lock poisoned")?
        .reveal
        .shown())
}

pub fn set_focus(app: &AppHandle, focused: bool) -> Result<bool, String> {
    let controller = app.state::<NotchController>();
    let mut rt = controller.0.lock().map_err(|_| "Notch lock poisoned")?;
    rt.focused = focused;
    if focused {
        if let Some(shown) = rt.reveal.open() {
            app.emit("notch-reveal", shown).map_err(|e| e.to_string())?;
        }
    }
    Ok(rt.reveal.shown())
}

pub fn monitors(app: &AppHandle) -> Result<Vec<MonitorArea>, String> {
    let primary = app.primary_monitor().map_err(|e| e.to_string())?;
    let mut monitors = app.available_monitors().map_err(|e| e.to_string())?;
    if let Some(p) = primary {
        monitors.sort_by_key(|m| m.position() != p.position());
    }
    Ok(monitors
        .into_iter()
        .map(|m| {
            let pos = m.position();
            let size = m.size();
            let work = m.work_area();
            MonitorArea {
                name: m
                    .name()
                    .cloned()
                    .unwrap_or_else(|| format!("{},{}", pos.x, pos.y)),
                bounds: Rect {
                    x: pos.x as f64,
                    y: pos.y as f64,
                    width: size.width as f64,
                    height: size.height as f64,
                },
                work: Rect {
                    x: work.position.x as f64,
                    y: work.position.y as f64,
                    width: work.size.width as f64,
                    height: work.size.height as f64,
                },
                scale: m.scale_factor(),
            }
        })
        .collect())
}

pub fn apply(
    app: &AppHandle,
    request: Option<(u64, bool, f64, Option<f64>)>,
) -> Result<NotchLayout, String> {
    let controller = app.state::<NotchController>();
    let mut rt = controller.0.lock().map_err(|_| "Notch lock poisoned")?;
    if let Some((revision, expanded, height, target)) = request {
        if revision <= rt.revision {
            return rt.layout.clone().ok_or("Notch not ready".into());
        }
        if !height.is_finite() {
            return Err("Invalid detail height".into());
        }
        rt.revision = revision;
        rt.expanded = expanded;
        rt.height = height;
        rt.target = target;
        if expanded {
            if let Some(shown) = rt.reveal.open() {
                app.emit("notch-reveal", shown).map_err(|e| e.to_string())?;
            }
        }
    }
    let state = app.state::<AppHandleState>();
    let settings = state.core.get_state().settings;
    let placement = rt
        .drag
        .as_ref()
        .filter(|drag| drag.motion.active)
        .map(|drag| &drag.motion.placement)
        .unwrap_or(&settings.notch);
    let owned_areas;
    let areas: &[MonitorArea] = match rt.drag.as_ref() {
        Some(drag) => &drag.monitors,
        None => {
            owned_areas = monitors(app)?;
            &owned_areas
        }
    };
    let monitor = crate::domain::notch::find_monitor(areas, placement.monitor_hint.as_deref())
        .ok_or("No monitor available")?;
    let count = settings.enabled_provider_ids().len();
    let visible = state.core.is_visible();
    let layout = calculate_layout_full(
        monitor,
        placement,
        count,
        rt.expanded
            && !rt.drag.as_ref().is_some_and(|d| d.motion.active)
            && visible,
        rt.height,
        rt.target,
        rt.toast_active && visible,
    )?;
    let changed = rt.layout.as_ref() != Some(&layout);
    if changed {
        let window_moved = rt
            .layout
            .as_ref()
            .is_none_or(|prev| prev.window != layout.window);
        if window_moved {
            let win = super::window_ctl::main_window(app)?;
            #[cfg(windows)]
            {
                use windows::Win32::{
                    Foundation::HWND,
                    UI::WindowsAndMessaging::{
                        SetWindowPos, SWP_NOACTIVATE, SWP_NOCOPYBITS, SWP_NOZORDER,
                    },
                };
                let hwnd = win.hwnd().map_err(|e| e.to_string())?;
                // One native move+resize keeps the screen-edge contact fixed throughout.
                unsafe {
                    SetWindowPos(
                        HWND(hwnd.0),
                        None,
                        layout.window.x as i32,
                        layout.window.y as i32,
                        layout.window.width as i32,
                        layout.window.height as i32,
                        SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOCOPYBITS,
                    )
                    .map_err(|e| e.to_string())?;
                }
            }
            #[cfg(not(windows))]
            {
                win.set_size(PhysicalSize::new(
                    layout.window.width as u32,
                    layout.window.height as u32,
                ))
                .map_err(|e| e.to_string())?;
                win.set_position(PhysicalPosition::new(
                    layout.window.x as i32,
                    layout.window.y as i32,
                ))
                .map_err(|e| e.to_string())?;
            }
        }
        let content_changed = match &rt.layout {
            Some(prev) => frontend_layout_changed(prev, &layout),
            None => true,
        };
        if content_changed || rt.drag.is_none() {
            app.emit("notch-layout", &layout)
                .map_err(|e| e.to_string())?;
        }
        rt.layout = Some(layout.clone());
    }
    Ok(layout)
}

fn frontend_layout_changed(prev: &NotchLayout, next: &NotchLayout) -> bool {
    prev.edge != next.edge
        || prev.anchor_x != next.anchor_x
        || prev.anchor_y != next.anchor_y
        || prev.scale != next.scale
        || prev.monitor != next.monitor
        || prev.window.width != next.window.width
        || prev.window.height != next.window.height
        // A full-height native canvas can stay fixed while the rail moves inside it.
        // Only a shared native translation can skip updating frontend coordinates.
        || prev.notch.x - prev.window.x != next.notch.x - next.window.x
        || prev.notch.y - prev.window.y != next.notch.y - next.window.y
        || prev.notch.width != next.notch.width
        || prev.notch.height != next.notch.height
        || prev.detail != next.detail
}

pub fn start(app: AppHandle) {
    std::thread::spawn(move || {
        let started = Instant::now();
        let mut last_display_check = Instant::now();
        let mut last_error = String::new();
        loop {
            let (is_dragging, queue_drag) = {
                let controller = app.state::<NotchController>();
                let mut rt = controller.0.lock().expect("Notch lock poisoned");
                let dragging = rt.drag.is_some();
                let queue = dragging && !rt.pump_pending;
                if queue {
                    rt.pump_pending = true;
                }
                (dragging, queue)
            };
            if !is_dragging && last_display_check.elapsed() >= DISPLAY_CHECK_INTERVAL {
                last_display_check = Instant::now();
                let handle = app.clone();
                if let Err(e) = app.run_on_main_thread(move || {
                    if let Ok(win) = super::window_ctl::main_window(&handle) {
                        if super::topmost::is_out_of_topmost_band(&win) {
                            super::topmost::reassert(&win);
                        }
                    }
                    if let Err(e) = apply(&handle, None) {
                        eprintln!("notch placement: {e}");
                    }
                }) {
                    eprintln!("notch dispatch: {e}");
                }
            }
            if queue_drag {
                let handle = app.clone();
                if let Err(e) = app.run_on_main_thread(move || {
                    let res = pump_drag(&handle);
                    handle
                        .state::<NotchController>()
                        .0
                        .lock()
                        .expect("Notch lock poisoned")
                        .pump_pending = false;
                    if let Err(e) = res {
                        eprintln!("notch drag: {e}");
                    }
                }) {
                    app.state::<NotchController>()
                        .0
                        .lock()
                        .expect("Notch lock poisoned")
                        .pump_pending = false;
                    eprintln!("notch drag dispatch: {e}");
                }
            }
            if !is_dragging {
                let visible = app
                    .try_state::<AppHandleState>()
                    .map(|s| s.core.is_visible())
                    .unwrap_or(true);
                if visible {
                    let result = (|| -> Result<(), String> {
                        let win = super::window_ctl::main_window(&app)?;
                        let pos = win.cursor_position().map_err(|e| e.to_string())?;
                        let always_show = app
                            .try_state::<AppHandleState>()
                            .map(|s| s.core.always_show_notch())
                            .unwrap_or(false);
                        let (emit_shown, set_ignore) = {
                            let controller = app.state::<NotchController>();
                            let mut rt = controller.0.lock().map_err(|_| "Notch lock poisoned")?;
                            let was_shown = rt.reveal.shown();
                            let inside = rt.layout.as_ref().is_some_and(|layout| {
                                if was_shown {
                                    layout.hit(pos.x, pos.y)
                                } else {
                                    folded_rect(layout).contains(pos.x, pos.y)
                                }
                            });
                            let held = rt.expanded
                                || rt.focused
                                || rt.drag.is_some()
                                || rt.toast_active
                                || always_show;
                            let emit_shown = rt.reveal.update(started.elapsed(), inside, held);
                            // Folding changes input coverage, never HWND placement or size.
                            let ignore = if rt.drag.is_some() {
                                false
                            } else if emit_shown.is_none() {
                                !inside
                            } else {
                                let now_shown = rt.reveal.shown();
                                rt.layout.as_ref().is_none_or(|layout| {
                                    if now_shown {
                                        !layout.hit(pos.x, pos.y)
                                    } else {
                                        !folded_rect(layout).contains(pos.x, pos.y)
                                    }
                                })
                            };
                            let set_ignore = (ignore != rt.ignoring).then_some(ignore);
                            if set_ignore.is_some() {
                                rt.ignoring = ignore;
                            }
                            (emit_shown, set_ignore)
                        };
                        if let Some(shown) = emit_shown {
                            app.emit("notch-reveal", shown).map_err(|e| e.to_string())?;
                        }
                        if let Some(ignore) = set_ignore {
                            if let Err(e) = win.set_ignore_cursor_events(ignore) {
                                if let Ok(mut rt) = app.state::<NotchController>().0.lock() {
                                    rt.ignoring = !ignore;
                                }
                                return Err(e.to_string());
                            }
                        }
                        Ok(())
                    })();
                    if let Err(e) = result {
                        if e != last_error {
                            eprintln!("notch input: {e}");
                            last_error = e;
                        }
                    }
                }
            }
            let sleep_interval = if is_dragging {
                DRAG_POINTER_INTERVAL
            } else {
                IDLE_POINTER_INTERVAL
            };
            std::thread::sleep(sleep_interval);
        }
    });
}

struct DragSession {
    id: u64,
    motion: NotchDrag,
    monitors: Vec<MonitorArea>,
    last_pos: Option<(f64, f64)>,
}
#[derive(Clone, serde::Serialize)]
pub struct DragNotice {
    id: u64,
    active: bool,
    finished: bool,
    placement: NotchPlacement,
    error: Option<String>,
}

pub fn begin_drag(app: &AppHandle, id: u64) -> Result<(), String> {
    let win = super::window_ctl::main_window(app)?;
    let pos = win.cursor_position().map_err(|e| e.to_string())?;
    let areas = monitors(app)?;
    let settings = app.state::<AppHandleState>().core.get_state().settings;
    let count = settings.enabled_provider_ids().len();
    let controller = app.state::<NotchController>();
    let mut rt = controller.0.lock().map_err(|_| "Notch lock poisoned")?;
    if id <= rt.last_drag_id || rt.drag.is_some() {
        return Err("Drag session is stale or already active".into());
    }
    let layout = rt.layout.as_ref().ok_or("Notch not ready")?;
    let mut motion = NotchDrag::new(layout, pos.x, pos.y, count);
    // Keep the actual starting offset even if no movement crosses the threshold.
    motion.placement.offset = settings.notch.offset;
    if motion.placement.monitor_hint.is_none() {
        motion.placement.monitor_hint = settings.notch.monitor_hint.clone();
    }
    rt.last_drag_id = id;
    #[cfg(windows)]
    rt.start_timer_period();
    rt.drag = Some(DragSession {
        id,
        motion,
        monitors: areas,
        last_pos: None,
    });
    Ok(())
}

fn update_drag(app: &AppHandle, id: u64) -> Result<(), String> {
    let pos = super::window_ctl::main_window(app)?
        .cursor_position()
        .map_err(|e| e.to_string())?;
    let controller = app.state::<NotchController>();
    let (notice, moved) = {
        let mut rt = controller.0.lock().map_err(|_| "Notch lock poisoned")?;
        let Some(drag) = rt.drag.as_mut().filter(|d| d.id == id) else {
            return Ok(());
        };
        if drag.last_pos == Some((pos.x, pos.y)) {
            return Ok(());
        }
        drag.last_pos = Some((pos.x, pos.y));
        let was_active = drag.motion.active;
        drag.motion.update(&drag.monitors, pos.x, pos.y)?;
        let active = drag.motion.active;
        let notice = (!was_active && active).then(|| DragNotice {
            id,
            active,
            finished: false,
            placement: drag.motion.placement.clone(),
            error: None,
        });
        (notice, active)
    };
    if let Some(notice) = notice {
        app.emit("notch-drag", notice).map_err(|e| e.to_string())?;
    }
    if moved {
        apply(app, None)?;
    }
    Ok(())
}

pub fn finish_drag(app: &AppHandle, id: u64, cancel: bool) -> Result<(), String> {
    complete_drag(app, id, cancel, None)
}
fn complete_drag(
    app: &AppHandle,
    id: u64,
    cancel: bool,
    mut error: Option<String>,
) -> Result<(), String> {
    if !cancel {
        if let Err(e) = update_drag(app, id) {
            error = Some(e);
        }
    }
    let controller = app.state::<NotchController>();
    let session = {
        let mut rt = controller.0.lock().map_err(|_| "Notch lock poisoned")?;
        if !rt.drag.as_ref().is_some_and(|d| d.id == id) {
            return Ok(());
        }
        rt.end_drag().unwrap()
    };
    let core = &app.state::<AppHandleState>().core;
    if !cancel && error.is_none() && session.motion.active {
        if let Ok(current_areas) = monitors(app) {
            let target_hint = session.motion.placement.monitor_hint.as_deref();
            if crate::domain::notch::find_monitor(&current_areas, target_hint).is_none() {
                error = Some("Target display is no longer available".into());
            }
        }
        if error.is_none() {
            if let Err(e) = core.set_notch_placement(session.motion.placement) {
                error = Some(e);
            }
        }
    }
    if let Err(e) = apply(app, None) {
        error = Some(error.map_or(e.clone(), |first| format!("{first}; {e}")));
    }
    if let Ok(main) = super::window_ctl::main_window(app) {
        let _ = crate::infrastructure::liquid_glass::release_liquid_backdrop_sync(main.clone());
        let _ = yield_focus(&main, false);
    }
    app.emit(
        "notch-drag",
        DragNotice {
            id,
            active: session.motion.active,
            finished: true,
            placement: core.get_state().settings.notch,
            error,
        },
    )
    .map_err(|e| e.to_string())
}

fn pump_drag(app: &AppHandle) -> Result<(), String> {
    let id = app
        .state::<NotchController>()
        .0
        .lock()
        .map_err(|_| "Notch lock poisoned")?
        .drag
        .as_ref()
        .map(|d| d.id);
    let Some(id) = id else {
        return Ok(());
    };
    #[cfg(windows)]
    {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            GetAsyncKeyState, VK_LBUTTON,
        };
        if unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } >= 0 {
            return complete_drag(app, id, false, None);
        }
    }
    if let Err(e) = update_drag(app, id) {
        return complete_drag(app, id, true, Some(e));
    }
    Ok(())
}

pub fn is_companion_widget_title(title: &str) -> bool {
    let lower = title.to_lowercase();
    lower.contains("token usage")
        || lower.contains("tokenusage")
        || lower.contains("economy war room")
        || lower.contains("economywarroom")
}

#[cfg(windows)]
pub fn yield_focus(window: &WebviewWindow, forward_escape: bool) -> Result<(), String> {
    use windows::core::BOOL;
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
    use windows::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, EnumWindows, GetForegroundWindow, GetWindowRect,
        GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, PostMessageW,
        SetForegroundWindow, WM_KEYDOWN, WM_KEYUP,
    };

    let Ok(raw) = window.hwnd() else {
        return Ok(());
    };
    let our_hwnd = HWND(raw.0 as _);

    unsafe {
        let _ = AllowSetForegroundWindow(0xFFFFFFFF);

        struct Search {
            our_hwnd: isize,
            our_pid: u32,
            target: Option<HWND>,
        }

        let mut our_pid = 0u32;
        GetWindowThreadProcessId(our_hwnd, Some(&mut our_pid));

        unsafe extern "system" fn enum_cb(h: HWND, l: LPARAM) -> BOOL {
            let search = &mut *(l.0 as *mut Search);
            if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
                return BOOL(1);
            }
            if h.0 as isize == search.our_hwnd {
                return BOOL(1);
            }
            let mut win_pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut win_pid));
            if win_pid == search.our_pid {
                return BOOL(1);
            }
            let mut rect = windows::Win32::Foundation::RECT::default();
            let _ = GetWindowRect(h, &mut rect);
            let w = rect.right - rect.left;
            let h_size = rect.bottom - rect.top;
            if w > 50 && h_size > 50 {
                let mut title_buf = [0u16; 128];
                let len = GetWindowTextW(h, &mut title_buf);
                let title = String::from_utf16_lossy(&title_buf[..len as usize]);
                if is_companion_widget_title(&title) {
                    return BOOL(1);
                }
                search.target = Some(h);
                return BOOL(0);
            }
            BOOL(1)
        }

        let mut search = Search {
            our_hwnd: our_hwnd.0 as isize,
            our_pid,
            target: None,
        };

        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut search as *mut _ as isize));

        let candidate = search.target.or_else(|| {
            let fg = GetForegroundWindow();
            if !fg.0.is_null() && fg.0 as isize != our_hwnd.0 as isize {
                let mut title_buf = [0u16; 128];
                let len = GetWindowTextW(fg, &mut title_buf);
                let title = String::from_utf16_lossy(&title_buf[..len as usize]);
                if is_companion_widget_title(&title) {
                    None
                } else {
                    Some(fg)
                }
            } else {
                None
            }
        });

        if let Some(target) = candidate {
            let mut target_pid = 0u32;
            GetWindowThreadProcessId(target, Some(&mut target_pid));
            let mut title_buf = [0u16; 128];
            let len = GetWindowTextW(target, &mut title_buf);
            let title = String::from_utf16_lossy(&title_buf[..len as usize]);
            let msg = format!(
                "yield_focus target=0x{:X} pid={} title='{}' forward_escape={}",
                target.0 as usize, target_pid, title, forward_escape
            );
            crate::infrastructure::capture_log::log_event("FOCUS", &msg);
            let _ = SetForegroundWindow(target);
            if forward_escape {
                let _ = PostMessageW(
                    Some(target),
                    WM_KEYDOWN,
                    WPARAM(VK_ESCAPE.0 as usize),
                    LPARAM(0x00010001),
                );
                let _ = PostMessageW(
                    Some(target),
                    WM_KEYUP,
                    WPARAM(VK_ESCAPE.0 as usize),
                    LPARAM(0xC0010001),
                );
            }
        } else if forward_escape {
            let fg = GetForegroundWindow();
            if !fg.0.is_null() && fg.0 as isize != our_hwnd.0 as isize {
                let mut fg_pid = 0u32;
                GetWindowThreadProcessId(fg, Some(&mut fg_pid));
                let mut title_buf = [0u16; 128];
                let len = GetWindowTextW(fg, &mut title_buf);
                let title = String::from_utf16_lossy(&title_buf[..len as usize]);
                let msg = format!(
                    "forward_escape fallback fg=0x{:X} pid={} title='{}'",
                    fg.0 as usize, fg_pid, title
                );
                crate::infrastructure::capture_log::log_event("FOCUS", &msg);
                let _ = PostMessageW(
                    Some(fg),
                    WM_KEYDOWN,
                    WPARAM(VK_ESCAPE.0 as usize),
                    LPARAM(0x00010001),
                );
                let _ = PostMessageW(
                    Some(fg),
                    WM_KEYUP,
                    WPARAM(VK_ESCAPE.0 as usize),
                    LPARAM(0xC0010001),
                );
            }
        }
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn yield_focus(_window: &WebviewWindow, _forward_escape: bool) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drag_within_fixed_canvas_updates_frontend_before_release() {
        let monitor = MonitorArea {
            name: "main".into(),
            bounds: Rect {
                x: 0., y: 0., width: 2560., height: 1440.,
            },
            work: Rect {
                x: 0., y: 0., width: 2560., height: 1392.,
            },
            scale: 1.,
        };
        for edge in [NotchEdge::Left, NotchEdge::Right] {
            let initial = NotchPlacement {
                edge, offset: 0.4, monitor_hint: None,
            };
            let moved = NotchPlacement {
                offset: 0.6, ..initial.clone()
            };
            let before = calculate_layout(&monitor, &initial, 1, false, 100.).unwrap();
            let after = calculate_layout(&monitor, &moved, 1, false, 100.).unwrap();
            assert_eq!(before.window, after.window, "native canvas stays fixed");
            assert_ne!(before.notch.y, after.notch.y);
            assert!(
                frontend_layout_changed(&before, &after),
                "{edge:?} drag must repaint the rail inside the canvas"
            );
        }
    }

    #[test]
    fn native_translation_with_unchanged_local_rail_needs_no_frontend_repaint() {
        let monitor = MonitorArea {
            name: "main".into(),
            bounds: Rect {
                x: 0., y: 0., width: 2560., height: 1440.,
            },
            work: Rect {
                x: 0., y: 0., width: 2560., height: 1392.,
            },
            scale: 1.,
        };
        let before = calculate_layout(&monitor, &NotchPlacement::default(), 1, false, 100.).unwrap();
        let mut after = before.clone();
        after.notch.x += 20.;
        after.notch.y += 30.;
        after.window.x += 20.;
        after.window.y += 30.;
        assert!(!frontend_layout_changed(&before, &after));
    }

    #[test]
    fn test_companion_widget_title_filtering() {
        assert!(is_companion_widget_title("Token Usage"));
        assert!(is_companion_widget_title("TokenUsage - Floating Notch"));
        assert!(is_companion_widget_title("token usage"));
        assert!(is_companion_widget_title("Economy War Room"));
        assert!(is_companion_widget_title("EconomyWarRoom"));
        assert!(is_companion_widget_title("economy war room"));

        // Normal apps / capture tools must NOT be identified as companion widgets
        assert!(!is_companion_widget_title("Snipping Tool"));
        assert!(!is_companion_widget_title("ShareX"));
        assert!(!is_companion_widget_title("Visual Studio Code"));
        assert!(!is_companion_widget_title("Google Chrome"));
        assert!(!is_companion_widget_title("Slack"));
        assert!(!is_companion_widget_title(""));
    }
}
