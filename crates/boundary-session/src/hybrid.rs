//! Per-session hybrid decisions. Only the sender mutates prediction state.
use super::*;

pub(super) const MAGIC: &[u8; 4] = b"AVC1";

pub(super) fn parse(packet: &[u8], previous: Option<(u64, u16, u16)>) -> Result<(u16, u16, bool)> {
    ensure!(
        (25..=4 * 1024 * 1024 + 24).contains(&packet.len()) && &packet[16..20] == MAGIC,
        "Bad AVC packet"
    );
    let serial = u64::from_be_bytes(packet[..8].try_into()?);
    let base = u64::from_be_bytes(packet[8..16].try_into()?);
    let w = u16::from_be_bytes(packet[20..22].try_into()?);
    let h = u16::from_be_bytes(packet[22..24].try_into()?);
    ensure!(
        (2..=1920).contains(&w) && (2..=1200).contains(&h) && (w | h) & 1 == 0,
        "Bad AVC dimensions"
    );
    ensure!(
        base == 0 || (previous == Some((base, w, h)) && base.checked_add(1) == Some(serial)),
        "Missing AVC base"
    );
    Ok((w, h, base == 0))
}

#[derive(Default)]
pub(super) struct Hybrid {
    pub codec: Option<Box<dyn crate::VideoEncoder>>,
    pub interval: Arc<AtomicU64>,
    last: Option<(u64, bool)>,
    epoch: u64,
    good: u8,
    slow: u8,
    bps: u32,
}

// Require distributed change and colour or continuous texture. Flat document
// backgrounds and sparse edits veto video. Sample fixed positions across rows.
pub(super) fn streak(f: &Frame, previous: Option<(&Frame, u8)>) -> u8 {
    previous
        .filter(|(b, _)| motion(f, b))
        .map_or(0, |(_, run)| run.saturating_add(1))
}

pub(super) fn motion(f: &Frame, b: &Frame) -> bool {
    if (f.width, f.height) != (b.width, b.height)
        || f.width < 320
        || f.height < 180
        || f.width > 1920
        || f.height > 1200
        || (f.width | f.height) & 1 != 0
    {
        return false;
    }
    let (mut changed, mut textured, mut chroma, mut paper, mut count) = (0, 0, 0, 0, 0);
    let mut bands = 0u32;
    for y in (0..f.height).step_by(8) {
        for x in (1 + (y / 8) % 8..f.width).step_by(8) {
            let i = ((y * f.width + x) * 4) as usize;
            let a = &f.rgba[i..i + 3];
            let d = (0..3).any(|c| a[c].abs_diff(b.rgba[i + c]) > 8);
            if d {
                changed += 1;
                bands |= 1 << (y * 8 / f.height);
            }
            let sat = a.iter().max().unwrap() - a.iter().min().unwrap();
            let flat = a == &f.rgba[i - 4..i - 1];
            paper += i32::from(flat && sat < 40);
            textured += i32::from(!flat);
            chroma += i32::from(sat > 70);
            count += 1;
        }
    }
    bands.count_ones() >= 5
        && changed * 100 >= count * 6
        && paper * 4 < count
        && (chroma * 2 > count || textured * 2 > count)
}

impl Hybrid {
    pub fn feedback(&mut self, age: Duration, failed: bool) {
        if failed {
            self.codec = None;
            self.interval.store(0, Ordering::Relaxed);
            return;
        }
        if self.codec.is_none() {
            return;
        }
        // Age includes the viewer upload for AVC. Never accelerate on a
        // software-only ACK or penalize the network's propagation delay.
        if self.last.is_some_and(|(_, video)| video) {
            if age > Duration::from_millis(66) {
                self.good = 0;
                self.slow += 1;
                if self.slow >= 2 {
                    self.interval.store(67, Ordering::Relaxed);
                    self.slow = 0;
                }
            } else {
                self.slow = 0;
                if age <= Duration::from_millis(30) {
                    self.good = self.good.saturating_add(1);
                    if self.good >= 15 {
                        self.interval.store(34, Ordering::Relaxed);
                    }
                } else {
                    self.good = 0;
                }
            }
        }
    }

    pub fn prepare(
        &mut self,
        f: &Arc<Frame>,
        prior: Option<(&Frame, u64)>,
        seq: u64,
        path: &Connectivity,
        streak: u8,
    ) -> (Option<(Vec<u8>, bool)>, bool) {
        if self.codec.is_none() && self.last.is_none() {
            return (None, false);
        }
        let old = self.last.take();
        self.last = self.codec.is_some().then_some((seq, false));
        let consistent = old.map(|v| v.0) == prior.map(|v| v.1);
        let was_video = old.is_some_and(|v| v.1);
        let full = was_video || !consistent;
        let n = path.network;
        let migrated = n.epoch != self.epoch;
        self.epoch = n.epoch;
        // Capture continuity determines content. Only wire continuity permits
        // prediction. A replaced preparation or route change requires an IDR.
        if self.codec.is_none() || streak < 3 {
            self.good = 0;
            self.interval.store(0, Ordering::Relaxed);
            return (None, full);
        }
        let restart = !was_video || !consistent || migrated;
        let relay = path.route == Some(Route::Relay);
        let busy = n.pressure > 0 || path.screen_slow || n.loss_per_mille.unwrap_or(0) >= 30;
        if busy || relay || restart {
            self.interval.store(67, Ordering::Relaxed);
            self.good = 0;
        }
        let capacity = n
            .estimate_bps
            .or_else(|| (busy && n.send_bps > 0).then_some(n.send_bps))
            .unwrap_or(if relay { 2_000_000 } else { 5_000_000 });
        let target = (capacity / 100
            * if busy {
                45
            } else if relay {
                55
            } else {
                75
            })
        .clamp(250_000, 8_000_000) as u32;
        self.bps = if self.bps == 0 || target < self.bps {
            target
        } else {
            target.min(self.bps + 100_000)
        };
        match self
            .codec
            .as_mut()
            .unwrap()
            .ready(f.width, f.height, self.bps)
        {
            Ok(true) => {}
            Ok(false) => return (None, full),
            Err(_) => {
                self.feedback(Duration::ZERO, true);
                return (None, full);
            }
        }
        let start = Instant::now();
        if let Ok((bytes, idr)) =
            self.codec
                .as_mut()
                .unwrap()
                .encode_shared(f.clone(), self.bps, restart)
            && (idr || !restart)
            && (1..=4 * 1024 * 1024).contains(&bytes.len())
        {
            if start.elapsed() > Duration::from_millis(30) {
                self.interval.store(67, Ordering::Relaxed);
                self.good = 0;
            }
            let mut payload = Vec::with_capacity(8 + bytes.len());
            payload.extend(MAGIC);
            payload.extend((f.width as u16).to_be_bytes());
            payload.extend((f.height as u16).to_be_bytes());
            payload.extend(bytes);
            self.last = Some((seq, true));
            return (Some((payload, !idr)), false);
        }
        if self.codec.as_ref().is_some_and(|c| c.draining()) {
            self.good = 0;
            self.interval.store(67, Ordering::Relaxed);
            return (None, full);
        }
        self.feedback(Duration::ZERO, true);
        (None, true)
    }
}

#[cfg(test)]
#[path = "hybrid_tests.rs"]
mod tests;
