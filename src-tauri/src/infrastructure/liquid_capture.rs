//! Bounded capture buffers. GDI handles are created, used and dropped on one worker thread.
use std::sync::{
    atomic::{AtomicU64, Ordering},
    mpsc, Arc, Mutex,
};
use tokio::sync::oneshot;

const FRAME_HEADER: usize = 12;
pub(super) const MAX_FRAME_PIXELS: u64 = 1_048_576;
// Blur support is additional to the established content budget (e.g. 200% DPI).
pub(super) const MAX_PADDED_FRAME_PIXELS: u64 = MAX_FRAME_PIXELS * 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameKey {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub generation: u64,
}

/// Image support and session reserve differ so first detail opening needs no new desktop frame.
#[derive(Clone, Copy, Default)]
pub struct CapturePadding {
    pub image: u32,
    pub cache: u32,
}

/// Three blur radii at high DPI; reject oversized IPC requests before allocation.
pub const MAX_CAPTURE_PADDING: u32 = 512;
pub fn padded_key(key: FrameKey, padding: u32) -> Result<FrameKey, String> {
    if padding > MAX_CAPTURE_PADDING {
        return Err("Invalid Liquid capture padding".into());
    }
    let width = key
        .width
        .checked_add(padding * 2)
        .ok_or("Liquid padding overflow")?;
    let height = key
        .height
        .checked_add(padding * 2)
        .ok_or("Liquid padding overflow")?;
    if u64::from(width) * u64::from(height) > MAX_PADDED_FRAME_PIXELS {
        return Err("Invalid padded Liquid dimensions".into());
    }
    Ok(FrameKey {
        x: key
            .x
            .checked_sub(padding as i32)
            .ok_or("Liquid padding origin overflow")?,
        y: key
            .y
            .checked_sub(padding as i32)
            .ok_or("Liquid padding origin overflow")?,
        width,
        height,
        ..key
    })
}

#[derive(Default)]
pub struct FrameCache {
    key: Option<FrameKey>,
    source: Vec<u8>,
}

/// Compare two BGRA buffers ignoring the reserved alpha byte (byte 3 of each pixel).
#[inline]
fn bgra_rgb_equal(a: &[u8], b: &[u8]) -> bool {
    debug_assert_eq!(a.len(), b.len());
    debug_assert_eq!(a.len() % 4, 0);
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 support verified above; a.len() == b.len() and multiple of 4.
            return unsafe { bgra_rgb_equal_avx2(a, b) };
        }
    }
    bgra_rgb_equal_scalar(a, b)
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn bgra_rgb_equal_avx2(a: &[u8], b: &[u8]) -> bool {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    let len = a.len();
    let mut i = 0usize;
    let mask = _mm256_set1_epi32(0x00FF_FFFF_u32 as i32);
    let a_ptr = a.as_ptr();
    let b_ptr = b.as_ptr();
    while i + 32 <= len {
        let va = _mm256_loadu_si256(a_ptr.add(i) as *const __m256i);
        let vb = _mm256_loadu_si256(b_ptr.add(i) as *const __m256i);
        let diff = _mm256_xor_si256(va, vb);
        if _mm256_testz_si256(diff, mask) == 0 {
            return false;
        }
        i += 32;
    }
    bgra_rgb_equal_scalar(&a[i..], &b[i..])
}

#[inline]
fn bgra_rgb_equal_scalar(a: &[u8], b: &[u8]) -> bool {
    let mut ca = a.chunks_exact(8);
    let mut cb = b.chunks_exact(8);
    for (xa, xb) in ca.by_ref().zip(cb.by_ref()) {
        let ua = u64::from_le_bytes(xa.try_into().unwrap());
        let ub = u64::from_le_bytes(xb.try_into().unwrap());
        if ((ua ^ ub) & 0x00FF_FFFF_00FF_FFFF) != 0 {
            return false;
        }
    }
    for (xa, xb) in ca.remainder().chunks_exact(4).zip(cb.remainder().chunks_exact(4)) {
        if xa[0] != xb[0] || xa[1] != xb[1] || xa[2] != xb[2] {
            return false;
        }
    }
    true
}

/// Convert BGRA8 pixels directly into an LQ01 RGBA8 frame (with opaque alpha=255),
/// skipping zero-initialization of the pixel buffer.
fn encode_lq01_bgra(key: FrameKey, bgra: &[u8]) -> Vec<u8> {
    let total = FRAME_HEADER + bgra.len();
    let mut out = Vec::<u8>::with_capacity(total);
    out.extend_from_slice(b"LQ01");
    out.extend_from_slice(&key.width.to_le_bytes());
    out.extend_from_slice(&key.height.to_le_bytes());
    let dst = &mut out.spare_capacity_mut()[..bgra.len()];
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 verified; dst has bgra.len() writable bytes (multiple of 4).
            unsafe {
                swizzle_bgra_to_rgba_avx2(bgra, dst.as_mut_ptr() as *mut u8);
                out.set_len(total);
            }
            return out;
        }
    }
    // SAFETY: swizzle_bgra_to_rgba_scalar writes every byte of dst[..bgra.len()].
    unsafe {
        swizzle_bgra_to_rgba_scalar(bgra, dst.as_mut_ptr() as *mut u8);
        out.set_len(total);
    }
    out
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn swizzle_bgra_to_rgba_avx2(src: &[u8], dst: *mut u8) {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    let len = src.len();
    let src_ptr = src.as_ptr();
    // Shuffle each 4-byte pixel [B, G, R, A] -> [R, G, B, A] across both 128-bit lanes.
    let shuf = _mm256_setr_epi8(
        2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15,
        2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15,
    );
    let alpha = _mm256_set1_epi32(0xFF00_0000_u32 as i32);
    let mut i = 0usize;
    while i + 32 <= len {
        let v = _mm256_loadu_si256(src_ptr.add(i) as *const __m256i);
        let rgba = _mm256_or_si256(_mm256_shuffle_epi8(v, shuf), alpha);
        _mm256_storeu_si256(dst.add(i) as *mut __m256i, rgba);
        i += 32;
    }
    swizzle_bgra_to_rgba_scalar(&src[i..], dst.add(i));
}

#[inline]
unsafe fn swizzle_bgra_to_rgba_scalar(src: &[u8], mut dst: *mut u8) {
    for px in src.chunks_exact(4) {
        let v = u32::from_le_bytes([px[0], px[1], px[2], px[3]]);
        let rgba = ((v & 0x00FF_0000) >> 16)
            | (v & 0x0000_FF00)
            | ((v & 0x0000_00FF) << 16)
            | 0xFF00_0000;
        let out = rgba.to_le_bytes();
        std::ptr::copy_nonoverlapping(out.as_ptr(), dst, 4);
        dst = dst.add(4);
    }
}

impl FrameCache {
    pub fn clear(&mut self) {
        *self = Self::default();
    }
    pub fn frame(&mut self, key: FrameKey, bgra: &[u8]) -> Result<Vec<u8>, String> {
        let count = u64::from(key.width) * u64::from(key.height);
        if count == 0 || count > MAX_PADDED_FRAME_PIXELS || bgra.len() != count as usize * 4 {
            return Err("Invalid Liquid pixel buffer".into());
        }
        // Most idle desktops are byte-identical. Compare in bulk before checking RGB.
        if self.key == Some(key)
            && (self.source == bgra || bgra_rgb_equal(&self.source, bgra))
        {
            return Ok(Vec::new());
        }
        let encoded = encode_lq01_bgra(key, bgra);
        self.key = Some(key);
        if self.source.len() == bgra.len() {
            self.source.copy_from_slice(bgra);
        } else {
            self.source.clear();
            self.source.extend_from_slice(bgra);
        }
        Ok(encoded)
    }
}

struct Job {
    epoch: u64,
    hwnd: usize,
    key: FrameKey,
    surface: Option<usize>,
    dragging: bool,
    padding: CapturePadding,
    active_surfaces: u8,
    reply: oneshot::Sender<Result<Vec<u8>, String>>,
}
enum Message {
    Capture(Job),
    FrameReady,
    Reset,
}
#[derive(Default)]
pub struct CaptureWorker {
    sender: Mutex<Option<Arc<mpsc::SyncSender<Message>>>>,
    epoch: Arc<AtomicU64>,
}
impl CaptureWorker {
    fn sender(&self) -> Result<Arc<mpsc::SyncSender<Message>>, String> {
        let mut sender = self.sender.lock().map_err(|e| e.to_string())?;
        if let Some(sender) = &*sender {
            return Ok(sender.clone());
        }
        let (tx, rx) = mpsc::sync_channel(2);
        let epoch = self.epoch.clone();
        // A weak sender avoids keeping the worker alive through its own callback.
        let frame_sender = Arc::new(tx.clone());
        let wake_sender = Arc::downgrade(&frame_sender);
        std::thread::Builder::new()
            .name("liquid-capture".into())
            .spawn(move || {
                let mut applied_epoch = epoch.load(Ordering::SeqCst);
                #[cfg(windows)]
                let mut surfaces: [Option<Surface>; 2] = [None, None];
                #[cfg(windows)]
                let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                    if let Some(sender) = wake_sender.upgrade() {
                        // Full means a read/reset already wakes the worker; source frames
                        // stay in the bounded WGC pool until that request drains them.
                        let _ = sender.try_send(Message::FrameReady);
                    }
                });
                #[cfg(windows)]
                let mut wgc = super::liquid_wgc::WgcCapture::new(wake.clone());
                #[cfg(windows)]
                let apartment = if super::liquid_wgc::enabled() {
                    unsafe {
                        windows::Win32::System::WinRT::RoInitialize(
                            windows::Win32::System::WinRT::RO_INIT_MULTITHREADED,
                        )
                    }
                } else {
                    Ok(())
                };
                loop {
                    #[cfg(windows)]
                    let timed = super::liquid_wgc::enabled();
                    #[cfg(not(windows))]
                    let timed = false;
                    let received = if timed {
                        rx.recv_timeout(std::time::Duration::from_secs(1))
                    } else {
                        rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected)
                    };
                    let message = match received {
                        Ok(message) => message,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            #[cfg(windows)]
                            wgc.expire_idle();
                            continue;
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    };
                    let current_epoch = epoch.load(Ordering::SeqCst);
                    if current_epoch != applied_epoch {
                        #[cfg(windows)]
                        {
                            surfaces = [None, None];
                            wgc = super::liquid_wgc::WgcCapture::new(wake.clone());
                        }
                        applied_epoch = current_epoch;
                    }
                    match message {
                        Message::Reset => {}
                        Message::FrameReady => {
                            #[cfg(windows)]
                            {
                                // Source frames can keep the queue busy even after a
                                // renderer disappears; expiry cannot depend on timeout.
                                wgc.expire_idle();
                                if wgc.refresh() {
                                    super::liquid_events::notify_frame();
                                }
                            }
                        }
                        Message::Capture(job) => {
                            if job.epoch != current_epoch {
                                // Cancellation is not a capture failure: the current renderer retries.
                                let _ = job.reply.send(Ok(Vec::new()));
                                continue;
                            }
                            #[cfg(windows)]
                            let result = if super::liquid_wgc::enabled() {
                                match &apartment {
                                    Ok(()) => wgc.capture(
                                        job.hwnd,
                                        job.key,
                                        job.surface,
                                        job.dragging,
                                        job.padding,
                                        job.active_surfaces,
                                    ),
                                    Err(error) => Err(format!("WGC apartment: {error}")),
                                }
                            } else {
                                padded_key(job.key, job.padding.image)
                                    .and_then(|key| capture(&mut surfaces, key, job.surface))
                            };
                            #[cfg(not(windows))]
                            let result = {
                                let _ = (job.key, job.surface);
                                Err("Live Liquid backdrop requires Windows".into())
                            };
                            let _ = job.reply.send(result);
                        }
                    }
                }
                #[cfg(windows)]
                {
                    drop(wgc);
                    if super::liquid_wgc::enabled() && apartment.is_ok() {
                        unsafe {
                            windows::Win32::System::WinRT::RoUninitialize();
                        }
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        *sender = Some(frame_sender.clone());
        Ok(frame_sender)
    }
    pub async fn frame(
        &self,
        hwnd: usize,
        key: FrameKey,
        surface: Option<u8>,
        dragging: bool,
        padding: CapturePadding,
        active_surfaces: u8,
    ) -> Result<Vec<u8>, String> {
        if padding.image > padding.cache || padding.cache > MAX_CAPTURE_PADDING {
            return Err("Invalid Liquid cache padding".into());
        }
        if active_surfaces > 3 || surface.is_some_and(|s| s > 1 || active_surfaces & (1 << s) == 0)
        {
            return Err("Invalid Liquid surface".into());
        }
        let sender = self.sender()?;
        let (reply, result) = oneshot::channel();
        match sender.try_send(Message::Capture(Job {
            epoch: self.epoch.load(Ordering::SeqCst),
            hwnd,
            key,
            surface: surface.map(usize::from),
            dragging,
            padding,
            active_surfaces,
            reply,
        })) {
            Ok(()) => {}
            // A transient backlog is not a failed capture backend. Keep the last
            // painted frame and let the bounded renderer schedule its next read.
            Err(mpsc::TrySendError::Full(_)) => return Ok(Vec::new()),
            Err(error) => return Err(format!("Liquid capture queue: {error}")),
        }
        result
            .await
            .map_err(|e| format!("Liquid capture worker: {e}"))?
    }
    pub fn reset(&self) -> Result<(), String> {
        let sender = self.sender.lock().map_err(|e| e.to_string())?;
        self.epoch.fetch_add(1, Ordering::SeqCst);
        if let Some(sender) = &*sender {
            match sender.try_send(Message::Reset) {
                Ok(()) | Err(mpsc::TrySendError::Full(_)) => {} // Queued work will observe the epoch before reading.
                Err(error) => return Err(format!("Liquid reset queue: {error}")),
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
use windows::Win32::Graphics::Gdi::*;
#[cfg(windows)]
struct Surface {
    desktop: HDC,
    memory: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    pixels: *mut u8,
    width: u32,
    height: u32,
    cache: FrameCache,
}
#[cfg(windows)]
impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            if !self.previous.0.is_null() {
                SelectObject(self.memory, self.previous);
            }
            if !self.bitmap.0.is_null() {
                let _ = DeleteObject(self.bitmap.into());
            }
            if !self.memory.0.is_null() {
                let _ = DeleteDC(self.memory);
            }
            if !self.desktop.0.is_null() {
                ReleaseDC(None, self.desktop);
            }
        }
    }
}
#[cfg(windows)]
impl Surface {
    unsafe fn new(width: u32, height: u32) -> Result<Self, String> {
        let mut surface = Self {
            desktop: GetDC(None),
            memory: HDC::default(),
            bitmap: HBITMAP::default(),
            previous: HGDIOBJ::default(),
            pixels: std::ptr::null_mut(),
            width,
            height,
            cache: FrameCache::default(),
        };
        if surface.desktop.0.is_null() {
            return Err("Liquid GetDC failed".into());
        }
        surface.memory = CreateCompatibleDC(Some(surface.desktop));
        if surface.memory.0.is_null() {
            return Err("Liquid CreateCompatibleDC failed".into());
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = std::ptr::null_mut();
        surface.bitmap = CreateDIBSection(
            Some(surface.desktop),
            &info,
            DIB_RGB_COLORS,
            &mut pixels,
            None,
            0,
        )
        .map_err(|e| format!("Liquid CreateDIBSection: {e}"))?;
        surface.pixels = pixels.cast();
        surface.previous = SelectObject(surface.memory, surface.bitmap.into());
        if surface.previous.0.is_null() || surface.previous.0 as isize == -1 {
            surface.previous = HGDIOBJ::default();
            return Err("Liquid SelectObject failed".into());
        }
        Ok(surface)
    }
    unsafe fn read(&mut self, key: FrameKey, raw: bool) -> Result<Vec<u8>, String> {
        BitBlt(
            self.memory,
            0,
            0,
            self.width as i32,
            self.height as i32,
            Some(self.desktop),
            key.x,
            key.y,
            SRCCOPY,
        )
        .map_err(|e| format!("Liquid BitBlt: {e}"))?;
        if !GdiFlush().as_bool() {
            return Err("Liquid GdiFlush failed".into());
        }
        let pixels =
            std::slice::from_raw_parts(self.pixels, (self.width * self.height * 4) as usize);
        if raw {
            return self.cache.frame(key, pixels);
        }
        Ok(bmp_frame(self.width, self.height, pixels))
    }
}

// Preserve BMP for existing native diagnostics and older callers on both backends.
pub(super) fn bmp_frame(width: u32, height: u32, pixels: &[u8]) -> Vec<u8> {
    const BMP_HEADER: usize = 54;
    let mut bytes = vec![0u8; BMP_HEADER + pixels.len()];
    bytes[..2].copy_from_slice(b"BM");
    let len = bytes.len() as u32;
    bytes[2..6].copy_from_slice(&len.to_le_bytes());
    bytes[10..14].copy_from_slice(&(BMP_HEADER as u32).to_le_bytes());
    bytes[14..18].copy_from_slice(&40u32.to_le_bytes());
    bytes[18..22].copy_from_slice(&(width as i32).to_le_bytes());
    bytes[22..26].copy_from_slice(&(-(height as i32)).to_le_bytes());
    bytes[26..28].copy_from_slice(&1u16.to_le_bytes());
    bytes[28..30].copy_from_slice(&32u16.to_le_bytes());
    bytes[BMP_HEADER..].copy_from_slice(pixels);
    bytes
}
#[cfg(windows)]
fn capture(
    surfaces: &mut [Option<Surface>; 2],
    key: FrameKey,
    slot: Option<usize>,
) -> Result<Vec<u8>, String> {
    let count = u64::from(key.width) * u64::from(key.height);
    if count == 0 || count > MAX_PADDED_FRAME_PIXELS {
        return Err("Invalid Liquid capture dimensions".into());
    }
    if let Some(slot) = slot {
        super::liquid_events::record_region(slot, key);
    }
    let surface = &mut surfaces[slot.unwrap_or(0)];
    if surface
        .as_ref()
        .is_none_or(|s| s.width != key.width || s.height != key.height)
    {
        *surface = Some(unsafe { Surface::new(key.width, key.height)? });
    }
    unsafe { surface.as_mut().unwrap().read(key, slot.is_some()) }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    #[tokio::test]
    async fn capture_congestion_returns_no_frame_but_disconnect_is_an_error() {
        let (sender, receiver) = mpsc::sync_channel(2);
        let worker = CaptureWorker {
            sender: Mutex::new(Some(Arc::new(sender))),
            epoch: Arc::new(AtomicU64::new(0)),
        };
        worker.reset().unwrap();
        worker.reset().unwrap();
        let key = FrameKey {
            x: 0,
            y: 0,
            width: 8,
            height: 8,
            generation: 1,
        };
        assert_eq!(
            worker
                .frame(0, key, Some(0), false, CapturePadding::default(), 3)
                .await,
            Ok(Vec::new())
        );
        drop(receiver);
        assert!(worker
            .frame(0, key, Some(0), false, CapturePadding::default(), 3)
            .await
            .is_err());
    }
    #[test]
    fn repeated_reset_is_not_lost_when_worker_queue_is_full() {
        let (sender, receiver) = mpsc::sync_channel(2);
        let worker = CaptureWorker {
            sender: Mutex::new(Some(Arc::new(sender))),
            epoch: Arc::new(AtomicU64::new(0)),
        };
        for _ in 0..5 {
            worker.reset().unwrap();
        }
        assert_eq!(worker.epoch.load(Ordering::SeqCst), 5);
        assert!(matches!(receiver.try_recv(), Ok(Message::Reset)));
        assert!(matches!(receiver.try_recv(), Ok(Message::Reset)));
        assert!(receiver.try_recv().is_err());
    }
}
