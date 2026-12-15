//! Delta v1. The outer pipeline serial identifies the result. Base zero always
//! means an ordinary standalone JPEG/PNG. All move sources use the old image.
use super::*;
use crate::Damage;
#[path = "encoding.rs"]
mod encoding;
use encoding::Content;
pub(super) use encoding::Encoder;

pub(super) struct Raw {
    pub streak: u8,
    pub timing: crate::perf::Capture,
    pub encoder: Arc<std::sync::Mutex<Encoder>>,
    pub frame: Arc<Frame>,
    pub profile: ScreenProfile,
    pub seq: u64,
    /// Remains different until a post-request frame has reached the sender,
    /// even if a newer capture replaces the first in the watch channel.
    pub refresh_epoch: u64,
    pub damage: Option<Damage>,
    pub demand: Arc<AtomicU64>,
}
pub(super) fn normalize(mut f: Frame, p: ScreenProfile) -> Result<Frame> {
    f.validate()?;
    if let Some((w, h)) = p.bounds
        && (f.width > w || f.height > h)
    {
        let pixels = image::RgbaImage::from_raw(f.width, f.height, f.rgba).unwrap();
        let scaled = image::DynamicImage::ImageRgba8(pixels)
            .resize(w, h, image::imageops::FilterType::Triangle)
            .into_rgba8();
        f = Frame {
            width: scaled.width(),
            height: scaled.height(),
            rgba: scaled.into_raw(),
        };
    }
    if p.grayscale {
        for pixel in f.rgba.chunks_exact_mut(4) {
            let y =
                image::Pixel::to_luma(&image::Rgba([pixel[0], pixel[1], pixel[2], pixel[3]])).0[0];
            pixel[..3].fill(y);
        }
    }
    Ok(f)
}
// A slower clock or lower JPEG target does not invalidate an existing picture.
// Repaint on quality recovery, format changes or an actual resize. Damage hints
// still require an identical capture profile and adjacent generations.
fn reusable(old: ScreenProfile, next: ScreenProfile) -> bool {
    old.grayscale == next.grayscale
        && old.video_allowed == next.video_allowed
        && old.jpeg_quality >= next.jpeg_quality
        && (old.bounds == next.bounds || (old.bounds.is_none() && next.bounds.is_some()))
}
// A partial desktop cannot unlock input. Avoid a series of lossless strips
// on a slow path when the viewer needs one complete independent picture.
fn allow_strips(path: &Connectivity) -> bool {
    !path.screen_slow
        && path.network.pressure == 0
        && path.rtt.is_none_or(|rtt| rtt < Duration::from_millis(150))
        && (path.route != Some(Route::Relay) || path.rtt.is_some())
}

#[test]
fn strips_follow_live_path_conditions() {
    let mut path = Connectivity::default();
    assert!(allow_strips(&path));
    path.route = Some(Route::Relay);
    assert!(!allow_strips(&path));
    path.rtt = Some(Duration::from_millis(149));
    assert!(allow_strips(&path));
    path.network.pressure = 1;
    assert!(!allow_strips(&path));
    path.network.pressure = 0;
    path.rtt = Some(Duration::from_millis(150));
    assert!(!allow_strips(&path));
    path.rtt = Some(Duration::from_millis(25));
    path.screen_slow = true;
    assert!(!allow_strips(&path));
    path.screen_slow = false;
    assert!(allow_strips(&path));
}

impl streaming::Source for Raw {
    fn capture_timing(&self) -> crate::perf::Capture {
        self.timing
    }
    fn images_only(&self) -> bool {
        self.encoder
            .try_lock()
            .is_ok_and(|e| e.hybrid.codec.is_none())
    }
    fn report(&self, age: Duration, failed: bool) {
        if let Ok(mut enc) = self.encoder.try_lock() {
            enc.hybrid.feedback(age, failed);
        }
    }
    async fn prepare(
        self: Arc<Self>,
        prior: Option<Arc<Self>>,
        path: Connectivity,
        focus: Option<u64>,
    ) -> Result<Option<(Arc<Vec<u8>>, bool)>> {
        tokio::task::spawn_blocking(move || {
            let prior = prior.filter(|p| p.refresh_epoch == self.refresh_epoch);
            let previous = prior.as_ref().filter(|p| {
                reusable(p.profile, self.profile)
                    && (p.frame.width, p.frame.height) == (self.frame.width, self.frame.height)
            });
            let hints = previous
                .filter(|p| {
                    p.profile == self.profile
                        && p.seq + 1 == self.seq
                        && self.profile.bounds.is_none()
                })
                .and(self.damage.as_ref());
            let plan = Plan::new(self.profile, &path);
            // Only the blocking worker borrows the session scratch space.
            let mut encoder = self
                .encoder
                .lock()
                .map_err(|_| anyhow!("Screen encoder stopped"))?;
            let (video, reset) = encoder.hybrid.prepare(
                &self.frame,
                prior
                    .as_ref()
                    .filter(|p| {
                        p.profile.video_allowed
                            && (p.frame.width, p.frame.height)
                                == (self.frame.width, self.frame.height)
                    })
                    .map(|p| (p.frame.as_ref(), p.seq)),
                self.seq,
                &path,
                if self.profile.video_allowed {
                    self.streak
                } else {
                    0
                },
            );
            let packet = if let Some(packet) = video {
                Some(packet)
            } else if previous.is_none()
                && !self.profile.grayscale
                && let Some(center) = focus
                && allow_strips(&path)
                && self.frame.height > 180
                && self.frame.width <= 1920
                && self.frame.height <= 1200
                && encoding::desktop(&self.frame)
                && let Ok(data) = progressive::encode(&self.frame, center)
            {
                Some((data, false))
            } else {
                encode_planned(
                    &self.frame,
                    previous.filter(|_| !reset).map(|p| p.frame.as_ref()),
                    hints,
                    self.profile,
                    TILE,
                    plan,
                    &mut encoder,
                )?
            };
            Ok(packet.map(|(bytes, delta)| {
                self.demand.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                (Arc::new(bytes), delta)
            }))
        })
        .await?
    }
}
const TILE: u32 = 32;
const LIMIT: usize = 256;
type Rect = [u32; 4];
fn valid([x, y, w, h]: Rect, f: &Frame) -> bool {
    w > 0 && h > 0 && x <= f.width && y <= f.height && w <= f.width - x && h <= f.height - y
}
fn row(f: &Frame, x: u32, y: u32, w: u32) -> std::ops::Range<usize> {
    let start = ((y * f.width + x) * 4) as usize;
    start..start + (4 * w) as usize
}
fn blit(dst: &mut Frame, src: &Frame, [sx, sy, x, y, w, h]: [u32; 6]) -> Result<()> {
    ensure!(
        valid([sx, sy, w, h], src) && valid([x, y, w, h], dst),
        "Bad move"
    );
    for i in 0..h {
        let r = row(dst, x, y + i, w);
        dst.rgba[r].copy_from_slice(&src.rgba[row(src, sx, sy + i, w)]);
    }
    Ok(())
}
fn tiles(f: &Frame, base: &Frame, hints: Option<&Damage>, t: u32) -> Vec<Rect> {
    let mut out: Vec<Rect> = Vec::new();
    for y in (0..f.height).step_by(t as usize) {
        let h = t.min(f.height - y);
        let mut span = None;
        for x in (0..f.width).step_by(t as usize) {
            let w = t.min(f.width - x);
            let touched = hints.is_none_or(|d| {
                d.dirty
                    .iter()
                    .any(|&[a, b, c, e]| x < a + c && a < x + w && y < b + e && b < y + h)
                    || d.moves
                        .iter()
                        .any(|&[_, _, a, b, c, e]| x < a + c && a < x + w && y < b + e && b < y + h)
            });
            let changed = touched
                && (y..y + h).any(|i| {
                    let r = row(f, x, i, w);
                    f.rgba[r.clone()] != base.rgba[r]
                });
            if changed {
                span.get_or_insert(x);
            }
            if (!changed || x + w == f.width)
                && let Some(left) = span.take()
            {
                let width = if changed { x + w } else { x } - left;
                if let Some(prev) = out
                    .iter_mut()
                    .rev()
                    .find(|p| p[0] == left && p[2] == width && p[1] + p[3] == y)
                {
                    prev[3] += h;
                } else {
                    out.push([left, y, width, h]);
                }
            }
        }
    }
    out
}
fn put(buf: &mut Vec<u8>, a: &[u32]) {
    for &n in a {
        buf.extend((n as u16).to_be_bytes());
    }
}
// The link allowance is a comparison trigger, never a hard limit on a
// keyframe. An application-limited send rate is not a capacity estimate.
#[derive(Clone, Copy)]
struct Plan {
    compact_motion: bool,
    allowance: usize,
    deadline: Instant,
}
impl Plan {
    fn new(p: ScreenProfile, path: &Connectivity) -> Self {
        let n = path.network;
        let rate = n
            .estimate_bps
            .or(n.service_bps.filter(|_| n.pressure > 0))
            .or_else(|| (n.pressure > 0 && n.send_bps > 0).then_some(n.send_bps));
        let allowance = rate.map_or(usize::MAX, |bps| {
            (bps.saturating_mul(p.interval_ms) / 8000).clamp(16384, 4194304) as usize
        });
        Self {
            // A fragmented motion update can span several congestion windows.
            // Keep the faster PNG path for low-latency or unknown paths.
            compact_motion: (1..=65536).contains(&n.cwnd)
                && path.rtt.is_some_and(|rtt| rtt >= Duration::from_millis(20)),
            allowance,
            deadline: Instant::now() + Duration::from_millis(p.interval_ms / 3),
        }
    }
    fn compare(self, bytes: usize, pixels: usize) -> bool {
        bytes > self.allowance || bytes > pixels / 12 || Instant::now() >= self.deadline
    }
}

// Without reliable DXGI moves, find a dominant scroll offset using unique
// scan lines. This is only a prediction. Tiles recheck every destination byte.
fn scroll(f: &Frame, old: &Frame) -> Option<Damage> {
    let mut rows = std::collections::HashMap::new();
    let strip = |y| row(f, 0, y, f.width - f.width / 16);
    for y in 0..f.height {
        rows.entry(&old.rgba[strip(y)])
            .and_modify(|v| *v = None)
            .or_insert(Some(y));
    }
    let mut votes = std::collections::HashMap::new();
    for y in 0..f.height {
        if let Some(&Some(s)) = rows.get(&f.rgba[strip(y)])
            && s != y
        {
            *votes.entry(s as i32 - y as i32).or_insert(0u32) += 1;
        }
    }
    let (offset, count) = votes.into_iter().max_by_key(|&(offset, n)| (n, offset))?;
    if count < 8 {
        return None;
    }
    let h = f.height - offset.unsigned_abs();
    Some(Damage {
        moves: vec![[
            0,
            offset.max(0) as u32,
            0,
            (-offset).max(0) as u32,
            f.width,
            h,
        ]],
        dirty: vec![[0, 0, f.width, f.height]],
    })
}
#[cfg(test)]
pub(super) fn encode(
    f: &Frame,
    previous: Option<&Frame>,
    hints: Option<&Damage>,
    p: ScreenProfile,
    t: u32,
) -> Result<Option<(Vec<u8>, bool)>> {
    encode_planned(
        f,
        previous,
        hints,
        p,
        t,
        Plan::new(p, &Connectivity::default()),
        &mut Encoder::default(),
    )
}
fn encode_planned(
    f: &Frame,
    previous: Option<&Frame>,
    hints: Option<&Damage>,
    p: ScreenProfile,
    t: u32,
    plan: Plan,
    encoder: &mut Encoder,
) -> Result<Option<(Vec<u8>, bool)>> {
    f.validate()?;
    encoder.begin(p);
    let full = |encoder: &mut Encoder| {
        Ok(Some((
            encoder.compress(
                f,
                p,
                plan,
                if previous.is_some() {
                    Content::Replacement
                } else {
                    Content::Initial
                },
            )?,
            false,
        )))
    };
    let Some(base) = previous.filter(|b| b.width == f.width && b.height == f.height) else {
        return full(encoder);
    };
    let moves = hints.map_or(&[][..], |d| d.moves.as_slice());
    if moves.len() > LIMIT
        || hints.is_some_and(|d| d.dirty.len() > LIMIT || d.dirty.iter().any(|&r| !valid(r, f)))
    {
        return encode_planned(f, previous, None, p, t, plan, encoder);
    }
    let mut shifted = None;
    let mut area = 0u64;
    for &m in moves {
        area += m[4] as u64 * m[5] as u64;
        if area > f.width as u64 * f.height as u64
            || blit(shifted.get_or_insert_with(|| base.clone()), base, m).is_err()
        {
            return encode_planned(f, previous, None, p, t, plan, encoder);
        }
    }
    let regions = tiles(f, shifted.as_ref().unwrap_or(base), hints, t);
    if regions.is_empty() && moves.is_empty() {
        return Ok(None);
    }
    let coverage = regions.iter().map(|r| r[2] * r[3]).sum::<u32>();
    if regions.len() > LIMIT || coverage * 4 >= f.width * f.height * 3 {
        if moves.is_empty()
            && let Some(prediction) = scroll(f, base)
        {
            return encode_planned(f, previous, Some(&prediction), p, t, plan, encoder);
        }
        return full(encoder);
    }
    let pixels = (f.width * f.height) as usize;
    let header = 8 + 12 * (moves.len() + regions.len());
    let dense = coverage as usize > pixels / 3 || regions.len() > 32;
    // Minimize dispatch and extraction on fragmented, high-coverage updates.
    let estimate = header + coverage as usize / 12;
    if dense && regions.len() > 64 && plan.compare(estimate, pixels) {
        return full(encoder);
    }
    // Small region dimensions alone are not a document signal. Never
    // propagate this hint through move rectangles or document scrolls.
    let motion = moves.is_empty()
        && regions.len() >= 4
        && coverage as usize >= pixels / 16
        && hybrid::motion(f, base);
    let mut packet = Vec::with_capacity(header);
    put(
        &mut packet,
        &[f.width, f.height, moves.len() as u32, regions.len() as u32],
    );
    for m in moves {
        put(&mut packet, m);
    }
    // No speculative frame. Both stripes borrow one immutable source and
    // finish before the sender can commit this serial. At most one helper
    // across all sessions, no waiting for a busy permit.
    static EXTRA: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let permit = (motion
        && (131072..=524288).contains(&coverage)
        && Instant::now() < plan.deadline
        && std::thread::available_parallelism().is_ok_and(|n| n.get() >= 4))
    .then(|| EXTRA.try_lock().ok())
    .flatten();
    let content = if motion {
        Content::MotionRegion
    } else {
        Content::Region
    };
    if let Some(_guard) = permit {
        let mut sum = 0;
        let split = regions
            .iter()
            .position(|r| {
                sum += r[2] * r[3];
                sum >= coverage / 2
            })
            .unwrap_or(0)
            + 1;
        let (left, right) = regions.split_at(split);
        std::thread::scope(|scope| -> Result<()> {
            let task = std::thread::Builder::new().spawn_scoped(scope, || {
                let mut suffix = Vec::new();
                patches(
                    &mut suffix,
                    right,
                    f,
                    p,
                    plan,
                    content,
                    &mut Encoder::default(),
                )?;
                Ok::<_, anyhow::Error>(suffix)
            });
            match task {
                Ok(handle) => {
                    let prefix = patches(&mut packet, left, f, p, plan, content, encoder);
                    let suffix = handle
                        .join()
                        .map_err(|_| anyhow::anyhow!("Patch worker failed"))??;
                    prefix?;
                    packet.extend(suffix);
                    Ok(())
                }
                Err(_) => patches(&mut packet, &regions, f, p, plan, content, encoder),
            }
        })?;
    } else {
        patches(&mut packet, &regions, f, p, plan, content, encoder)?;
    }
    if packet.len() > wire::MAX_FRAME {
        return full(encoder);
    }
    if (!motion || packet.len() > pixels / 12)
        && (dense || packet.len() > plan.allowance || packet.len() > pixels / 12)
        && plan.compare(packet.len(), pixels)
        && let Some(independent) = encoder.try_full(f, p, plan, packet.len())
    {
        return Ok(Some((independent, false)));
    }
    Ok(Some((packet, true)))
}

fn patches(
    packet: &mut Vec<u8>,
    regions: &[Rect],
    f: &Frame,
    p: ScreenProfile,
    plan: Plan,
    content: Content,
    encoder: &mut Encoder,
) -> Result<()> {
    for &rect @ [x, y, w, h] in regions {
        let mut region = Frame {
            width: w,
            height: h,
            rgba: encoder.take_region((w * h * 4) as usize),
        };
        for i in y..y + h {
            region.rgba.extend_from_slice(&f.rgba[row(f, x, i, w)]);
        }
        let bytes = encoder.compress(&region, p, plan, content)?;
        encoder.recycle_region(region.rgba);
        put(packet, &rect);
        packet.extend((bytes.len() as u32).to_be_bytes());
        packet.extend(bytes);
        if packet.len() > wire::MAX_FRAME {
            break;
        }
    }
    Ok(())
}

fn take<'a>(data: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    let (head, tail) = data.split_at_checked(n).context("Truncated region")?;
    *data = tail;
    Ok(head)
}
fn fields<const N: usize>(data: &mut &[u8]) -> Result<[u32; N]> {
    let mut result = [0; N];
    for v in &mut result {
        *v = u16::from_be_bytes(take(data, 2)?.try_into()?) as u32;
    }
    Ok(result)
}
#[cfg(test)]
pub(super) fn decode(packet: &[u8], prior: Option<(u64, Arc<Frame>)>) -> Result<Frame> {
    decode_reusing(packet, prior, None)
}
pub(super) fn decode_reusing(
    packet: &[u8],
    prior: Option<(u64, Arc<Frame>)>,
    retired: Option<Arc<Frame>>,
) -> Result<Frame> {
    ensure!(
        (streaming::HEADER..=streaming::MAX_PACKET).contains(&packet.len()),
        "Bad packet size"
    );
    let serial = u64::from_be_bytes(packet[..8].try_into()?);
    let base = u64::from_be_bytes(packet[8..16].try_into()?);
    let mut data = &packet[16..];
    if base == 0 {
        return Frame::decode(data);
    }
    let (id, old) = prior.context("Missing reference")?;
    ensure!(
        id == base && base.checked_add(1) == Some(serial),
        "Wrong reference"
    );
    let [width, height, moves, dirty] = fields(&mut data)?;
    ensure!(
        width == old.width
            && height == old.height
            && moves <= LIMIT as u32
            && dirty <= LIMIT as u32
            && moves + dirty > 0,
        "Bad delta geometry"
    );
    // Copy the immutable base once. Recycle only an exclusively owned canvas.
    let mut result = match retired.and_then(Arc::into_inner) {
        Some(mut spare) if (spare.width, spare.height) == (width, height) => {
            spare.rgba.clone_from(&old.rgba);
            spare
        }
        _ => (*old).clone(),
    };
    let mut budget = width * height;
    for _ in 0..moves {
        let m: [u32; 6] = fields(&mut data)?;
        budget = budget.checked_sub(m[4] * m[5]).context("Move budget")?;
        blit(&mut result, &old, m)?;
    }
    let mut budget = width * height;
    for _ in 0..dirty {
        let r @ [x, y, w, h] = fields(&mut data)?;
        ensure!(valid(r, &result), "Region bounds");
        budget = budget.checked_sub(w * h).context("Region budget")?;
        let n = u32::from_be_bytes(take(&mut data, 4)?.try_into()?) as usize;
        let patch = Frame::decode_sized(take(&mut data, n)?, Some((w, h)))?;
        blit(&mut result, &patch, [0, 0, x, y, w, h])?;
    }
    ensure!(data.is_empty(), "Trailing delta data");
    Ok(result)
}
#[cfg(test)]
pub(super) fn fixtures(root: &std::path::Path, scene: &str) -> Result<Vec<Frame>> {
    let mut frames = Vec::new();
    for i in 0..8 {
        let path = match scene {
            "erp" => "1280-2.png".to_string(),
            "sheet" => "1280-3.png".to_string(),
            "static" => "1280-1.png".to_string(),
            _ => format!("{scene}/1280-{i}.png"),
        };
        let mut f = Frame::decode(&std::fs::read(root.join(path))?)?;
        if scene == "erp" || scene == "sheet" {
            for y in 160..180 {
                let r = row(&f, 80 + i * 80, y, 78);
                for px in f.rgba[r].chunks_exact_mut(4) {
                    px[1] /= 2;
                }
            }
        }
        frames.push(f);
    }
    Ok(frames)
}
#[cfg(test)]
mod tests {
    use super::*;
    fn profile() -> ScreenProfile {
        ScreenProfile::for_quality(None, false)
    }
    #[tokio::test]
    async fn pressure_keeps_small_updates_but_recovery_refreshes() -> Result<()> {
        let normal = profile();
        let slow = ScreenProfile::for_quality(None, true);
        assert!(reusable(
            normal,
            ScreenProfile {
                interval_ms: 167,
                ..normal
            }
        ));
        assert!(!reusable(
            normal,
            ScreenProfile {
                grayscale: true,
                ..normal
            }
        ));
        let raw = |profile, seq: u64, width: usize| {
            let mut rgba = vec![255; width * 256 * 4];
            rgba[0] = seq as u8;
            Arc::new(Raw {
                refresh_epoch: 0,
                profile,
                seq,
                frame: Arc::new(Frame {
                    width: width as u32,
                    height: 256,
                    rgba,
                }),
                streak: 0,
                timing: Default::default(),
                damage: None,
                encoder: Default::default(),
                demand: Default::default(),
            })
        };
        use streaming::Source;
        let a = raw(normal, 1, 320);
        let mut refreshed = raw(normal, 1, 320);
        Arc::get_mut(&mut refreshed).unwrap().refresh_epoch = 1;
        let independent = refreshed
            .prepare(Some(a.clone()), Connectivity::default(), None)
            .await?;
        assert!(
            !independent
                .expect("refresh must resend identical content")
                .1
        );
        let b = raw(slow, 5, 320);
        let path = Connectivity::default();
        assert!(
            b.clone()
                .prepare(Some(a.clone()), path.clone(), None)
                .await?
                .unwrap()
                .1
        );
        assert!(
            !raw(normal, 6, 320)
                .prepare(Some(b), path.clone(), None)
                .await?
                .unwrap()
                .1
        );
        assert!(
            !raw(slow, 7, 256)
                .prepare(Some(a), path, None)
                .await?
                .unwrap()
                .1
        );
        Ok(())
    }
    fn packet(serial: u64, b: u64, data: &[u8]) -> Vec<u8> {
        [serial.to_be_bytes().as_slice(), &b.to_be_bytes(), data].concat()
    }
    #[test]
    fn noisy_small_region_cannot_expand_past_jpeg() -> Result<()> {
        let mut f = Frame {
            width: 128,
            height: 128,
            rgba: vec![255; 128 * 128 * 4],
        };
        let mut random = 17u32;
        for px in f.rgba.as_chunks_mut::<4>().0 {
            random = random.wrapping_mul(1664525).wrapping_add(1013904223);
            px[..3].copy_from_slice(&random.to_be_bytes()[..3]);
        }
        assert!(f.encode()?.len() > 16384);
        let data = Encoder::default().compress(
            &f,
            profile(),
            Plan::new(profile(), &Connectivity::default()),
            Content::Region,
        )?;
        assert!(data.len() <= f.encode_jpeg()?.len());
        Ok(())
    }
    #[test]
    fn dense_replacement_compares_full_codecs_and_resets_base() -> Result<()> {
        let mut image = Frame {
            width: 512,
            height: 256,
            rgba: vec![255; 512 * 256 * 4],
        };
        let old = image.clone();
        // Flat palette but noisy placement. Compressed PNG size alone is
        // not a reliable predictor of whether JPEG is less expensive.
        let mut seed = 17u32;
        for px in image.rgba.as_chunks_mut::<4>().0 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            px[..3].fill(160 + (seed >> 26) as u8);
        }
        let (data, dep) = encode(&image, Some(&old), None, profile(), 32)?.unwrap();
        assert!(!dep);
        assert_eq!(
            data.len(),
            image.encode()?.len().min(image.encode_jpeg()?.len())
        );
        assert_eq!(decode(&packet(2, 0, &data), None)?.width, 512);
        assert!(encode(&image, Some(&image), None, profile(), 32)?.is_none());
        Ok(())
    }
    #[test]
    #[ignore = "Phase 5.5 release fixture comparison"]
    fn mixed_replacement() -> Result<()> {
        let root = std::path::PathBuf::from(std::env::var("P52_MEDIA")?);
        for w in [1280, 1920] {
            let mut frames = Vec::new();
            for i in 0..8 {
                frames.push(Frame::decode(&std::fs::read(
                    root.join(format!("{w}-{i}.png")),
                )?)?);
            }
            for i in 0..16 {
                let f = &frames[i % 8];
                let base = &frames[(i + 7) % 8];
                let begin = Instant::now();
                std::hint::black_box(base.clone());
                let copy = begin.elapsed().as_micros();
                let jpeg = f.encode_jpeg()?.len();
                let png = f.encode()?.len();
                for t in [32, 64, 128, 256] {
                    let begin = Instant::now();
                    let rs = tiles(f, base, None, t);
                    let scan = begin.elapsed().as_micros();
                    let area = rs.iter().map(|r| r[2] * r[3]).sum::<u32>();
                    let now = Instant::now();
                    let (bytes, dep) = encode(f, Some(base), None, profile(), t)?.unwrap();
                    let us = now.elapsed().as_micros();
                    println!(
                        "MIX,{w},{i},{t},{copy},{scan},{area},{},{jpeg},{png},{},{dep},{us}",
                        rs.len(),
                        bytes.len()
                    );
                }
            }
        }
        Ok(())
    }
    #[test]
    fn references_and_bounds() -> Result<()> {
        let old = Arc::new(Frame {
            width: 257,
            height: 141,
            rgba: vec![255; 257 * 141 * 4],
        });
        let mut f = (*old).clone();
        for x in 0..128 {
            let r = row(&f, x, 0, 1);
            f.rgba[r.start] = x as u8;
        }
        let old = Arc::new(f.clone());
        let moves = vec![[0, 0, 64, 0, 64, 16], [64, 0, 0, 0, 64, 16]];
        for m in &moves {
            blit(&mut f, &old, *m)?;
        }
        f.rgba[0] = 233;
        f.rgba[257 * 141 * 4 - 4] = 77;
        let hints = Damage {
            moves,
            dirty: vec![[0, 0, 1, 1], [256, 140, 1, 1]],
        };
        let (bytes, dep) = encode(&f, Some(&old), Some(&hints), profile(), 32)?.unwrap();
        assert!(dep);
        let pkt = packet(4, 3, &bytes);
        let prior = || Some((3, old.clone()));
        assert_eq!(decode(&pkt, prior())?.rgba, f.rgba);
        let spare = Arc::new((*old).clone());
        let ptr = spare.rgba.as_ptr();
        let recycled = decode_reusing(&pkt, prior(), Some(spare))?;
        assert_eq!(ptr, recycled.rgba.as_ptr());
        assert_eq!(recycled.rgba, f.rgba);
        let busy = Arc::new((*old).clone());
        let independent = decode_reusing(&pkt, prior(), Some(busy.clone()))?;
        assert_ne!(busy.rgba.as_ptr(), independent.rgba.as_ptr());
        assert_eq!(busy.rgba, old.rgba);
        assert!(decode(&pkt, None).is_err());
        assert!(decode(&pkt, Some((2, old.clone()))).is_err());
        for i in 0..pkt.len() {
            assert!(decode(&pkt[..i], prior()).is_err());
        }
        let mut bad = pkt.clone();
        bad[24] = 255;
        assert!(decode(&bad, prior()).is_err());
        let mut bad = pkt.clone();
        bad.push(1);
        assert!(decode(&bad, prior()).is_err());
        assert!(encode(&f, Some(&f), None, profile(), 32)?.is_none());
        let key = encode(&f, None, None, profile(), 32)?.unwrap();
        assert!(!key.1);
        assert_eq!(decode(&packet(5, 0, &key.0), None)?.rgba, f.rgba);
        let mut small = f.clone();
        small.height -= 1;
        small.rgba.truncate(257 * 140 * 4);
        assert!(!encode(&small, Some(&f), None, profile(), 32)?.unwrap().1);
        Ok(())
    }
    #[test]
    #[ignore = "uses the Phase 4.3 fixture directory"]
    fn benchmark() -> Result<()> {
        let root = std::path::PathBuf::from(std::env::var("P52_MEDIA")?);
        for scene in [
            "typing",
            "scroll",
            "move",
            "video1280",
            "erp",
            "sheet",
            "static",
        ] {
            let frames = fixtures(&root, scene)?;
            for t in [0, 32, 64, 128, 256] {
                let mut prior = None;
                let mut id = 0;
                for (i, f) in frames.iter().enumerate() {
                    let start = Instant::now();
                    let packet_data = if t == 0 {
                        if i > 0 && frames[i - 1].rgba == f.rgba {
                            None
                        } else {
                            Some((f.encode_jpeg()?, false))
                        }
                    } else {
                        encode(f, i.checked_sub(1).map(|j| &frames[j]), None, profile(), t)?
                    };
                    let enc = start.elapsed().as_micros();
                    let Some((data, dep)) = packet_data else {
                        println!("BENCH,{scene},{t},{i},0,{enc},0,0,0");
                        continue;
                    };
                    let pkt = packet(id + 1, if dep { id } else { 0 }, &data);
                    let now = Instant::now();
                    let out = decode(&pkt, prior)?;
                    let dec = now.elapsed().as_micros();
                    id += 1;
                    let error: u64 = out
                        .rgba
                        .iter()
                        .zip(&f.rgba)
                        .map(|(&a, &b)| (a as i32 - b as i32).pow(2) as u64)
                        .sum();
                    if t == TILE
                        && matches!(scene, "typing" | "erp" | "sheet" | "scroll" | "static")
                    {
                        assert_eq!(error, 0, "lossy text in {scene} frame {i}");
                    }
                    println!(
                        "BENCH,{scene},{t},{i},{},{enc},{dec},{error},{}",
                        pkt.len(),
                        dep as u8
                    );
                    prior = Some((id, Arc::new(out)));
                }
            }
        }
        Ok(())
    }
}
