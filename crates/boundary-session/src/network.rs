//! Host-local policy. All counters belong to one selected QUIC path.
//! A quiet sender is not evidence of a low-capacity link.
use std::time::Duration;

#[derive(Clone, Copy, Debug, Default)]
pub struct Network {
    pub epoch: u64,
    pub jitter: Duration,
    pub loss_per_mille: Option<u16>,
    pub send_bps: u64,
    pub estimate_bps: Option<u64>,
    pub pressure: u8,
    pub min_rtt: Duration,
    pub inflation: Duration,
    pub cwnd: u64,
    pub app_limited: bool,
    pub loss_cluster: bool,
    /// Smoothed service proxy only during backlogged, acknowledged intervals.
    pub service_bps: Option<u64>,
}
#[derive(Clone, Copy, Default)]
pub struct Sample {
    pub sent: u64,
    pub lost: u64,
    pub bytes: u64,
    pub offered: u64,
    pub rtt: Duration,
    pub estimate: Option<u64>,
    pub cwnd: u64,
}
#[derive(Default)]
pub struct Policy {
    last: Option<Sample>,
    state: Network,
    bad: u8,
    good: u8,
    acknowledged: u64,
}

impl Policy {
    pub fn reset(&mut self) {
        let epoch = self.state.epoch.wrapping_add(1);
        *self = Self::default();
        self.state.epoch = epoch;
    }
    pub fn observe(&mut self, now: Option<Sample>, dt: Duration, blocked: Duration) -> Network {
        self.observe_with_ack(now, dt, blocked, None)
    }
    pub fn observe_with_ack(
        &mut self,
        now: Option<Sample>,
        dt: Duration,
        blocked: Duration,
        ack: Option<u64>,
    ) -> Network {
        let Some(s) = now else { return self.state };
        let delivered = ack.is_some_and(|a| a > self.acknowledged);
        if let Some(a) = ack {
            self.acknowledged = self.acknowledged.max(a);
        }
        let Some(prev) = self.last.replace(s) else {
            self.state.min_rtt = s.rtt;
            self.state.cwnd = s.cwnd;
            return self.state;
        };
        if s.sent < prev.sent || s.bytes < prev.bytes || s.lost < prev.lost {
            self.reset();
            self.last = Some(s);
            return self.state;
        }
        let n = s.sent - prev.sent;
        let lost = (s.lost - prev.lost).min(n);
        let bps = (((s.bytes - prev.bytes) as u128 * 8_000_000) / dt.as_micros().max(1))
            .min(u64::MAX as u128) as u64;
        let v = &mut self.state;
        v.jitter = (v.jitter * 3 + s.rtt.abs_diff(prev.rtt)) / 4;
        v.loss_per_mille = (n >= 32).then(|| (lost.saturating_mul(1000) / n) as u16);
        v.send_bps = bps;
        v.estimate_bps = s.estimate.filter(|&x| x > 0);
        // Elapsed time at the application includes encoding-independent delivery,
        // receiver decode and control queuing. Do not treat it as network RTT.
        let residual = blocked.saturating_sub(s.rtt);
        let loss = v.loss_per_mille.unwrap_or(0);
        // Compare actual encoder demand to all QUIC output conservatively.
        // A file transfer can mask a shortfall, never fabricate one.
        let offered = s.offered.saturating_sub(prev.offered);
        let sent = s.bytes - prev.bytes;
        let falling_behind = offered > sent.saturating_mul(3) / 2;
        v.cwnd = s.cwnd;
        if !s.rtt.is_zero() && (v.min_rtt.is_zero() || s.rtt < v.min_rtt) {
            v.min_rtt = s.rtt;
        }
        v.inflation = s.rtt.saturating_sub(v.min_rtt);
        v.loss_cluster = lost >= 3 && loss >= 30;
        v.app_limited = offered == 0 || (!falling_behind && residual < Duration::from_millis(100));
        // QUIC totals include files. Clamp to screen demand. A stale rate
        // must not keep the recovered capture profile artificially small.
        if delivered && !v.app_limited && bps > 0 && !dt.is_zero() {
            let sample = bps.min(
                (offered as u128 * 8_000_000 / dt.as_micros().max(1)).min(u64::MAX as u128) as u64,
            );
            v.service_bps = Some(v.service_bps.map_or(sample, |old| {
                old.saturating_mul(3).saturating_add(sample) / 4
            }));
        } else if v.app_limited {
            v.service_bps = None;
        }
        // QUIC may declare reordered packets lost. Require real encoder demand
        // and sustained service before discounting this signal. Never count
        // an idle path, outstanding stall or severe loss as healthy evidence.
        let keeping_up = delivered
            && offered > 0
            && sent > 0
            && !falling_behind
            && loss < 250
            && residual < Duration::from_millis(200);
        let growing_queue = v.inflation >= Duration::from_millis(80).max(v.min_rtt / 2)
            && !v.app_limited
            && residual >= Duration::from_millis(200)
            && (falling_behind || v.loss_cluster);
        let trouble = growing_queue
            || (falling_behind && residual >= Duration::from_millis(200))
            || residual >= Duration::from_secs(1)
            || (loss >= 30 && !keeping_up)
            || (residual >= Duration::from_millis(350)
                && (loss >= 10 || v.jitter >= Duration::from_millis(35)))
            || (residual >= Duration::from_millis(200)
                && v.estimate_bps
                    .is_some_and(|cap| bps >= cap.saturating_mul(9) / 10));
        if trouble {
            self.good = 0;
            self.bad += 1;
            if self.bad >= 2 {
                v.pressure = (v.pressure + 1).min(2);
                self.bad = 0;
            }
        } else {
            self.bad = 0;
            if (loss < 20 || keeping_up) && residual < Duration::from_millis(200) && n > 0 {
                self.good += if keeping_up && loss == 0 && v.inflation < Duration::from_millis(30) {
                    2
                } else {
                    1
                };
                if self.good >= 5 {
                    v.pressure = v.pressure.saturating_sub(1);
                    if v.pressure == 0 {
                        v.service_bps = None;
                    }
                    self.good = 0;
                }
            } else {
                self.good = 0;
            }
        }
        *v
    }
}

impl Network {
    // Cap only under sustained pressure. A measured sending rate is a
    // conservative service-rate proxy, not an idle link capacity estimate.
    pub fn cap(self, rtt: Duration) -> usize {
        let ceiling = 4 * 1024 * 1024;
        if self.pressure == 0 {
            return ceiling;
        }
        let rate = self.estimate_bps.unwrap_or(self.send_bps);
        if rate == 0 {
            return 512 * 1024;
        }
        let horizon = rtt.as_millis().min(1000) + if self.pressure == 1 { 350 } else { 200 };
        (rate as u128 * horizon / 8000).clamp(512 * 1024, ceiling as u128) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const SECOND: Duration = Duration::from_secs(1);
    #[test]
    fn demand_and_path_epoch() {
        let mut p = Policy::default();
        let mut s = Sample {
            rtt: Duration::from_millis(450),
            ..Default::default()
        };
        p.observe(Some(s), SECOND, Duration::ZERO);
        s.bytes = 64000;
        s.offered = 100000;
        s.sent = 100;
        s.lost = 4;
        s.rtt += Duration::from_millis(250);
        let v = p.observe_with_ack(Some(s), SECOND, SECOND, Some(1));
        assert!(v.loss_cluster && !v.app_limited);
        assert_eq!(v.service_bps, Some(512000));
        assert_eq!(v.inflation, Duration::from_millis(250));
        assert!(
            p.observe(Some(s), SECOND, Duration::ZERO)
                .service_bps
                .is_none()
        );
        p.reset();
        assert_eq!(
            p.observe(Some(s), SECOND, Duration::ZERO).inflation,
            Duration::ZERO
        );
    }
    #[test]
    fn network_matrix() {
        let mut states = [0; 3];
        for ms in [10, 50, 100, 200, 450] {
            for loss in [0, 1, 3, 5] {
                for mbps in [1, 2, 5, 10, 50, 100] {
                    let mut p = Policy::default();
                    let mut s = Sample::default();
                    let mut v = Network::default();
                    for i in 0..=12 {
                        let jitter = [0, 8, 32, 2, 70, 12][i % 6];
                        s.rtt = Duration::from_millis(ms + jitter);
                        let bytes = (mbps * 125000u64).min(8 * 128 * 1024);
                        s.sent += 100;
                        s.lost += loss;
                        s.bytes += bytes;
                        s.offered += 8 * 128 * 1024;
                        let serialization = Duration::from_micros(128 * 1024 * 8 / mbps);
                        v = p.observe(Some(s), SECOND, s.rtt + serialization);
                    }
                    assert_eq!(v.loss_per_mille, Some((loss * 10) as u16));
                    assert!(v.jitter > Duration::ZERO);
                    assert!((512 * 1024..=4 * 1024 * 1024).contains(&v.cap(s.rtt)));
                    if loss >= 3 || mbps <= 5 {
                        assert_eq!(v.pressure, 2);
                    }
                    if loss == 0 && mbps >= 10 {
                        assert_eq!(v.pressure, 0);
                    }
                    states[v.pressure as usize] += 1;
                }
            }
        }
        println!("120 synthetic paths at steady state: {states:?}");
        assert_eq!(states.iter().sum::<i32>(), 120);
    }
    #[test]
    fn sustained_delivery_recovers_despite_reordering() {
        let mut p = Policy::default();
        let mut s = Sample {
            rtt: Duration::from_millis(450),
            ..Default::default()
        };
        p.observe(Some(s), SECOND, Duration::ZERO);
        for _ in 0..4 {
            s.sent += 100;
            s.lost += 5;
            s.offered += 500_000;
            s.bytes += 100_000;
            p.observe(Some(s), SECOND, s.rtt + SECOND);
        }
        assert_eq!(p.state.pressure, 2);
        for _ in 0..8 {
            p.observe(Some(s), SECOND, Duration::ZERO);
        }
        assert_eq!(p.state.pressure, 2);
        for i in 1..=10 {
            s.sent += 500;
            s.lost += 50;
            s.bytes += 700_000;
            s.offered += 600_000;
            let state = p.observe_with_ack(
                Some(s),
                SECOND,
                s.rtt + Duration::from_millis(30),
                Some(i.into()),
            );
            assert_eq!(state.pressure, 2 - i / 5);
        }
    }
    #[test]
    fn hysteresis_blackout_and_migration() {
        let mut p = Policy::default();
        let mut s = Sample {
            rtt: Duration::from_millis(450),
            ..Default::default()
        };
        p.observe(Some(s), SECOND, SECOND);
        for i in 0..20 {
            s.sent += 100;
            s.bytes += 1000000;
            s.lost += if i % 2 == 0 { 5 } else { 0 };
            assert_eq!(p.observe(Some(s), SECOND, s.rtt).pressure, 0);
        }
        for expected in [0, 1, 1, 2] {
            assert_eq!(p.observe(Some(s), SECOND, SECOND * 2).pressure, expected);
        }
        for i in 1..=10 {
            s.sent += 100;
            s.bytes += 1000000;
            assert_eq!(p.observe(Some(s), SECOND, s.rtt).pressure, 2 - i / 5);
        }
        let before = p.state.epoch;
        p.reset();
        let disconnected = p.observe(None, SECOND, SECOND);
        assert_ne!(disconnected.epoch, before);
        assert_eq!(disconnected.send_bps, 0);
        let new_path = p.observe(Some(Sample::default()), SECOND, Duration::ZERO);
        assert_eq!(new_path.loss_per_mille, None);
        assert_eq!(new_path.jitter, Duration::ZERO);
    }
}
