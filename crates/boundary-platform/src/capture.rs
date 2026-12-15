use super::*;
use boundary_session::Damage;
#[cfg(all(target_env = "msvc", feature = "experimental-avc"))]
#[path = "avc.rs"]
pub mod avc;
use fast_image_resize::{
    FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer,
    images::{Image, ImageRef},
};
use std::{
    sync::mpsc::{self, Receiver, SyncSender, TryRecvError},
    time::{Duration, Instant},
};

pub(super) struct Worker {
    request: SyncSender<bool>,
    result: Receiver<(Result<Option<Frame>>, Option<Damage>)>,
    pub(super) damage: Option<Damage>,
    pending: bool,
}
impl Worker {
    pub fn new(id: u32) -> Result<Self> {
        let (request, rx) = mpsc::sync_channel(1);
        let (tx, result) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("boundary-capture".into())
            .spawn(move || {
                let mut engine = Engine::default();
                while let Ok(refresh) = rx.recv() {
                    let frame = engine.next(id, refresh);
                    if tx.send((frame, engine.damage.take())).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            request,
            result,
            pending: false,
            damage: None,
        })
    }
    pub fn poll(&mut self, blocking: bool, refresh: bool) -> Result<Option<Frame>> {
        if !self.pending {
            self.request
                .try_send(refresh)
                .context("Capture request failed")?;
            self.pending = true;
        }
        let (value, damage) = if blocking {
            self.result.recv().context("Capture worker stopped")?
        } else {
            match self.result.try_recv() {
                Ok(value) => value,
                Err(TryRecvError::Empty) => return Ok(None),
                Err(_) => anyhow::bail!("Capture worker stopped"),
            }
        };
        self.pending = false;
        self.damage = damage;
        value
    }
}

fn bounds(w: u32, h: u32) -> (u32, u32) {
    let ratio = (1920.0 / w as f64).min(1200.0 / h as f64).min(1.0);
    let fit = |n| ((n as f64 * ratio).round() as u32).max(1);
    (fit(w), fit(h))
}

fn scale(resizer: &mut Resizer, pixels: image::RgbaImage) -> Result<Frame> {
    let (w, h) = pixels.dimensions();
    let (width, height) = bounds(w, h);
    let rgba = if (w, h) == (width, height) {
        pixels.into_raw()
    } else {
        let src = ImageRef::new(w, h, pixels.as_raw(), PixelType::U8x4)?;
        let mut dst = Image::new(width, height, PixelType::U8x4);
        let options = ResizeOptions::new()
            .resize_alg(ResizeAlg::Convolution(FilterType::Bilinear))
            .use_alpha(false);
        resizer.resize(&src, &mut dst, Some(&options))?;
        dst.into_vec()
    };
    Ok(Frame {
        width,
        height,
        rgba,
    })
}

#[cfg(target_env = "msvc")]
unsafe extern "C" {
    fn od_damage(ptr: *mut std::ffi::c_void, out: *mut i32, capacity: u32) -> i32;
    fn od_create(id: u32, w: u32, h: u32, x: u32, y: u32, wgc: i32) -> *mut std::ffi::c_void;
    fn od_capture_error() -> u32;
    fn od_destroy(ptr: *mut std::ffi::c_void);
    fn od_next(ptr: *mut std::ffi::c_void, bytes: *mut u8, times: *mut u64, draw: *mut u64) -> i32;
}

// Device and COM apartment live exclusively on the creating thread.
struct Gpu {
    trace: boundary_session::perf::Stamp,
    ptr: *mut std::ffi::c_void,
    size: (u32, u32),
    dest: (u32, u32),
}
impl Drop for Gpu {
    fn drop(&mut self) {
        #[cfg(target_env = "msvc")]
        // SAFETY: one unique owner, only constructed for non-null returns.
        unsafe {
            od_destroy(self.ptr)
        }
    }
}
impl Gpu {
    fn open(id: u32, size: (u32, u32), wgc: bool) -> Option<Self> {
        let dest = bounds(size.0, size.1);
        #[cfg(target_env = "msvc")]
        let ptr = unsafe { od_create(id, size.0, size.1, dest.0, dest.1, wgc.into()) };
        #[cfg(not(target_env = "msvc"))]
        let ptr = std::ptr::null_mut::<std::ffi::c_void>();
        let trace = boundary_session::perf::Stamp::local();
        #[cfg(target_env = "msvc")]
        if ptr.is_null() && trace.session != 0 {
            // SAFETY: read only the current worker's numeric status.
            trace.record(
                boundary_session::perf::Stage::GpuError,
                0,
                unsafe { od_capture_error() } as usize,
            );
        }
        (!ptr.is_null()).then(|| Self {
            trace,
            ptr,
            size,
            dest,
        })
    }
    fn read(&mut self, frame: &mut Frame, times: &mut [u64; 5], draw: Option<&mut u64>) -> i32 {
        (frame.width, frame.height) = self.dest;
        frame
            .rgba
            .resize((frame.width * frame.height * 4) as usize, 0);
        #[cfg(target_env = "msvc")]
        // SAFETY: destination has exactly x*y*4 writable bytes and five timings.
        unsafe {
            let result = od_next(
                self.ptr,
                frame.rgba.as_mut_ptr(),
                times.as_mut_ptr(),
                draw.map_or(std::ptr::null_mut(), |v| v),
            );
            if self.trace.session != 0 {
                use boundary_session::perf::Stage;
                self.trace.serial += 1;
                if result < 0 {
                    self.trace
                        .record(Stage::GpuError, 0, od_capture_error() as usize);
                }
                if result == 1 {
                    for (stage, value) in [
                        Stage::GpuWait,
                        Stage::GpuCopy,
                        Stage::GpuSubmit,
                        Stage::Readback,
                        Stage::CpuCopy,
                    ]
                    .into_iter()
                    .zip(*times)
                    {
                        self.trace.record(stage, value, 0);
                    }
                }
            }
            result
        }
        #[cfg(not(target_env = "msvc"))]
        {
            -1
        }
    }
}

// Project conservatively. A filter footprint can touch adjacent output pixels.
// Recheck the entire moved destination against the predicted (translated) base.
fn project(records: &[[i32; 6]], (w, h): (u32, u32), (dw, dh): (u32, u32)) -> Option<Damage> {
    let mut d = Damage::default();
    for &[sx, sy, l, t, r, b] in records {
        if l < 0 || t < 0 || r <= l || b <= t || r as u32 > w || b as u32 > h {
            return None;
        }
        let x = l as u32 * dw / w;
        let y = t as u32 * dh / h;
        let end_x = (r as u32 * dw).div_ceil(w);
        let end_y = (b as u32 * dh).div_ceil(h);
        if (sx, sy) != (-1, -1) {
            if sx < 0 || sy < 0 || sx as u32 > w - (r - l) as u32 || sy as u32 > h - (b - t) as u32
            {
                return None;
            }
            let a = sx as u32 * dw / w;
            let c = sy as u32 * dh / h;
            d.moves
                .push([a, c, x, y, (end_x - x).min(dw - a), (end_y - y).min(dh - c)]);
        }
        let left = x.saturating_sub(2);
        let top = y.saturating_sub(2);
        d.dirty.push([
            left,
            top,
            (end_x + 2).min(dw) - left,
            (end_y + 2).min(dh) - top,
        ]);
    }
    Some(d)
}
#[test]
fn projected_moves_and_edges() {
    let d = project(
        &[[0, 0, 120, 120, 240, 240], [-1, -1, 2159, 1439, 2160, 1440]],
        (2160, 1440),
        (1800, 1200),
    )
    .unwrap();
    assert_eq!(d.moves, [[0, 0, 100, 100, 100, 100]]);
    assert_eq!(d.dirty[1], [1797, 1197, 3, 3]);
    assert!(project(&[[-1, -1, 0, 0, 99, 1]], (10, 10), (10, 10)).is_none());
}
#[derive(Default)]
struct Engine {
    #[cfg(all(target_env = "msvc", feature = "experimental-avc"))]
    video: Option<avc::Request>,
    damage: Option<Damage>,
    gpu_reference: bool,
    gpu: Option<Gpu>,
    retry: Option<Instant>,
    resizer: Resizer,
    idle_buffer: Vec<u8>,
}
impl Engine {
    fn next(&mut self, id: u32, refresh: bool) -> Result<Option<Frame>> {
        on_input_desktop();
        let monitor = Monitor::all()?
            .into_iter()
            .find(|m| m.id().ok() == Some(id))
            .context("Selected display disconnected")?;
        let size = (monitor.width()?, monitor.height()?);
        ensure!(size.0 > 0 && size.1 > 0, "Empty display");
        let mode = std::env::var("ORAX_CAPTURE").unwrap_or_default();
        if self.gpu.as_ref().is_some_and(|g| g.size != size) {
            self.gpu = None;
        }
        #[cfg(all(target_env = "msvc", feature = "experimental-avc"))]
        if self.gpu.is_none()
            && let Some(video) = self.video.as_mut()
        {
            video.key = true;
        }
        if self.gpu.is_none()
            && !system::follows_input()
            && mode != "xcap"
            && self.retry.is_none_or(|t| Instant::now() >= t)
        {
            self.gpu_reference = false;
            self.gpu = Gpu::open(id, size, mode == "wgc");
            self.retry = Some(Instant::now() + Duration::from_secs(5));
        }
        let require_wgc = mode == "wgc" && !system::follows_input();
        ensure!(
            !require_wgc || self.gpu.is_some(),
            "WGC unavailable or permission denied"
        );
        if let Some(gpu) = self.gpu.as_mut() {
            let mut frame = Frame {
                width: 0,
                height: 0,
                rgba: std::mem::take(&mut self.idle_buffer),
            };

            #[cfg(all(target_env = "msvc", feature = "experimental-avc"))]
            let status = match self.video.as_mut() {
                Some(req) => req.read(gpu, &mut frame),
                None => gpu.read(&mut frame, &mut [0; 5], None),
            };
            #[cfg(not(all(target_env = "msvc", feature = "experimental-avc")))]
            let status = gpu.read(&mut frame, &mut [0; 5], None);
            match status {
                #[cfg(all(target_env = "msvc", feature = "experimental-avc"))]
                2 => {
                    self.gpu_reference = false;
                    self.idle_buffer = frame.rgba;
                    return Ok(None);
                }
                1 => {
                    #[cfg(target_env = "msvc")]
                    if self.gpu_reference {
                        let mut rects = [[0i32; 6]; 258];
                        // SAFETY: native code writes at most capacity records of six i32s.
                        let n = unsafe {
                            od_damage(gpu.ptr, rects.as_mut_ptr().cast(), rects.len() as u32)
                        };
                        if n > 0 {
                            self.damage = project(&rects[..n as usize], size, gpu.dest);
                        }
                    }
                    self.gpu_reference = true;
                    return Ok(Some(frame));
                }
                // A healthy idle desktop should not trigger GDI or another encode.
                0 if !refresh => {
                    self.idle_buffer = frame.rgba;
                    return Ok(None);
                }
                0 if require_wgc => anyhow::bail!("WGC frame unavailable"),
                0 => (),
                _ => {
                    self.gpu = None;
                    self.retry = Some(Instant::now() + Duration::from_secs(2));
                    ensure!(!require_wgc, "WGC access lost");
                }
            }
        }
        self.gpu_reference = false;
        scale(
            &mut self.resizer,
            monitor.capture_image().context("Screen capture failed")?,
        )
        .map(Some)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fits() {
        for (w, h, x, y) in [
            (1280, 720, 1280, 720),
            (1920, 1080, 1920, 1080),
            (2560, 1440, 1920, 1080),
            (3840, 2160, 1920, 1080),
            (2160, 1440, 1800, 1200),
            (1080, 1920, 675, 1200),
        ] {
            assert_eq!(bounds(w, h), (x, y));
        }
    }
}

#[test]
#[ignore = "captures live desktop pixels in memory only"]
fn live_capture() {
    dpi_aware();
    let m = Monitor::all().unwrap().remove(0);
    let size = (m.width().unwrap(), m.height().unwrap());
    let id = m.id().unwrap();
    let mode = std::env::var("P51").unwrap();
    let mut resizer = Resizer::new();
    let mut gpu = match mode.as_str() {
        "dxgi" | "wgc" => {
            Some(Gpu::open(id, size, mode == "wgc").expect("GPU backend unavailable"))
        }
        "old" | "cpu" => None,
        _ => panic!("unknown backend"),
    };
    println!("SOURCE,{mode},{},{}", size.0, size.1);
    let mut delivered = 0;
    for i in 0..36 {
        let mut times = [0u64; 5];
        let mut ns = 0;
        let start = Instant::now();
        let frame = if let Some(g) = &mut gpu {
            let mut f = Frame {
                width: 0,
                height: 0,
                rgba: vec![],
            };
            match g.read(&mut f, &mut times, Some(&mut ns)) {
                0 => {
                    println!("IDLE,{mode},{i},{}", start.elapsed().as_micros());
                    continue;
                }
                1 => f,
                _ => panic!("capture failed"),
            }
        } else {
            let pixels = m.capture_image().unwrap();
            times[1] = start.elapsed().as_micros() as u64;
            let t = Instant::now();
            let f = if mode == "old" {
                reference(pixels)
            } else {
                scale(&mut resizer, pixels).unwrap()
            };
            times[2] = t.elapsed().as_micros() as u64;
            f
        };
        let elapsed = start.elapsed().as_micros();
        assert_eq!((frame.width, frame.height), bounds(size.0, size.1));
        assert_eq!(frame.rgba.len(), (frame.width * frame.height * 4) as usize);
        println!(
            "ROW,{mode},{i},{elapsed},{},{},{},{},{},{ns}",
            times[0], times[1], times[2], times[3], times[4]
        );
        if delivered == 2 {
            let pixels = m.capture_image().unwrap();
            let base = reference(pixels.clone());
            let frame = if let Some(g) = &gpu {
                #[cfg(target_env = "msvc")]
                {
                    unsafe extern "C" {
                        fn od_compare(
                            ptr: *mut std::ffi::c_void,
                            bgra: *const u8,
                            dst: *mut u8,
                        ) -> i32;
                    }
                    assert_eq!(pixels.dimensions(), g.size);
                    let mut bgra = pixels.into_raw();
                    for p in bgra.chunks_exact_mut(4) {
                        p.swap(0, 2);
                    }
                    let mut same = frame;
                    // SAFETY: input and output match the validated device dimensions.
                    assert_eq!(
                        unsafe { od_compare(g.ptr, bgra.as_ptr(), same.rgba.as_mut_ptr()) },
                        1
                    );
                    same
                }
                #[cfg(not(target_env = "msvc"))]
                unreachable!()
            } else if mode == "cpu" {
                scale(&mut resizer, pixels).unwrap()
            } else {
                reference(pixels)
            };
            let sum: u64 = frame
                .rgba
                .chunks_exact(4)
                .zip(base.rgba.chunks_exact(4))
                .map(|(a, b)| {
                    (0..3)
                        .map(|k| (a[k] as i32 - b[k] as i32).pow(2) as u64)
                        .sum::<u64>()
                })
                .sum();
            println!(
                "PSNR,{mode},{}",
                10.0 * (65025.0 * frame.width as f64 * frame.height as f64 * 3.0 / sum as f64)
                    .log10()
            );
        }
        delivered += 1;
    }
    assert!(delivered > 0);
    fn reference(pixels: image::RgbaImage) -> Frame {
        let img = image::DynamicImage::ImageRgba8(pixels);
        let img = if img.width() > 1920 || img.height() > 1200 {
            img.resize(1920, 1200, image::imageops::FilterType::Triangle)
        } else {
            img
        };
        Frame {
            width: img.width(),
            height: img.height(),
            rgba: img.into_rgba8().into_raw(),
        }
    }
}

#[test]
#[ignore = "requires the Phase 4.3 text fixture"]
fn phase54_scale() -> Result<()> {
    let input =
        image::open(std::path::Path::new(&std::env::var("P52_MEDIA")?).join("typing/1280-7.png"))?;
    let mut resizer = Resizer::new();
    for w in [1280, 1920, 2560, 3840] {
        let h = w * 9 / 16;
        let fixture = input
            .resize_exact(w, h, image::imageops::FilterType::Nearest)
            .into_rgba8();
        for i in 0..10 {
            let mut results = Vec::new();
            for old in [i % 2 == 0, i % 2 != 0] {
                let pixels = fixture.clone();
                let t = Instant::now();
                let data = if old {
                    let img = image::DynamicImage::ImageRgba8(pixels);
                    let img = if w > 1920 || h > 1200 {
                        img.resize(1920, 1200, image::imageops::FilterType::Triangle)
                    } else {
                        img
                    };
                    img.into_rgba8().into_raw()
                } else {
                    scale(&mut resizer, pixels)?.rgba
                };
                let us = t.elapsed().as_micros();
                let (dw, dh) = bounds(w, h);
                assert_eq!(data.len(), (dw * dh * 4) as usize);
                results.push(data);
                println!("SCALE,{w},{h},{dw},{dh},{old},{i},{us}");
            }
            if i == 0 {
                let sse: u64 = results[0]
                    .iter()
                    .zip(&results[1])
                    .map(|(&a, &b)| u64::from(a.abs_diff(b)).pow(2))
                    .sum();
                println!("DIFF,{w},{sse},{}", results[0].len());
                if w <= 1920 {
                    assert_eq!(sse, 0);
                }
            }
        }
    }
    Ok(())
}

#[cfg(target_env = "msvc")]
#[test]
#[ignore = "interactive desktop, default capture mode only"]
fn phase54_reopen() -> Result<()> {
    dpi_aware();
    let monitors = Monitor::all()?;
    println!("MONITORS,{}", monitors.len());
    ensure!(
        std::env::var("ORAX_CAPTURE").unwrap_or_default().is_empty() && !system::follows_input()
    );
    for m in monitors {
        let id = m.id()?;
        let mut engine = Engine::default();
        for phase in ["auto", "fallback", "reopen"] {
            // Inject the post-loss cooldown state without changing display settings.
            if phase == "fallback" {
                engine.gpu = None;
                engine.retry = Some(Instant::now() + Duration::from_secs(2));
            } else if phase == "reopen" {
                engine.retry = None;
            }
            let t = Instant::now();
            let frame = engine.next(id, true)?.context("missing refresh")?;
            println!(
                "REOPEN,{phase},{},{},{}",
                engine.gpu.is_some(),
                engine.gpu_reference,
                t.elapsed().as_micros()
            );
            assert_eq!((frame.width, frame.height), bounds(m.width()?, m.height()?));
            if phase == "fallback" {
                assert!(!engine.gpu_reference && engine.damage.is_none());
            }
        }
    }
    Ok(())
}

#[test]
fn pending_capture_is_bounded() {
    let (request, rx) = mpsc::sync_channel(1);
    let (tx, result) = mpsc::sync_channel(1);
    let mut worker = Worker {
        request,
        result,
        pending: false,
        damage: None,
    };
    for _ in 0..100 {
        assert!(worker.poll(false, true).unwrap().is_none());
    }
    assert_eq!(rx.try_iter().count(), 1);
    tx.send((Ok(None), None)).unwrap();
    assert!(worker.poll(false, false).unwrap().is_none());
    assert!(!worker.pending);
    drop(rx);
    assert!(worker.poll(false, false).is_err());
}

#[test]
fn flat_color_survives_scale() {
    let mut r = Resizer::new();
    for (w, h) in [(1920, 1080), (2560, 1440), (3840, 2160), (1080, 1920)] {
        let color = [27, 128, 231, 255];
        let f = scale(
            &mut r,
            image::RgbaImage::from_pixel(w, h, image::Rgba(color)),
        )
        .unwrap();
        assert_eq!((f.width, f.height), bounds(w, h));
        assert!(f.rgba.chunks_exact(4).all(|p| p == color));
    }
}

#[test]
#[ignore = "uses the selected live display without saving pixels"]
fn live_worker() {
    dpi_aware();
    let monitor = Monitor::all().unwrap().remove(0);
    let mut desktop = open(monitor.id().unwrap()).unwrap();
    let start = Instant::now();
    let mut delivered = 0;
    let mut polls = 0;
    while start.elapsed() < Duration::from_secs(3) {
        if let Some(frame) = desktop.poll_capture(delivered == 0).unwrap() {
            assert_eq!(
                (frame.width, frame.height),
                bounds(monitor.width().unwrap(), monitor.height().unwrap())
            );
            delivered += 1;
        }
        polls += 1;
        std::thread::sleep(Duration::from_millis(8));
    }
    println!("WORKER,{delivered},{polls},{}", start.elapsed().as_millis());
    assert!(delivered > 0);
}

#[test]
#[ignore = "compares live screen updates in memory without recording pixels"]
fn live_damage() -> Result<()> {
    dpi_aware();
    let monitor = Monitor::all()?.remove(0);
    let mut desktop = open(monitor.id()?)?;
    let mut previous = desktop.capture()?;
    let (mut reports, mut dirty, mut moved, mut checked) = (0, 0, 0, 0u64);
    for _ in 0..60 {
        let frame = desktop.capture()?;
        if let Some(damage) = desktop.take_damage() {
            reports += 1;
            dirty += damage.dirty.len();
            moved += damage.moves.len();
            assert_eq!(
                (frame.width, frame.height),
                (previous.width, previous.height)
            );
            // Projected dirty coverage also contains all move destinations.
            let mut mask = vec![false; (frame.width * frame.height) as usize];
            for [x, y, w, h] in damage.dirty {
                for j in y..y + h {
                    let start = (j * frame.width + x) as usize;
                    mask[start..start + w as usize].fill(true);
                }
            }
            for (i, (&a, &b)) in frame
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .zip(previous.rgba.as_chunks::<4>().0)
                .enumerate()
            {
                if !mask[i] {
                    checked += 1;
                    ensure!(a == b, "uncovered pixel at {i}");
                }
            }
        }
        previous = frame;
    }
    println!("DAMAGE,{reports},{dirty},{moved},{checked}");
    ensure!(reports > 0, "no DXGI metadata observed");
    Ok(())
}
