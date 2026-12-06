//! WGC backdrop capture. All COM/D3D resources stay on the capture worker.
use super::liquid_capture::{CapturePadding, FrameCache, FrameKey};
use std::{sync::{Arc, OnceLock}, time::{Duration, Instant}};
use windows::Win32::{
    Foundation::{HMODULE, HWND, RECT},
    Graphics::{Direct3D::D3D_DRIVER_TYPE_HARDWARE, Direct3D11::*, Dxgi::{Common::*, IDXGIDevice}, Gdi::*},
    System::WinRT::{Direct3D11::*, Graphics::Capture::IGraphicsCaptureItemInterop},
    UI::WindowsAndMessaging::GetWindowRect,
};
use windows::{
    core::{IInspectable_Vtbl, Interface, HRESULT},
    Graphics::{Capture::*, DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat}},
    UI::WindowId,
};

const FIRST_FRAME_WAIT: Duration = Duration::from_millis(250);
const FRAME_POLL: Duration = Duration::from_millis(2);
const IDLE_SESSION: Duration = Duration::from_secs(3);
const DRAG_CACHE_MARGIN_PX: i32 = 128;

pub fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| default_enabled(cfg!(debug_assertions), std::env::var("TOKENUSAGE_WGC_PREVIEW").ok().as_deref()))
}
fn default_enabled(debug: bool, override_value: Option<&str>) -> bool { !debug || override_value != Some("0") }

windows_core::imp::define_interface!(DisplaySession, DisplaySessionVtable, 0xbb91f61b_218a_587d_8580_2701a74c0525);
#[repr(C)]
pub struct DisplaySessionVtable {
    base: IInspectable_Vtbl,
    set: unsafe extern "system" fn(*mut std::ffi::c_void, *mut std::ffi::c_void, *mut u64) -> HRESULT,
    get: unsafe extern "system" fn(*mut std::ffi::c_void, *mut *mut std::ffi::c_void) -> HRESULT,
}

fn request_borderless() -> windows::core::Result<bool> {
    if !default_enabled(cfg!(debug_assertions), std::env::var("TOKENUSAGE_WGC_BORDERLESS_PREVIEW").ok().as_deref()) {
        return Ok(false);
    }
    static ACCESS: OnceLock<Result<bool, String>> = OnceLock::new();
    let allowed = ACCESS.get_or_init(|| {
        super::capture_log::log_event("WGC", "requesting official borderless access");
        GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless)
            .and_then(|op| op.get())
            .map(|status| {
                let ok = status == windows::Security::Authorization::AppCapabilityAccess::AppCapabilityAccessStatus::Allowed;
                super::capture_log::log_event("WGC", &format!("borderless access status={} allowed={ok}", status.0));
                ok
            }).map_err(|e| e.to_string())
    });
    match allowed {
        Ok(true) => Ok(true),
        Ok(false) => Err(windows::core::Error::new(HRESULT(0x80070005u32 as i32), "WGC borderless access denied")),
        Err(m) => Err(windows::core::Error::new(HRESULT(0x80004005u32 as i32), m.clone())),
    }
}

pub struct WgcCapture {
    wake: Arc<dyn Fn() + Send + Sync>, failure: Option<String>,
    session: Option<MonitorSession>, caches: [FrameCache; 2],
}
impl WgcCapture {
    pub fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self { wake, failure: None, session: None, caches: Default::default() }
    }
    pub fn refresh(&mut self) -> bool {
        let Some(session) = self.session.as_mut() else { return false; };
        match session.drain_frames() {
            Ok(changed) => changed,
            Err(error) => { self.failure = Some(format!("WGC frame arrival: {error}")); self.session = None; true }
        }
    }
    pub fn capture(&mut self, hwnd: usize, key: FrameKey, slot: Option<usize>, dragging: bool, padding: CapturePadding, active_surfaces: u8) -> Result<Vec<u8>, String> {
        self.read(hwnd, key, slot, dragging, padding, active_surfaces).map_err(|e| {
            self.session = None;
            self.caches.iter_mut().for_each(FrameCache::clear);
            format!("WGC (no GDI fallback): {e}")
        })
    }
    fn read(&mut self, hwnd: usize, key: FrameKey, slot: Option<usize>, dragging: bool, padding: CapturePadding, active_surfaces: u8) -> Result<Vec<u8>, String> {
        if let Some(error) = self.failure.take() { return Err(error); }
        let mut wb = RECT::default();
        unsafe { GetWindowRect(HWND(hwnd as *mut _), &mut wb) }.map_err(|e| e.to_string())?;
        let orig = FrameKey {
            x: wb.left.checked_add(key.x).ok_or("WGC origin overflow")?,
            y: wb.top.checked_add(key.y).ok_or("WGC origin overflow")?,
            ..key
        };
        let key = super::liquid_capture::padded_key(orig, padding.image)?;
        let rect = RECT {
            left: key.x, top: key.y,
            right: key.x.checked_add_unsigned(key.width).ok_or("WGC region overflow")?,
            bottom: key.y.checked_add_unsigned(key.height).ok_or("WGC region overflow")?,
        };
        let orig_rect = RECT { left: orig.x, top: orig.y, right: orig.x + orig.width as i32, bottom: orig.y + orig.height as i32 };
        let monitor = unsafe { MonitorFromRect(&orig_rect, MONITOR_DEFAULTTONULL) };
        if monitor.0.is_null() { return if dragging { Ok(Vec::new()) } else { Err("WGC region has no monitor".into()) }; }
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() { return Err("WGC monitor bounds unavailable".into()); }
        let bounds = info.rcMonitor;
        if crop_region(orig, bounds).is_none() { return if dragging { Ok(Vec::new()) } else { Err("WGC region crosses monitor bounds".into()) }; }

        let margin = self.session.as_ref().filter(|s| s.monitor == monitor && s.hwnd == hwnd)
            .map_or(padding.cache, |s| s.padding.max(padding.cache));
        wb = RECT {
            left: wb.left.saturating_sub(margin as i32), top: wb.top.saturating_sub(margin as i32),
            right: wb.right.saturating_add(margin as i32), bottom: wb.bottom.saturating_add(margin as i32),
        };
        if dragging {
            let prev = self.session.as_ref().filter(|s| s.dragging && s.monitor == monitor && s.hwnd == hwnd && s.bounds == bounds).map(|s| s.capture_bounds);
            wb = drag_capture_bounds(rect, bounds, prev);
        }
        let capture_bounds = RECT {
            left: wb.left.max(bounds.left), top: wb.top.max(bounds.top),
            right: wb.right.min(bounds.right), bottom: wb.bottom.min(bounds.bottom),
        };
        let sampled = clipped_key(key, bounds).ok_or("WGC empty monitor sample")?;
        let Some(crop) = crop_region(sampled, capture_bounds) else {
            return if dragging { Ok(Vec::new()) } else { Err("WGC region crosses canvas bounds".into()) };
        };
        if self.session.as_ref().is_none_or(|s| s.monitor != monitor || s.hwnd != hwnd || s.bounds != bounds || margin > s.padding) {
            self.session = None;
            self.caches.iter_mut().for_each(FrameCache::clear);
            self.session = Some(MonitorSession::new(monitor, bounds, capture_bounds, hwnd, self.wake.clone()).map_err(|e| e.to_string())?);
        }
        let session = self.session.as_mut().unwrap();
        for (i, rk) in session.read_keys.iter_mut().enumerate() {
            if active_surfaces & (1 << i) == 0 { *rk = None; }
        }
        session.set_capture_bounds(capture_bounds);
        session.dragging = dragging;
        session.padding = margin;
        let Some(pixels) = session.pixels_padded(sampled, key, crop, slot.unwrap_or(0), slot.map(|_| key)).map_err(|e| e.to_string())? else {
            return Ok(Vec::new());
        };
        if let Some(slot) = slot {
            super::liquid_events::record_region(slot, key);
            self.caches[slot].frame(key, pixels)
        } else {
            Ok(super::liquid_capture::bmp_frame(key.width, key.height, pixels))
        }
    }
    pub fn expire_idle(&mut self) {
        if self.session.as_ref().is_some_and(|s| s.last_read.elapsed() >= IDLE_SESSION) {
            self.session = None;
            self.caches.iter_mut().for_each(FrameCache::clear);
        }
    }
}

fn dirty_overlaps(dirty: windows::Graphics::RectInt32, monitor: RECT, region: RECT) -> bool {
    let (l, t) = (i64::from(monitor.left) + i64::from(dirty.X), i64::from(monitor.top) + i64::from(dirty.Y));
    dirty.Width > 0 && dirty.Height > 0 && l < i64::from(region.right) && t < i64::from(region.bottom)
        && l + i64::from(dirty.Width) > i64::from(region.left) && t + i64::from(dirty.Height) > i64::from(region.top)
}

fn clipped_key(key: FrameKey, bounds: RECT) -> Option<FrameKey> {
    let (x, y) = (key.x.max(bounds.left), key.y.max(bounds.top));
    let right = key.x.checked_add_unsigned(key.width)?.min(bounds.right);
    let bottom = key.y.checked_add_unsigned(key.height)?.min(bounds.bottom);
    (right > x && bottom > y).then_some(FrameKey { x, y, width: (right - x) as u32, height: (bottom - y) as u32, ..key })
}

fn copy_padded_rows(dst: &mut [u8], src_row: impl Fn(usize) -> &'static [u8], sampled: FrameKey, requested: FrameKey) {
    let (dst_stride, src_stride) = (requested.width as usize * 4, sampled.width as usize * 4);
    let left = (sampled.x - requested.x) as usize * 4;
    let right_start = left + src_stride;
    let (max_sy, y_off) = (sampled.height as i64 - 1, requested.y as i64 - sampled.y as i64);
    for (y, row) in dst.chunks_exact_mut(dst_stride).enumerate() {
        let source = src_row((y_off + y as i64).clamp(0, max_sy) as usize);
        row[left..right_start].copy_from_slice(source);
        for px in row[..left].chunks_exact_mut(4) { px.copy_from_slice(&source[..4]); }
        for px in row[right_start..].chunks_exact_mut(4) { px.copy_from_slice(&source[src_stride - 4..]); }
    }
}

fn crop_region(key: FrameKey, bounds: RECT) -> Option<D3D11_BOX> {
    let (x, y) = (key.x.checked_sub(bounds.left)?, key.y.checked_sub(bounds.top)?);
    let (right, bottom) = (x.checked_add_unsigned(key.width)?, y.checked_add_unsigned(key.height)?);
    if key.width == 0 || key.height == 0
        || u64::from(key.width) * u64::from(key.height) > super::liquid_capture::MAX_PADDED_FRAME_PIXELS
        || x < 0 || y < 0 || right > bounds.right.checked_sub(bounds.left)? || bottom > bounds.bottom.checked_sub(bounds.top)?
    { return None; }
    Some(D3D11_BOX { left: x as u32, top: y as u32, right: right as u32, bottom: bottom as u32, front: 0, back: 1 })
}

fn drag_capture_bounds(rect: RECT, monitor: RECT, previous: Option<RECT>) -> RECT {
    let r = RECT {
        left: rect.left.max(monitor.left), top: rect.top.max(monitor.top),
        right: rect.right.min(monitor.right), bottom: rect.bottom.min(monitor.bottom),
    };
    if let Some(c) = previous {
        if r.left >= c.left && r.top >= c.top && r.right <= c.right && r.bottom <= c.bottom { return c; }
    }
    RECT {
        left: r.left.saturating_sub(DRAG_CACHE_MARGIN_PX).max(monitor.left),
        top: r.top.saturating_sub(DRAG_CACHE_MARGIN_PX).max(monitor.top),
        right: r.right.saturating_add(DRAG_CACHE_MARGIN_PX).min(monitor.right),
        bottom: r.bottom.saturating_add(DRAG_CACHE_MARGIN_PX).min(monitor.bottom),
    }
}

struct MonitorSession {
    monitor: HMONITOR, bounds: RECT, capture_bounds: RECT, hwnd: usize,
    device: ID3D11Device, context: ID3D11DeviceContext,
    pool: Direct3D11CaptureFramePool, session: GraphicsCaptureSession,
    latest: Option<ID3D11Texture2D>, latest_size: (u32, u32), latest_valid: bool, dragging: bool,
    staging: [Option<(u32, u32, ID3D11Texture2D)>; 2], scratch: Vec<u8>,
    last_read: Instant, padding: u32, frame_token: Option<i64>,
    revisions: [u64; 2], read_keys: [Option<(FrameKey, u64)>; 2],
}
impl Drop for MonitorSession {
    fn drop(&mut self) {
        if let Some(tok) = self.frame_token.take() { let _ = self.pool.RemoveFrameArrived(tok); }
        let _ = self.session.Close();
        let _ = self.pool.Close();
        super::capture_log::log_event("WGC", "monitor session closed");
    }
}
impl MonitorSession {
    fn new(monitor: HMONITOR, bounds: RECT, capture_bounds: RECT, hwnd: usize, wake: Arc<dyn Fn() + Send + Sync>) -> windows::core::Result<Self> {
        let borderless = request_borderless()?;
        let (mut device, mut context) = (None, None);
        unsafe {
            D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context))?;
        }
        let (device, context) = (device.unwrap(), context.unwrap());
        let cap_dev: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&device.cast::<IDXGIDevice>()?)? }.cast()?;
        let factory: IGraphicsCaptureItemInterop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem = unsafe { factory.CreateForMonitor(monitor)? };
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&cap_dev, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, item.Size()?)?;
        let session = pool.CreateCaptureSession(&item)?;
        let mut res = Self {
            monitor, bounds, capture_bounds, hwnd, device, context, pool, session,
            latest: None, latest_size: (0, 0), latest_valid: false, dragging: false,
            staging: [None, None], scratch: Vec::new(), last_read: Instant::now(),
            padding: 0, frame_token: None, revisions: [0, 0], read_keys: [None, None],
        };
        let filter: DisplaySession = res.session.cast()?;
        let excluded: windows_collections::IIterable<WindowId> = vec![WindowId { Value: hwnd as u64 }].into();
        let mut iter = 0;
        unsafe { (filter.vtable().set)(filter.as_raw(), excluded.as_raw(), &mut iter).ok()?; }
        res.session.SetIsCursorCaptureEnabled(false)?;
        if borderless { res.session.SetIsBorderRequired(false)?; }
        res.frame_token = Some(res.pool.FrameArrived(&windows::Foundation::TypedEventHandler::new(move |_, _| { wake(); Ok(()) }))?);
        res.session.StartCapture()?;
        super::capture_log::log_event("WGC", "monitor session started (per-session exclusion; affinity unchanged)");
        Ok(res)
    }

    fn pixels_padded(&mut self, sampled: FrameKey, requested: FrameKey, crop: D3D11_BOX, slot: usize, cache_key: Option<FrameKey>) -> windows::core::Result<Option<&[u8]>> {
        self.last_read = Instant::now();
        loop {
            self.drain_frames()?;
            if self.latest_valid { break; }
            if self.latest.is_some() { return Ok(None); }
            if self.last_read.elapsed() >= FIRST_FRAME_WAIT {
                return Err(windows::core::Error::new(HRESULT(0x800705B4u32 as i32), "WGC first frame timeout"));
            }
            std::thread::sleep(FRAME_POLL);
        }
        if cache_key.is_some_and(|k| self.read_keys[slot] == Some((k, self.revisions[slot]))) { return Ok(None); }
        let texture = self.latest.as_ref().unwrap();
        let surface = &mut self.staging[slot];
        if surface.as_ref().is_none_or(|(w, h, _)| *w != sampled.width || *h != sampled.height) {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: sampled.width, Height: sampled.height, MipLevels: 1, ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, ..Default::default()
            };
            let mut stg = None;
            unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut stg))?; }
            *surface = Some((sampled.width, sampled.height, stg.unwrap()));
        }
        let staging = &surface.as_ref().unwrap().2;
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            self.context.CopySubresourceRegion(staging, 0, 0, 0, 0, texture, 0, Some(&crop));
            self.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        }
        let dst_len = requested.width as usize * requested.height as usize * 4;
        if self.scratch.len() != dst_len { self.scratch.resize(dst_len, 0); }
        let (src_stride, pitch, src_base) = (sampled.width as usize * 4, mapped.RowPitch as usize, mapped.pData as *const u8);
        if sampled == requested {
            for (row, dst) in self.scratch.chunks_exact_mut(src_stride).enumerate() {
                dst.copy_from_slice(unsafe { std::slice::from_raw_parts(src_base.add(row * pitch), src_stride) });
            }
        } else {
            copy_padded_rows(&mut self.scratch, |sy| unsafe { std::slice::from_raw_parts(src_base.add(sy * pitch), src_stride) }, sampled, requested);
        }
        unsafe { self.context.Unmap(staging, 0); }
        if let Some(k) = cache_key { self.read_keys[slot] = Some((k, self.revisions[slot])); }
        Ok(Some(&self.scratch))
    }

    fn drain_frames(&mut self) -> windows::core::Result<bool> {
        let (mut relevant, mut need_copy, mut slot_dirty) = (false, false, [false, false]);
        let mut latest_frame: Option<Direct3D11CaptureFrame> = None;
        for _ in 0..2 {
            match self.pool.TryGetNextFrame() {
                Ok(frame) => {
                    let check = (|| -> windows::core::Result<()> {
                        let dirty = match frame.DirtyRegions() {
                            Ok(r) => Some(r.into_iter().collect::<Vec<_>>()),
                            Err(e) if e.code() == windows::Win32::Foundation::E_NOINTERFACE => None,
                            Err(e) => return Err(e),
                        };
                        let touches = |rect| dirty.as_ref().is_none_or(|rs| rs.iter().any(|r| dirty_overlaps(*r, self.bounds, rect)));
                        for (i, entry) in self.read_keys.iter().enumerate() {
                            if let Some((k, _)) = entry {
                                if touches(RECT { left: k.x, top: k.y, right: k.x + k.width as i32, bottom: k.y + k.height as i32 }) {
                                    slot_dirty[i] = true; relevant = true;
                                }
                            } else { slot_dirty[i] = true; }
                        }
                        if !self.latest_valid || touches(self.capture_bounds) { need_copy = true; }
                        Ok(())
                    })();
                    if let Err(err) = check {
                        let _ = frame.Close();
                        if let Some(prev) = latest_frame.take() { let _ = prev.Close(); }
                        return Err(err);
                    }
                    if let Some(prev) = latest_frame.replace(frame) { prev.Close()?; }
                }
                Err(e) if e.code().is_ok() => break,
                Err(e) => { if let Some(prev) = latest_frame.take() { let _ = prev.Close(); } return Err(e); }
            }
        }
        if let Some(frame) = latest_frame {
            let copy_res = if need_copy {
                let was_valid = self.latest_valid;
                let res = self.copy_canvas(&frame);
                if res.is_ok() {
                    for (i, dirty) in slot_dirty.into_iter().enumerate() {
                        if !was_valid || dirty { self.revisions[i] = self.revisions[i].wrapping_add(1); }
                    }
                }
                res
            } else { Ok(()) };
            frame.Close()?;
            copy_res?;
        }
        Ok(relevant)
    }

    fn set_capture_bounds(&mut self, next: RECT) {
        if self.capture_bounds != next { self.capture_bounds = next; self.latest_valid = false; }
    }

    fn copy_canvas(&mut self, frame: &Direct3D11CaptureFrame) -> windows::core::Result<()> {
        let size = frame.ContentSize()?;
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        let texture: ID3D11Texture2D = unsafe { access.GetInterface()? };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc); }
        if size.Width != self.bounds.right - self.bounds.left || size.Height != self.bounds.bottom - self.bounds.top
            || desc.Width < size.Width as u32 || desc.Height < size.Height as u32
        {
            return Err(windows::core::Error::new(HRESULT(0x8000000Bu32 as i32), "WGC monitor size changed"));
        }
        let src = D3D11_BOX {
            left: (self.capture_bounds.left - self.bounds.left) as u32, top: (self.capture_bounds.top - self.bounds.top) as u32,
            right: (self.capture_bounds.right - self.bounds.left) as u32, bottom: (self.capture_bounds.bottom - self.bounds.top) as u32,
            front: 0, back: 1,
        };
        let (tw, th) = (src.right - src.left, src.bottom - src.top);
        if self.latest.is_none() || self.latest_size != (tw, th) {
            desc.Width = tw; desc.Height = th; desc.BindFlags = 0; desc.MiscFlags = 0;
            let mut resized = None;
            unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut resized))?; }
            self.latest = resized; self.latest_size = (tw, th);
        }
        unsafe { self.context.CopySubresourceRegion(self.latest.as_ref().unwrap(), 0, 0, 0, 0, &texture, 0, Some(&src)); }
        self.latest_valid = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::liquid_capture::padded_key;

    #[test]
    fn padding_clipping_and_drag_cache_preserve_real_pixels() {
        let mon = RECT { left: 0, top: 0, right: 2560, bottom: 1440 };
        let padded = RECT { left: 2454, top: 358, right: 2602, bottom: 642 };
        let cached = drag_capture_bounds(padded, mon, None);
        assert_eq!(drag_capture_bounds(RECT { top: 378, bottom: 662, ..padded }, mon, Some(cached)), cached);

        let key = FrameKey { x: 0, y: 0, width: 520, height: 1200, generation: 1 };
        let pk = padded_key(key, 144).unwrap();
        assert_eq!((pk.width, pk.height), (808, 1488));
        assert!(!FrameCache::default().frame(pk, &vec![0; pk.width as usize * pk.height as usize * 4]).unwrap().is_empty());

        let orig = FrameKey { x: -2, y: 1, width: 2, height: 2, generation: 3 };
        let req = padded_key(orig, 1).unwrap();
        let bounds = RECT { left: -8, top: 0, right: 0, bottom: 8 };
        let sampled = clipped_key(req, bounds).unwrap();
        assert_eq!((sampled.x, sampled.y, sampled.width, sampled.height), (-3, 0, 3, 4));
        let px: &'static [u8] = Box::leak((0..12u8).flat_map(|n| [n, 0, 0, 255]).collect::<Vec<_>>().into_boxed_slice());
        let mut out = vec![0; 4 * 4 * 4];
        copy_padded_rows(&mut out, |sy| &px[sy * 12..(sy + 1) * 12], sampled, req);
        assert_eq!(out.chunks_exact(4).map(|p| p[0]).collect::<Vec<_>>(), vec![0, 1, 2, 2, 3, 4, 5, 5, 6, 7, 8, 8, 9, 10, 11, 11]);
        assert!(padded_key(orig, 513).is_err());
        assert!(padded_key(FrameKey { width: u32::MAX, ..orig }, 1).is_err());
    }

    #[test]
    fn dirty_regions_crop_drag_and_wgc_policy() {
        let bounds = RECT { left: -1024, top: -200, right: 0, bottom: 1080 };
        let region = RECT { left: -64, top: 400, right: 0, bottom: 600 };
        assert!(dirty_overlaps(windows::Graphics::RectInt32 { X: 960, Y: 600, Width: 64, Height: 1 }, bounds, region));
        assert!(!dirty_overlaps(windows::Graphics::RectInt32 { X: 0, Y: 0, Width: 50, Height: 50 }, bounds, region));
        assert!(!dirty_overlaps(windows::Graphics::RectInt32 { X: 960, Y: 800, Width: 64, Height: 10 }, bounds, region));

        for v in [None, Some("0"), Some("1"), Some("invalid")] {
            assert!(default_enabled(false, v));
            assert_eq!(default_enabled(true, v), v != Some("0"));
        }

        let mon = RECT { left: -1024, top: 0, right: 0, bottom: 1280 };
        let cached = drag_capture_bounds(region, mon, None);
        assert_eq!(drag_capture_bounds(RECT { top: 450, bottom: 650, ..region }, mon, Some(cached)), cached);
        assert_ne!(drag_capture_bounds(RECT { top: 800, bottom: 1000, ..region }, mon, Some(cached)), cached);

        let key = FrameKey { x: -1024, y: -200, width: 64, height: 72, generation: 1 };
        let crop = crop_region(key, bounds).unwrap();
        assert_eq!((crop.left, crop.top, crop.right, crop.bottom), (0, 0, 64, 72));
        assert!(crop_region(FrameKey { x: -32, ..key }, bounds).is_none());
        assert!(crop_region(FrameKey { width: u32::MAX, ..key }, bounds).is_none());
        assert!(crop_region(FrameKey { y: -201, ..key }, bounds).is_none());
    }
}
