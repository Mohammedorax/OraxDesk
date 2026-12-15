//! Session-local estimates. Only final, complete packets reach the serial window.
use super::{Frame, Plan, ScreenProfile, wire};
use anyhow::{Result, ensure};
use std::{
    io::{self, Write},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Content {
    Region,
    MotionRegion,
    Initial,
    Replacement,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Ui,
    Mixed,
    Texture,
}

#[derive(Clone, Copy)]
struct Analysis {
    kind: Kind,
    pixels: usize,
    changes: usize, // horizontal transitions per thousand samples
}

pub(super) fn desktop(frame: &Frame) -> bool {
    Analysis::read(frame, Content::Initial).kind == Kind::Ui
}
impl Analysis {
    fn read(frame: &Frame, content: Content) -> Self {
        let data = frame.rgba.as_chunks::<4>().0;
        let pixels = data.len();
        let width = frame.width as usize;
        // A bounded occupancy sketch avoids a hash allocation per rectangle.
        // Sample different columns on successive rows, including narrow regions.
        let stride = (pixels / 21_000) | 1;
        let mut palette = [0u64; 64];
        let mut changes = 0;
        let mut neutral_runs = 0;
        let mut count = 0;
        for i in (0..pixels).step_by(stride) {
            let pixel = data[i];
            let slot = (u32::from_le_bytes(pixel).wrapping_mul(0x9e3779b1) >> 20) as usize;
            palette[slot / 64] |= 1 << (slot % 64);
            if i % width != 0 {
                if data[i - 1] != pixel {
                    changes += 1;
                } else {
                    let [r, g, b, _] = pixel;
                    neutral_runs += usize::from(r.max(g).max(b) - r.min(g).min(b) < 40);
                }
                count += 1;
            }
        }
        let colors = palette.iter().map(|x| x.count_ones()).sum::<u32>();
        let changes = changes * 1000 / count.max(1);
        // Anti-aliased glyphs can have hundreds of shades within one tile.
        // Keep local edits lossless unless transitions dominate the patch.
        // Fine grids and anti-aliased fonts can exceed the palette limit.
        // Keep the initial canvas lossless too, since later patches cannot
        // correct untouched pixels from a lossy base.
        let document = neutral_runs * 4 > count && changes < 500;
        let kind = if content == Content::MotionRegion && !document && colors > 96 {
            Kind::Texture
        } else if document
            || (matches!(content, Content::Region | Content::MotionRegion)
                && pixels <= 65536
                && changes < 700)
        {
            Kind::Ui
        } else if changes >= 400 || colors > 480 || (colors > 200 && changes >= 100) {
            Kind::Texture
        } else if changes >= 40 && colors > 180 {
            Kind::Mixed
        } else {
            Kind::Ui
        };
        Self {
            kind,
            pixels,
            changes,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Cost {
    // Microseconds and encoded bytes per megapixel.
    micros: u64,
    bytes: u64,
}
impl Cost {
    fn observe(&mut self, pixels: usize, elapsed: Duration, bytes: usize) {
        let update = |old: u64, sample: u64| {
            let per_mp = sample.saturating_mul(1_000_000) / pixels as u64;
            if old == 0 {
                per_mp
            } else {
                (old * 3 + per_mp) / 4
            }
        };
        self.micros = update(self.micros, elapsed.as_micros().min(10_000_000) as u64);
        self.bytes = update(self.bytes, bytes as u64);
    }
    fn predict(self, a: Analysis, jpeg: bool) -> (Duration, usize) {
        // Blend the current edge density with local measured class costs.
        let density = if jpeg {
            30_000 + a.changes.min(300) * 1600
        } else {
            16_000 + a.changes * 3000
        };
        let per_mp = if self.bytes == 0 {
            density
        } else {
            (density + self.bytes as usize) / 2
        };
        let time = if self.micros != 0 {
            self.micros
        } else if jpeg {
            25_000
        } else {
            7_000
        };
        (
            Duration::from_micros(time * a.pixels as u64 / 1_000_000 + 100),
            (per_mp as u64 * a.pixels as u64 / 1_000_000) as usize + 128,
        )
    }
}

// Only a speculative JPEG uses this sink. PNG buffers internally, so never
// start it as a speculative second pass. Check time on buffered writes.
struct Limited<'a> {
    bytes: &'a mut Vec<u8>,
    deadline: Instant,
    limit: usize,
}
impl Write for Limited<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.bytes.len() + data.len() >= self.limit || Instant::now() >= self.deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.bytes.extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct Encoder {
    pub(in crate::session) hybrid: crate::session::hybrid::Hybrid,
    region: Vec<u8>,
    costs: [[Cost; 2]; 3],
    profile: Option<ScreenProfile>,
    tried: bool,
}

impl Encoder {
    pub(super) fn begin(&mut self, p: ScreenProfile) {
        if self.profile != Some(p) {
            self.costs = Default::default();
            self.profile = Some(p);
        }
        self.tried = false;
    }

    pub(super) fn take_region(&mut self, n: usize) -> Vec<u8> {
        let mut data = std::mem::take(&mut self.region);
        data.clear();
        data.reserve_exact(n);
        data
    }
    pub(super) fn recycle_region(&mut self, data: Vec<u8>) {
        if data.capacity() <= 4 * 1024 * 1024 {
            self.region = data;
        }
    }

    fn estimate(&self, a: Analysis, jpeg: bool) -> (Duration, usize) {
        self.costs[a.kind as usize][jpeg as usize].predict(a, jpeg)
    }
    fn choose(&self, a: Analysis, p: ScreenProfile, plan: Plan, content: Content) -> bool {
        if p.grayscale || a.kind == Kind::Texture {
            return true;
        }
        if a.kind == Kind::Ui {
            return false;
        }
        let (png_time, png_bytes) = self.estimate(a, false);
        let (jpg_time, jpg_bytes) = self.estimate(a, true);
        let tight = png_bytes > plan.allowance;
        let room = plan.deadline.saturating_duration_since(Instant::now());
        jpg_bytes < png_bytes
            && (tight
                || jpg_time < png_time
                || (content == Content::Replacement
                    && jpg_time <= room
                    && jpg_bytes * 4 < png_bytes * 3))
    }

    fn jpeg<W: Write>(f: &Frame, quality: u8, out: W) -> Result<()> {
        // Borrow RGBA as an image view instead of materializing an RGB frame.
        let view = image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(
            f.width,
            f.height,
            f.rgba.as_slice(),
        )
        .ok_or_else(|| anyhow::anyhow!("Invalid screen buffer"))?;
        image::codecs::jpeg::JpegEncoder::new_with_quality(out, quality).encode_image(&view)?;
        Ok(())
    }

    fn trial(
        &mut self,
        f: &Frame,
        a: Analysis,
        p: ScreenProfile,
        plan: Plan,
        limit: usize,
    ) -> Option<Vec<u8>> {
        let (cost, expected) = self.estimate(a, true);
        let start = Instant::now();
        if self.tried
            || p.grayscale
            || a.kind == Kind::Ui
            || expected >= limit
            || cost >= plan.deadline.saturating_duration_since(start)
        {
            return None;
        }
        self.tried = true;
        let mut bytes = Vec::with_capacity(expected.min(limit));
        let mut out = io::BufWriter::with_capacity(
            2048,
            Limited {
                bytes: &mut bytes,
                deadline: plan.deadline,
                limit,
            },
        );
        let encoded = Self::jpeg(f, p.jpeg_quality, &mut out).is_ok() && out.flush().is_ok();
        // Discard an unfinished buffer without retrying flush on drop.
        let _ = out.into_parts();
        if !encoded || Instant::now() >= plan.deadline {
            return None;
        }
        self.costs[a.kind as usize][1].observe(a.pixels, start.elapsed(), bytes.len());
        Some(bytes)
    }

    pub(super) fn try_full(
        &mut self,
        f: &Frame,
        p: ScreenProfile,
        plan: Plan,
        limit: usize,
    ) -> Option<Vec<u8>> {
        if self.tried || Instant::now() >= plan.deadline {
            return None;
        }
        self.trial(f, Analysis::read(f, Content::Replacement), p, plan, limit)
    }

    pub(super) fn compress(
        &mut self,
        f: &Frame,
        p: ScreenProfile,
        plan: Plan,
        content: Content,
    ) -> Result<Vec<u8>> {
        if p.grayscale {
            return f.encode_jpeg_with(p.jpeg_quality, true, None);
        }
        let a = Analysis::read(f, content);
        if content == Content::Region && a.pixels <= 65536 && a.kind != Kind::Texture {
            return f.encode();
        }
        let jpeg = self.choose(a, p, plan, content);
        let start = Instant::now();
        // Repetitive spreadsheet rows benefit from a DEFLATE history rather
        // than the fast PNG writer. Keep sparse edits on the fast path.
        let lossless =
            || -> Result<Vec<u8>> {
                let compact = content == Content::MotionRegion
                    && plan.compact_motion
                    && Instant::now() < plan.deadline;
                if !compact && (a.kind != Kind::Ui || a.pixels < 256 * 1024 || a.changes < 50) {
                    return f.encode();
                }
                use image::{
                    ImageEncoder,
                    codecs::png::{CompressionType, FilterType, PngEncoder},
                };
                let mut out = Vec::with_capacity((a.pixels / 6).min(wire::MAX_FRAME));
                let filter = if compact {
                    FilterType::Adaptive
                } else {
                    FilterType::NoFilter
                };
                PngEncoder::new_with_quality(&mut out, CompressionType::Level(1), filter)
                    .write_image(&f.rgba, f.width, f.height, image::ExtendedColorType::Rgba8)?;
                ensure!(out.len() <= wire::MAX_FRAME, "Encoded screen is too large");
                Ok(out)
            };
        if !jpeg && let Ok(bytes) = lossless() {
            self.costs[a.kind as usize][0].observe(a.pixels, start.elapsed(), bytes.len());
            if (bytes.len() > plan.allowance || bytes.len() > (a.pixels / 3).max(16384))
                && let Some(smaller) = self.trial(f, a, p, plan, bytes.len())
            {
                return Ok(smaller);
            }
            return Ok(bytes);
        }
        let mut bytes = Vec::with_capacity(self.estimate(a, true).1.min(wire::MAX_FRAME));
        Self::jpeg(f, p.jpeg_quality, &mut bytes)?;
        ensure!(
            bytes.len() <= wire::MAX_FRAME,
            "Encoded screen is too large"
        );
        self.costs[a.kind as usize][1].observe(a.pixels, start.elapsed(), bytes.len());
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(allowance: usize) -> Plan {
        Plan {
            compact_motion: false,
            allowance,
            deadline: Instant::now() + Duration::from_secs(2),
        }
    }

    #[test]
    fn constrained_motion_png_is_lossless_and_does_not_change_sparse_edits() -> Result<()> {
        let mut e = Encoder::default();
        let p = ScreenProfile::for_quality(None, false);
        let mut path = crate::session::Connectivity::default();
        assert!(!Plan::new(p, &path).compact_motion);
        path.network.cwnd = 16000;
        path.rtt = Some(Duration::from_millis(2));
        assert!(!Plan::new(p, &path).compact_motion);
        path.rtt = Some(Duration::from_millis(60));
        let low = Plan::new(p, &path);
        assert!(low.compact_motion);
        let f = Frame {
            width: 128,
            height: 64,
            rgba: [220, 220, 220, 255].repeat(8192),
        };
        let png = e.compress(&f, p, low, Content::MotionRegion)?;
        assert!(png.starts_with(b"\x89PNG"));
        assert_eq!(Frame::decode(&png)?.rgba, f.rgba);
        assert_eq!(e.compress(&f, p, low, Content::Region)?, f.encode()?);
        path.network.cwnd = 256000;
        assert!(!Plan::new(p, &path).compact_motion);
        Ok(())
    }

    #[test]
    fn incomplete_candidates_cannot_replace_the_incumbent() {
        let mut bytes = vec![];
        let mut sink = Limited {
            bytes: &mut bytes,
            deadline: plan(1).deadline,
            limit: 5,
        };
        sink.write_all(&[1, 2]).unwrap();
        assert!(sink.write_all(&[3, 4, 5]).is_err());
        sink.deadline = Instant::now();
        assert!(sink.write_all(&[3]).is_err());
        assert_eq!(bytes, [1, 2]);
    }

    #[test]
    fn session_estimates_and_attempts_are_bounded() -> Result<()> {
        let mut e = Encoder::default();
        let p = ScreenProfile::for_quality(None, false);
        e.begin(p);
        let f = Frame {
            width: 64,
            height: 64,
            rgba: vec![255; 64 * 64 * 4],
        };
        let a = Analysis {
            pixels: 4096,
            changes: 50,
            kind: Kind::Mixed,
        };
        let mut late = plan(1);
        late.deadline = Instant::now();
        assert!(e.trial(&f, a, p, late, 8192).is_none());
        assert!(!e.tried);
        assert!(e.choose(a, p, late, Content::Replacement));
        assert!(!e.choose(a, p, plan(8192), Content::Region));
        let data = e.trial(&f, a, p, plan(1), 8192).unwrap();
        assert_eq!(data, f.encode_jpeg()?);
        assert!(e.trial(&f, a, p, plan(1), 8192).is_none());
        assert_ne!(e.estimate(a, true), Encoder::default().estimate(a, true));
        e.begin(ScreenProfile::for_quality(None, true));
        assert_eq!(e.estimate(a, true), Encoder::default().estimate(a, true));
        assert!(!e.tried);
        Ok(())
    }

    #[test]
    fn text_and_noise_use_single_distinct_codecs() -> Result<()> {
        let mut e = Encoder::default();
        let p = ScreenProfile::for_quality(None, false);
        let mut f = Frame {
            width: 300,
            height: 100,
            rgba: vec![255; 300 * 100 * 4],
        };
        for i in (4..f.rgba.len()).step_by(80) {
            f.rgba[i..i + 3].fill(0);
        }
        let png = e.compress(&f, p, plan(1), Content::Replacement)?;
        assert_eq!(Frame::decode(&png)?.rgba, f.rgba);
        let mut x = 7u32;
        for px in f.rgba.as_chunks_mut::<4>().0 {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            px[..3].copy_from_slice(&x.to_le_bytes()[1..]);
        }
        let jpg = e.compress(&f, p, plan(1), Content::Replacement)?;
        assert_eq!(jpg, f.encode_jpeg()?);
        assert!(!e.tried);
        Ok(())
    }
}
