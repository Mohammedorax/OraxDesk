//! Experimental capture-worker API. No implicit negotiation or wire format.
use super::*;

unsafe extern "C" {
    fn od_avc(
        ptr: *mut std::ffi::c_void,
        rgba: *mut u8,
        bps: u32,
        key: i32,
        data: *mut *const u8,
        size: *mut u32,
    ) -> i32;
}

unsafe extern "C" {
    fn od_hybrid(
        rgba: *const u8,
        w: u32,
        h: u32,
        bps: u32,
        key: i32,
        out: *mut *const u8,
        size: *mut u32,
    ) -> i32;
}

type Reply = (Vec<u8>, bool);
struct Job(
    std::sync::Arc<Frame>,
    u32,
    bool,
    std::sync::mpsc::SyncSender<Reply>,
);
enum Command {
    Prime(u32, u32, u32, std::sync::mpsc::SyncSender<()>),
    Picture(Job),
}
// A hung native call retains its permit even after session shutdown.
struct WorkerPermit;
static WORKERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
impl Drop for WorkerPermit {
    fn drop(&mut self) {
        WORKERS.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}
struct Hybrid {
    late: Option<(std::time::Instant, std::sync::mpsc::Receiver<Reply>)>,
    stalls: u8,
    tx: std::sync::mpsc::SyncSender<Command>,
    size: Option<(u32, u32)>,
    pending: Option<(std::time::Instant, std::sync::mpsc::Receiver<()>)>,
}
impl boundary_session::VideoEncoder for Hybrid {
    fn draining(&self) -> bool {
        self.late.is_some() && self.stalls < 3
    }
    fn ready(&mut self, w: u32, h: u32, bps: u32) -> Result<bool> {
        use std::sync::mpsc::{TryRecvError, sync_channel};
        ensure!(
            (2..=1920).contains(&w) && (2..=1200).contains(&h) && (w | h) & 1 == 0,
            "Unsupported video size"
        );
        if let Some((started, rx)) = &self.late {
            match rx.try_recv() {
                Ok(_) => self.late = None,
                Err(TryRecvError::Empty)
                    if started.elapsed() < std::time::Duration::from_secs(5) =>
                {
                    return Ok(false);
                }
                Err(_) => anyhow::bail!("Video worker stalled"),
            }
        }
        if let Some((started, rx)) = &self.pending {
            match rx.try_recv() {
                Ok(()) => self.pending = None,
                Err(TryRecvError::Empty)
                    if started.elapsed() < std::time::Duration::from_secs(5) =>
                {
                    return Ok(false);
                }
                Err(_) => anyhow::bail!("Video initialization unavailable"),
            }
        }
        if self.size == Some((w, h)) {
            return Ok(true);
        }
        let (tx, rx) = sync_channel(1);
        self.tx
            .try_send(Command::Prime(w, h, bps, tx))
            .map_err(|_| anyhow::anyhow!("Video busy"))?;
        self.size = Some((w, h));
        self.pending = Some((std::time::Instant::now(), rx));
        Ok(false)
    }
    fn encode(&mut self, f: &Frame, bps: u32, key: bool) -> Result<Reply> {
        self.encode_shared(std::sync::Arc::new(f.clone()), bps, key)
    }
    fn encode_shared(&mut self, f: std::sync::Arc<Frame>, bps: u32, key: bool) -> Result<Reply> {
        f.validate()?;
        ensure!(
            f.width <= 1920 && f.height <= 1200 && (f.width | f.height) & 1 == 0,
            "Unsupported video size"
        );
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        self.tx
            .try_send(Command::Picture(Job(f, bps, key, tx)))
            .map_err(|_| anyhow::anyhow!("Video busy"))?;
        let began = std::time::Instant::now();
        match rx.recv_timeout(std::time::Duration::from_millis(100)) {
            Ok(reply) => {
                self.stalls = 0;
                Ok(reply)
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                self.late = Some((began, rx));
                self.stalls = self.stalls.saturating_add(1);
                anyhow::bail!("Video picture expired")
            }
            Err(e) => Err(e.into()),
        }
    }
}
pub(crate) fn hybrid_encoder() -> Option<Box<dyn boundary_session::VideoEncoder>> {
    use std::sync::atomic::Ordering::Relaxed;
    WORKERS
        .try_update(Relaxed, Relaxed, |n| (n < 4).then_some(n + 1))
        .ok()?;
    let permit = WorkerPermit;
    let (tx, rx) = std::sync::mpsc::sync_channel::<Command>(1);
    std::thread::Builder::new()
        .name("boundary-avc".into())
        .spawn(move || {
            let _permit = permit;
            for command in rx {
                let Job(f, bps, key, reply) = match command {
                    Command::Prime(w, h, bps, ready) => {
                        // SAFETY: null pixels with -1 initializes without reading
                        // a frame or dereferencing output pointers.
                        let ok = unsafe {
                            od_hybrid(
                                std::ptr::null(),
                                w,
                                h,
                                bps,
                                -1,
                                std::ptr::null_mut(),
                                std::ptr::null_mut(),
                            )
                        };
                        if ok != 1 || ready.send(()).is_err() {
                            break;
                        }
                        continue;
                    }
                    Command::Picture(job) => job,
                };
                let mut data = std::ptr::null();
                let mut size = 0;
                // SAFETY: validated, tightly packed frame is owned until the synchronous upload completes.
                let result = unsafe {
                    od_hybrid(
                        f.rgba.as_ptr(),
                        f.width,
                        f.height,
                        bps,
                        key.into(),
                        &mut data,
                        &mut size,
                    )
                };
                if result <= 0 || data.is_null() || !(1..=4 * 1024 * 1024).contains(&size) {
                    break;
                }
                // SAFETY: native vector remains live on this thread until the next call.
                let bytes = unsafe { std::slice::from_raw_parts(data, size as usize) }.to_vec();
                let idr = independent(&bytes);
                if ((key || result == 2) && !idr) || reply.send((bytes, idr)).is_err() {
                    break;
                }
            }
            // SAFETY: null input only tears down this worker's thread-local state.
            unsafe {
                od_hybrid(
                    std::ptr::null(),
                    0,
                    0,
                    0,
                    0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                );
            }
        })
        .ok()?;
    Some(Box::new(Hybrid {
        tx,
        size: None,
        pending: None,
        late: None,
        stalls: 0,
    }))
}

pub enum VideoFrame {
    /// Annex B access unit. Preserve order until a new independent picture.
    H264 { bytes: Vec<u8>, independent: bool },
    /// Invalidate any video and delta references before a software restart.
    Software(Frame),
}

#[derive(Default)]
pub(super) struct Request {
    bps: u32,
    pub(super) key: bool,
    bytes: Vec<u8>,
}

impl Request {
    pub(super) fn read(&mut self, gpu: &mut Gpu, frame: &mut Frame) -> i32 {
        (frame.width, frame.height) = gpu.dest;
        frame
            .rgba
            .resize((frame.width * frame.height * 4) as usize, 0);
        let mut data = std::ptr::null();
        let mut size = 0;
        // SAFETY: exclusive capture-thread handle, dest-sized RGBA fallback.
        // Native packet remains owned by the handle until the next call.
        let result = unsafe {
            od_avc(
                gpu.ptr,
                frame.rgba.as_mut_ptr(),
                self.bps,
                self.key.into(),
                &mut data,
                &mut size,
            )
        };
        if result == 2 || result == 3 {
            self.key |= result == 3;
            if data.is_null() || !(1..=16 * 1024 * 1024).contains(&size) {
                return -1;
            }
            // SAFETY: validated length of the returned native vector, copied
            // before the handle can be borrowed again.
            self.bytes = unsafe { std::slice::from_raw_parts(data, size as usize) }.to_vec();
            return 2;
        }
        result
    }
}

fn independent(data: &[u8]) -> bool {
    let mut sets = 0;
    for w in data.windows(4) {
        if w[..3] == [0, 0, 1] {
            match w[3] & 31 {
                7 => sets |= 1,
                8 => sets |= 2,
                5 => return sets == 3,
                1..=4 => return false,
                _ => {}
            }
        }
    }
    false
}

/// One authorized display on its owning worker thread. Call at up to 30 Hz.
/// No submitted frame may be skipped without requesting recovery.
pub struct AvcCapture {
    engine: Engine,
    id: u32,
    restart: bool,
    software: bool,
}
impl AvcCapture {
    pub fn new(display_id: u32, agreement: Option<boundary_session::AvcV1>) -> Self {
        Self {
            engine: Engine::default(),
            id: display_id,
            restart: true,
            software: agreement.is_none(),
        }
    }
    pub fn next(&mut self, bps: u32, recover: bool) -> Result<Option<VideoFrame>> {
        ensure!((100_000..=50_000_000).contains(&bps), "Invalid video rate");
        self.restart |= recover;
        let key = self.restart;
        self.engine.video = (!self.software).then(|| Request {
            bps,
            key,
            ..Default::default()
        });
        let result = self.engine.next(self.id, key);
        let request = self.engine.video.take();
        match result {
            Err(e) => {
                self.restart = true;
                Err(e)
            }
            Ok(Some(frame)) => {
                self.software = true;
                self.restart = false;
                Ok(Some(VideoFrame::Software(frame)))
            }
            Ok(None) => {
                let Some(req) = request.filter(|r| !r.bytes.is_empty()) else {
                    return Ok(None);
                };
                let independent = independent(&req.bytes);
                if req.key && !independent {
                    self.software = true;
                    self.restart = true;
                    self.engine.gpu = None;
                    return self.next(bps, true);
                }
                self.restart = false;
                Ok(Some(VideoFrame::H264 {
                    bytes: req.bytes,
                    independent,
                }))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires ORAX_CAPTURE=xcap, no pixels saved"]
    fn software_fallback() {
        assert_eq!(std::env::var("ORAX_CAPTURE").as_deref(), Ok("xcap"));
        dpi_aware();
        let m = Monitor::all().unwrap().remove(0);
        let mut c = AvcCapture::new(
            m.id().unwrap(),
            boundary_session::AvcV1::negotiate(Some(true), Some(true), true),
        );
        assert!(c.next(0, false).is_err());
        for recover in [false, true] {
            let Some(VideoFrame::Software(f)) = c.next(4_000_000, recover).unwrap() else {
                panic!("expected independent software source");
            };
            f.validate().unwrap();
            assert!(c.software);
        }
    }
    #[test]
    fn recovery_requires_parameters_before_idr() {
        assert!(!independent(&[0, 0, 1, 0x65]));
        assert!(!independent(&[0, 0, 1, 7, 0, 0, 1, 8, 0, 0, 1, 1]));
        assert!(independent(&[
            0, 0, 0, 1, 0x67, 0, 0, 1, 0x68, 0, 0, 1, 0x65
        ]));
    }
    #[test]
    fn timeout_retains_the_only_job() {
        use boundary_session::VideoEncoder;
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let mut worker = Hybrid {
            tx,
            size: Some((32, 32)),
            pending: None,
            late: None,
            stalls: 0,
        };
        let f = Frame {
            width: 32,
            height: 32,
            rgba: vec![0; 4096],
        };
        assert!(worker.encode(&f, 1000000, true).is_err());
        assert!(worker.draining());
        assert!(!worker.ready(32, 32, 1000000).unwrap());
        let Command::Picture(Job(_, _, _, reply)) = rx.try_recv().unwrap() else {
            panic!()
        };
        assert!(rx.try_recv().is_err());
        reply.send((vec![1], true)).unwrap();
        assert!(worker.ready(32, 32, 1000000).unwrap());
        assert!(!worker.draining());
    }
    #[test]
    #[ignore = "requires synthetic video fixtures and Intel or other compatible hardware"]
    fn rate_trace() -> Result<()> {
        let data = std::fs::read(std::env::var("P66_RGBA")?)?;
        let frames = data
            .chunks_exact(1280 * 720 * 4)
            .take(8)
            .map(|p| {
                std::sync::Arc::new(Frame {
                    width: 1280,
                    height: 720,
                    rgba: p.to_vec(),
                })
            })
            .collect::<Vec<_>>();
        ensure!(frames.len() == 8);
        let mut enc = hybrid_encoder().unwrap();
        let mut key = true;
        for i in 0..210 {
            let bps = match i {
                30..=89 if i % 2 == 0 => 3500000,
                30..=89 => 4500000,
                90..=149 => 2000000,
                _ => 4000000,
            };
            let begin = std::time::Instant::now();
            while !enc.ready(1280, 720, bps)? {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let t = std::time::Instant::now();
            let (size, independent) = match enc.encode_shared(frames[i % 8].clone(), bps, key) {
                Ok((bytes, idr)) => {
                    ensure!(!key || idr);
                    key = false;
                    (bytes.len(), idr)
                }
                Err(_) if enc.draining() => {
                    key = true;
                    (0, false)
                }
                Err(e) => return Err(e),
            };
            println!(
                "RATE,{i},{bps},{},{},{size},{independent}",
                t.duration_since(begin).as_micros(),
                t.elapsed().as_micros()
            );
        }
        Ok(())
    }
    #[test]
    #[ignore = "requires hardware MFT, synthetic pixels only"]
    fn prime_hardware() -> Result<()> {
        let mut encoder = hybrid_encoder().unwrap();
        for (width, height) in [(1280, 720), (1920, 1080), (1280, 720)] {
            let t = std::time::Instant::now();
            assert!(!encoder.ready(width, height, 4_000_000)?);
            let submit = t.elapsed().as_micros();
            while !encoder.ready(width, height, 4_000_000)? {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let warm = t.elapsed().as_micros();
            let f = Frame {
                width,
                height,
                rgba: [24, 66, 128, 255].repeat((width * height) as usize),
            };
            let t = std::time::Instant::now();
            let (bytes, key) = encoder.encode_shared(std::sync::Arc::new(f), 4_000_000, true)?;
            assert!(key && independent(&bytes));
            println!(
                "PRIME,{width},{submit},{warm},{},{}",
                t.elapsed().as_micros(),
                bytes.len()
            );
        }
        Ok(())
    }
    #[test]
    #[ignore = "live authorized desktop, counts only"]
    fn live_video() {
        dpi_aware();
        let m = Monitor::all().unwrap().remove(0);
        let mut c = AvcCapture::new(
            m.id().unwrap(),
            boundary_session::AvcV1::negotiate(Some(true), Some(true), true),
        );
        let mut count = 0;
        for _ in 0..100 {
            match c
                .next(if count < 8 { 4_000_000 } else { 2_000_000 }, count == 12)
                .unwrap()
            {
                Some(VideoFrame::H264 { bytes, independent }) => {
                    if count == 0 || count == 12 {
                        assert!(independent);
                    }
                    println!("LIVE,{count},{},{independent}", bytes.len());
                    count += 1;
                    if count == 20 {
                        break;
                    }
                }
                Some(VideoFrame::Software(f)) => {
                    f.validate().unwrap();
                    panic!("software fallback")
                }
                None => {}
            }
        }
        assert_eq!(count, 20);
    }
}
