//! Bounded capture buffers. GDI/WGC handles stay on the capture worker thread.
use std::sync::{atomic::{AtomicU64, Ordering}, mpsc, Arc, Mutex};
use tokio::sync::oneshot;

const FRAME_HEADER: usize = 12;
pub(super) const MAX_FRAME_PIXELS: u64 = 1_048_576;
pub(super) const MAX_PADDED_FRAME_PIXELS: u64 = MAX_FRAME_PIXELS * 4;
pub const MAX_CAPTURE_PADDING: u32 = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameKey { pub x: i32, pub y: i32, pub width: u32, pub height: u32, pub generation: u64 }

#[derive(Clone, Copy, Default)]
pub struct CapturePadding { pub image: u32, pub cache: u32 }

pub fn padded_key(key: FrameKey, padding: u32) -> Result<FrameKey, String> {
    if padding > MAX_CAPTURE_PADDING { return Err("Invalid Liquid capture padding".into()); }
    let width = key.width.checked_add(padding * 2).ok_or("Liquid padding overflow")?;
    let height = key.height.checked_add(padding * 2).ok_or("Liquid padding overflow")?;
    if u64::from(width) * u64::from(height) > MAX_PADDED_FRAME_PIXELS {
        return Err("Invalid padded Liquid dimensions".into());
    }
    Ok(FrameKey {
        x: key.x.checked_sub(padding as i32).ok_or("Liquid padding origin overflow")?,
        y: key.y.checked_sub(padding as i32).ok_or("Liquid padding origin overflow")?,
        width, height, ..key
    })
}

#[derive(Default)]
pub struct FrameCache { key: Option<FrameKey>, source: Vec<u8> }

fn bgra_rgb_equal(a: &[u8], b: &[u8]) -> bool {
    let (mut ca, mut cb) = (a.chunks_exact(8), b.chunks_exact(8));
    for (xa, xb) in ca.by_ref().zip(cb.by_ref()) {
        let ua = u64::from_le_bytes(xa.try_into().unwrap());
        let ub = u64::from_le_bytes(xb.try_into().unwrap());
        if ((ua ^ ub) & 0x00FF_FFFF_00FF_FFFF) != 0 { return false; }
    }
    ca.remainder().chunks_exact(4).zip(cb.remainder().chunks_exact(4))
        .all(|(xa, xb)| xa[..3] == xb[..3])
}

fn encode_lq01_bgra(key: FrameKey, bgra: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(FRAME_HEADER + bgra.len());
    out.extend_from_slice(b"LQ01");
    out.extend_from_slice(&key.width.to_le_bytes());
    out.extend_from_slice(&key.height.to_le_bytes());
    for px in bgra.chunks_exact(4) {
        out.extend_from_slice(&[px[2], px[1], px[0], 255]);
    }
    out
}

impl FrameCache {
    pub fn clear(&mut self) { *self = Self::default(); }
    pub fn frame(&mut self, key: FrameKey, bgra: &[u8]) -> Result<Vec<u8>, String> {
        let count = u64::from(key.width) * u64::from(key.height);
        if count == 0 || count > MAX_PADDED_FRAME_PIXELS || bgra.len() != count as usize * 4 {
            return Err("Invalid Liquid pixel buffer".into());
        }
        if self.key == Some(key) && (self.source == bgra || bgra_rgb_equal(&self.source, bgra)) {
            return Ok(Vec::new());
        }
        let encoded = encode_lq01_bgra(key, bgra);
        self.key = Some(key);
        self.source.clear();
        self.source.extend_from_slice(bgra);
        Ok(encoded)
    }
}

struct Job {
    epoch: u64, hwnd: usize, key: FrameKey, surface: Option<usize>, dragging: bool,
    padding: CapturePadding, active_surfaces: u8, reply: oneshot::Sender<Result<Vec<u8>, String>>,
}
enum Message { Capture(Job), FrameReady, Reset }

#[derive(Default)]
pub struct CaptureWorker {
    sender: Mutex<Option<Arc<mpsc::SyncSender<Message>>>>,
    epoch: Arc<AtomicU64>,
}

impl CaptureWorker {
    fn sender(&self) -> Result<Arc<mpsc::SyncSender<Message>>, String> {
        let mut sender = self.sender.lock().map_err(|e| e.to_string())?;
        if let Some(s) = &*sender { return Ok(s.clone()); }
        let (tx, rx) = mpsc::sync_channel(2);
        let epoch = self.epoch.clone();
        let frame_sender = Arc::new(tx);
        let wake_sender = Arc::downgrade(&frame_sender);
        std::thread::Builder::new().name("liquid-capture".into()).spawn(move || {
            let mut applied_epoch = epoch.load(Ordering::SeqCst);
            #[cfg(windows)] let mut surfaces: [Option<Surface>; 2] = [None, None];
            #[cfg(windows)] let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                if let Some(s) = wake_sender.upgrade() { let _ = s.try_send(Message::FrameReady); }
            });
            #[cfg(windows)] let mut wgc = super::liquid_wgc::WgcCapture::new(wake.clone());
            #[cfg(windows)] let apartment = if super::liquid_wgc::enabled() {
                unsafe { windows::Win32::System::WinRT::RoInitialize(windows::Win32::System::WinRT::RO_INIT_MULTITHREADED) }
            } else { Ok(()) };

            loop {
                #[cfg(windows)] let timed = super::liquid_wgc::enabled();
                #[cfg(not(windows))] let timed = false;
                let received = if timed {
                    rx.recv_timeout(std::time::Duration::from_secs(1))
                } else {
                    rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected)
                };
                let message = match received {
                    Ok(m) => m,
                    Err(mpsc::RecvTimeoutError::Timeout) => { #[cfg(windows)] wgc.expire_idle(); continue; }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                };
                let current_epoch = epoch.load(Ordering::SeqCst);
                if current_epoch != applied_epoch {
                    #[cfg(windows)] { surfaces = [None, None]; wgc = super::liquid_wgc::WgcCapture::new(wake.clone()); }
                    applied_epoch = current_epoch;
                }
                match message {
                    Message::Reset => {}
                    Message::FrameReady => {
                        #[cfg(windows)] { wgc.expire_idle(); if wgc.refresh() { super::liquid_events::notify_frame(); } }
                    }
                    Message::Capture(job) => {
                        if job.epoch != current_epoch { let _ = job.reply.send(Ok(Vec::new())); continue; }
                        #[cfg(windows)]
                        let result = if super::liquid_wgc::enabled() {
                            match &apartment {
                                Ok(()) => wgc.capture(job.hwnd, job.key, job.surface, job.dragging, job.padding, job.active_surfaces),
                                Err(e) => Err(format!("WGC apartment: {e}")),
                            }
                        } else {
                            padded_key(job.key, job.padding.image).and_then(|k| capture(&mut surfaces, k, job.surface))
                        };
                        #[cfg(not(windows))]
                        let result = Err("Live Liquid backdrop requires Windows".into());
                        let _ = job.reply.send(result);
                    }
                }
            }
            #[cfg(windows)] {
                drop(wgc);
                if super::liquid_wgc::enabled() && apartment.is_ok() {
                    unsafe { windows::Win32::System::WinRT::RoUninitialize(); }
                }
            }
        }).map_err(|e| e.to_string())?;
        *sender = Some(frame_sender.clone());
        Ok(frame_sender)
    }

    pub async fn frame(
        &self, hwnd: usize, key: FrameKey, surface: Option<u8>,
        dragging: bool, padding: CapturePadding, active_surfaces: u8,
    ) -> Result<Vec<u8>, String> {
        if padding.image > padding.cache || padding.cache > MAX_CAPTURE_PADDING {
            return Err("Invalid Liquid cache padding".into());
        }
        if active_surfaces > 3 || surface.is_some_and(|s| s > 1 || active_surfaces & (1 << s) == 0) {
            return Err("Invalid Liquid surface".into());
        }
        let sender = self.sender()?;
        let (reply, result) = oneshot::channel();
        match sender.try_send(Message::Capture(Job {
            epoch: self.epoch.load(Ordering::SeqCst), hwnd, key, surface: surface.map(usize::from),
            dragging, padding, active_surfaces, reply,
        })) {
            Ok(()) => result.await.map_err(|e| format!("Liquid capture worker: {e}"))?,
            Err(mpsc::TrySendError::Full(_)) => Ok(Vec::new()),
            Err(e) => Err(format!("Liquid capture queue: {e}")),
        }
    }

    pub fn reset(&self) -> Result<(), String> {
        let sender = self.sender.lock().map_err(|e| e.to_string())?;
        self.epoch.fetch_add(1, Ordering::SeqCst);
        if let Some(s) = &*sender {
            match s.try_send(Message::Reset) {
                Ok(()) | Err(mpsc::TrySendError::Full(_)) => {}
                Err(e) => return Err(format!("Liquid reset queue: {e}")),
            }
        }
        Ok(())
    }
}

pub(super) fn bmp_frame(width: u32, height: u32, pixels: &[u8]) -> Vec<u8> {
    const BMP_HEADER: usize = 54;
    let len = (BMP_HEADER + pixels.len()) as u32;
    let mut b = vec![0u8; len as usize];
    b[..2].copy_from_slice(b"BM");
    b[2..6].copy_from_slice(&len.to_le_bytes());
    b[10..14].copy_from_slice(&(BMP_HEADER as u32).to_le_bytes());
    b[14..18].copy_from_slice(&40u32.to_le_bytes());
    b[18..22].copy_from_slice(&(width as i32).to_le_bytes());
    b[22..26].copy_from_slice(&(-(height as i32)).to_le_bytes());
    b[26..28].copy_from_slice(&1u16.to_le_bytes());
    b[28..30].copy_from_slice(&32u16.to_le_bytes());
    b[BMP_HEADER..].copy_from_slice(pixels);
    b
}

#[cfg(windows)]
mod gdi {
    use super::*;
    use windows::Win32::Graphics::Gdi::*;

    pub struct Surface {
        desktop: HDC, memory: HDC, bitmap: HBITMAP, previous: HGDIOBJ,
        pixels: *mut u8, pub width: u32, pub height: u32, cache: FrameCache,
    }
    impl Drop for Surface {
        fn drop(&mut self) {
            unsafe {
                if !self.previous.0.is_null() { SelectObject(self.memory, self.previous); }
                if !self.bitmap.0.is_null() { let _ = DeleteObject(self.bitmap.into()); }
                if !self.memory.0.is_null() { let _ = DeleteDC(self.memory); }
                if !self.desktop.0.is_null() { ReleaseDC(None, self.desktop); }
            }
        }
    }
    impl Surface {
        pub unsafe fn new(width: u32, height: u32) -> Result<Self, String> {
            let mut s = Self {
                desktop: GetDC(None), memory: HDC::default(), bitmap: HBITMAP::default(),
                previous: HGDIOBJ::default(), pixels: std::ptr::null_mut(), width, height, cache: FrameCache::default(),
            };
            if s.desktop.0.is_null() { return Err("Liquid GetDC failed".into()); }
            s.memory = CreateCompatibleDC(Some(s.desktop));
            if s.memory.0.is_null() { return Err("Liquid CreateCompatibleDC failed".into()); }
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width as i32, biHeight: -(height as i32), biPlanes: 1, biBitCount: 32, ..Default::default()
                },
                ..Default::default()
            };
            let mut pixels = std::ptr::null_mut();
            s.bitmap = CreateDIBSection(Some(s.desktop), &info, DIB_RGB_COLORS, &mut pixels, None, 0)
                .map_err(|e| format!("Liquid CreateDIBSection: {e}"))?;
            s.pixels = pixels.cast();
            s.previous = SelectObject(s.memory, s.bitmap.into());
            if s.previous.0.is_null() || s.previous.0 as isize == -1 {
                s.previous = HGDIOBJ::default();
                return Err("Liquid SelectObject failed".into());
            }
            Ok(s)
        }
        pub unsafe fn read(&mut self, key: FrameKey, raw: bool) -> Result<Vec<u8>, String> {
            BitBlt(self.memory, 0, 0, self.width as i32, self.height as i32, Some(self.desktop), key.x, key.y, SRCCOPY)
                .map_err(|e| format!("Liquid BitBlt: {e}"))?;
            if !GdiFlush().as_bool() { return Err("Liquid GdiFlush failed".into()); }
            let px = std::slice::from_raw_parts(self.pixels, (self.width * self.height * 4) as usize);
            if raw { self.cache.frame(key, px) } else { Ok(bmp_frame(self.width, self.height, px)) }
        }
    }
    pub fn capture(surfaces: &mut [Option<Surface>; 2], key: FrameKey, slot: Option<usize>) -> Result<Vec<u8>, String> {
        let count = u64::from(key.width) * u64::from(key.height);
        if count == 0 || count > MAX_PADDED_FRAME_PIXELS { return Err("Invalid Liquid capture dimensions".into()); }
        if let Some(slot) = slot { super::super::liquid_events::record_region(slot, key); }
        let surface = &mut surfaces[slot.unwrap_or(0)];
        if surface.as_ref().is_none_or(|s| s.width != key.width || s.height != key.height) {
            *surface = Some(unsafe { Surface::new(key.width, key.height)? });
        }
        unsafe { surface.as_mut().unwrap().read(key, slot.is_some()) }
    }
}
#[cfg(windows)] use gdi::{capture, Surface};

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    #[tokio::test]
    async fn capture_congestion_returns_no_frame_but_disconnect_is_an_error() {
        let (tx, rx) = mpsc::sync_channel(2);
        let worker = CaptureWorker { sender: Mutex::new(Some(Arc::new(tx))), epoch: Arc::new(AtomicU64::new(0)) };
        worker.reset().unwrap(); worker.reset().unwrap();
        let key = FrameKey { x: 0, y: 0, width: 8, height: 8, generation: 1 };
        assert_eq!(worker.frame(0, key, Some(0), false, CapturePadding::default(), 3).await, Ok(Vec::new()));
        drop(rx);
        assert!(worker.frame(0, key, Some(0), false, CapturePadding::default(), 3).await.is_err());
    }
    #[test]
    fn repeated_reset_is_not_lost_when_worker_queue_is_full() {
        let (tx, rx) = mpsc::sync_channel(2);
        let worker = CaptureWorker { sender: Mutex::new(Some(Arc::new(tx))), epoch: Arc::new(AtomicU64::new(0)) };
        for _ in 0..5 { worker.reset().unwrap(); }
        assert_eq!(worker.epoch.load(Ordering::SeqCst), 5);
        assert!(matches!(rx.try_recv(), Ok(Message::Reset)));
        assert!(matches!(rx.try_recv(), Ok(Message::Reset)));
        assert!(rx.try_recv().is_err());
    }
}
