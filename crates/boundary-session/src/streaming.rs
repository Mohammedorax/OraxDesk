use super::*;
use std::collections::VecDeque;

pub(super) type Feedback = (u64, bool);
pub(super) const HEADER: usize = 16;
const MAX_WINDOW: usize = 4;
const MIB: usize = 1024 * 1024;

struct Pending {
    serial: u64,
    bytes: usize,
    sent: Instant,
    video: bool,
    timing: crate::perf::Stamp,
}

struct Window {
    queue: VecDeque<Pending>,
    serial: u64,
    limit: usize,
    budget: usize,
    healthy: usize,
    epoch: u64,
    rtt: Duration,
    cap: usize,
    relay_credit: usize,
    idle_pair: usize,
    attempted: Option<u64>,
    service: Option<u64>,
    last_size: usize,
    encode_cost: Duration,
    direct_recovery: bool,
    experimental_credit: bool,
}
impl Window {
    fn new() -> Self {
        Self {
            queue: VecDeque::new(),
            serial: 0,
            limit: 2,
            budget: 2 * MIB,
            healthy: 0,
            epoch: 0,
            rtt: Duration::ZERO,
            cap: 4 * MIB,
            relay_credit: 0,
            idle_pair: 0,
            attempted: None,
            service: None,
            last_size: 0,
            encode_cost: Duration::ZERO,
            direct_recovery: false,
            experimental_credit: std::env::var("ORAXDESK_ADAPTIVE_CREDIT").as_deref() == Ok("1"),
        }
    }
    fn path(&mut self, info: &Connectivity) {
        if self.epoch != info.network.epoch {
            self.epoch = info.network.epoch;
            self.last_size = 0;
            self.encode_cost = Duration::ZERO;
            // Preserve outstanding serials, timeouts and accounting across migration.
            self.limit = 2;
            self.budget = 2 * MIB;
            self.healthy = 0;
        }
        self.rtt = info.rtt.unwrap_or_default();
        self.cap = info.network.cap(self.rtt);
        let n = info.network;
        // The combined policy regressed matched Net1 delivery. Keep the
        // measured path statistics, but gate speculative credit and deadlines.
        self.service = if self.experimental_credit {
            n.estimate_bps.or(n.service_bps.filter(|_| n.pressure > 0))
        } else {
            None
        };
        // A transient retransmit can cost several RTTs without a growing
        // queue. Permit one successor only while the first is still fresh.
        self.direct_recovery = self.experimental_credit
            && info.route == Some(Route::Direct)
            && n.cwnd > 0
            && n.pressure == 0
            && !info.screen_slow
            && n.inflation < Duration::from_millis(30)
            && !n.loss_cluster
            && n.loss_per_mille.unwrap_or(0) < 30;
        // A sparse desktop can report nearly zero offered service after
        // idle. Permit at most two small images within half a measured cwnd.
        self.idle_pair = if info.route == Some(Route::Relay)
            && n.app_limited
            && n.pressure == 0
            && !info.screen_slow
            && n.loss_per_mille.unwrap_or(0) == 0
            && !n.loss_cluster
            && n.inflation < Duration::from_millis(30)
        {
            (n.cwnd / 2).min(16 * 1024) as usize
        } else {
            0
        };
        // A large initial transfer can collapse credit to one for several
        // round trips. Let small updates share two measured RTTs of service,
        // never extending the regular byte cap or an already stalled queue.
        self.relay_credit =
            if info.route == Some(Route::Relay) && info.network.pressure < 2 && !info.screen_slow {
                let rate = info.network.estimate_bps.unwrap_or(info.network.send_bps);
                (rate as u128 * self.rtt.as_millis().min(1000) / 4000).min(128 * 1024) as usize
            } else {
                0
            };
    }
    fn timely(&self, age: Duration) -> bool {
        let Some(first) = self.queue.front() else {
            return true;
        };
        let Some(rate) = self.service.filter(|&r| r > 0) else {
            return true;
        };
        let bytes = self.queue.iter().map(|p| p.bytes).sum::<usize>() + self.last_size;
        // Leave a tenth of the measured service for other channels.
        let cost = Duration::from_micros(
            (bytes as u64).saturating_mul(80_000_000) / rate.saturating_mul(9),
        );
        let deadline = self.rtt + Duration::from_millis(350);
        age.max(first.sent.elapsed())
            .saturating_add(self.encode_cost)
            .saturating_add(cost)
            <= deadline
    }
    fn can_prepare(&self) -> bool {
        // A discarded predicted picture advances the hardware encoder, forcing
        // an IDR. For speculative Relay credit reserve a whole recent unit, not
        // just its header. Actual bytes are still checked before transmission.
        let estimate = self
            .queue
            .back()
            .filter(|p| p.video && self.queue.len() >= self.limit)
            .map_or(HEADER, |p| p.bytes);
        self.fits(estimate)
    }
    fn idle_fits(&self, size: usize) -> bool {
        self.idle_pair > 0
            && self.queue.len() == 1
            && self.queue.front().is_some_and(|first| {
                !first.video
                    && first.sent.elapsed() <= self.rtt
                    && first.bytes.saturating_add(size)
                        <= self.idle_pair.min(self.budget).min(self.cap)
            })
    }
    fn admit_image(&self, bytes: &[u8], dependent: bool) -> bool {
        self.fits(bytes.len() + HEADER)
            || (!dependent
                && self.idle_fits(bytes.len() + HEADER)
                && (bytes.starts_with(b"\xff\xd8") || bytes.starts_with(b"\x89PNG\r\n\x1a\n")))
    }
    fn fits(&self, size: usize) -> bool {
        // Permit one legal large image even on a constrained link.
        let Some(first) = self.queue.front() else {
            return true;
        };
        let total = self.queue.iter().map(|p| p.bytes).sum::<usize>() + size;
        let small_pair =
            self.queue.len() == 1 && total <= self.relay_credit && first.sent.elapsed() <= self.rtt;
        let bridge = self.direct_recovery
            && self.queue.len() == 1
            && total <= 128 * 1024
            && first.sent.elapsed() <= self.rtt + Duration::from_millis(125);
        (self.queue.len() < self.limit || small_pair || bridge)
            && total <= self.budget.min(self.cap)
    }
    fn push(&mut self, size: usize, now: Instant) -> u64 {
        self.serial += 1;
        self.queue.push_back(Pending {
            serial: self.serial,
            bytes: size,
            sent: now,
            video: false,
            timing: Default::default(),
        });
        self.serial
    }
    fn slow(&mut self) {
        self.limit = 1;
        self.budget = (self.budget / 2).max(MIB / 2);
        self.healthy = 0;
    }
    fn feedback(&mut self, (serial, recover): Feedback, now: Instant) -> Result<bool> {
        ensure!(serial <= self.serial, "Future screen acknowledgement");
        let Some(first) = self.queue.front() else {
            return Ok(false);
        };
        if serial < first.serial {
            return Ok(false);
        }
        let age = now.duration_since(first.sent).saturating_sub(self.rtt);
        while self.queue.front().is_some_and(|f| f.serial <= serial) {
            self.queue.pop_front();
        }
        if recover || age >= Duration::from_millis(350) {
            self.slow();
        } else if age <= Duration::from_millis(200) {
            self.healthy += 1;
            if self.healthy >= 4 {
                self.limit = (self.limit + 1).min(MAX_WINDOW);
                self.budget = (self.budget + MIB / 2).min(4 * MIB);
                self.healthy = 0;
            }
        } else {
            self.healthy = 0;
        }
        // A negative report invalidates even outstanding descendants. Late reports
        // for those serials fall below the next keyframe and cannot release its credit.
        if recover {
            self.queue.clear();
        }
        Ok(recover)
    }
}

#[cfg(test)]
async fn send(
    connection: &Connection,
    screens: watch::Receiver<Option<Arc<Vec<u8>>>>,
    started: watch::Sender<Option<Instant>>,
    feedback: watch::Receiver<Feedback>,
) -> Result<()> {
    let (_tx, rx) = watch::channel(Connectivity::default());
    send_adaptive(connection, screens, started, feedback, rx, None).await
}
pub(super) trait Source: Send + Sync + 'static {
    fn capture_timing(&self) -> crate::perf::Capture {
        Default::default()
    }
    fn report(&self, _age: Duration, _failed: bool) {}
    fn images_only(&self) -> bool {
        true
    }
    async fn prepare(
        self: Arc<Self>,
        prior: Option<Arc<Self>>,
        path: Connectivity,
        focus: Option<u64>,
    ) -> Result<Option<(Arc<Vec<u8>>, bool)>>;
}
impl Source for Vec<u8> {
    async fn prepare(
        self: Arc<Self>,
        prior: Option<Arc<Self>>,
        _path: Connectivity,
        _focus: Option<u64>,
    ) -> Result<Option<(Arc<Vec<u8>>, bool)>> {
        Ok((prior.as_ref() != Some(&self)).then_some((self, false)))
    }
}
pub(super) async fn send_adaptive<T: Source>(
    connection: &Connection,
    mut screens: watch::Receiver<Option<Arc<T>>>,
    started: watch::Sender<Option<Instant>>,
    mut feedback: watch::Receiver<Feedback>,
    mut network: watch::Receiver<Connectivity>,
    focus: Option<&AtomicU64>,
) -> Result<()> {
    use crate::perf::{Stage, Stamp, start};
    let mut timing = Stamp::local();
    let mut prep = None;
    let mut done = None;
    let mut w = Window::new();
    let mut last = None::<Arc<T>>;
    let mut prepared = None::<(Arc<T>, Arc<Vec<u8>>, bool)>;
    let mut ready = false;
    let mut failures = 0;
    let mut waiting = None::<Instant>;
    loop {
        w.path(&network.borrow_and_update());
        let oldest = w.queue.front().map(|p| p.sent);
        started.send_if_modified(|v| {
            if *v == oldest {
                false
            } else {
                *v = oldest;
                true
            }
        });
        let deadline = oldest.unwrap_or_else(Instant::now) + SCREEN_DEADLINE;
        let fits = ready
            && prepared.as_ref().map_or_else(
                || {
                    w.can_prepare()
                        || (w.attempted != Some(w.serial)
                            && w.idle_fits(HEADER)
                            && screens.borrow().as_ref().is_some_and(|s| s.images_only()))
                },
                |(_, b, dependent)| w.admit_image(b, *dependent),
            );
        let fits = fits
            && (prepared.is_some()
                || w.timely(
                    screens
                        .borrow()
                        .as_ref()
                        .and_then(|s| s.capture_timing().ready)
                        .map_or(Duration::ZERO, |t| t.elapsed()),
                ));
        if timing.session != 0 {
            if ready && !fits {
                waiting.get_or_insert_with(Instant::now);
            } else if let Some(t) = waiting.take() {
                timing.since(
                    Stage::CreditWait,
                    Some(t),
                    w.queue.iter().map(|e| e.bytes).sum(),
                );
            }
        }
        enum Action {
            Trace,
            Timeout,
            Report,
            Transmit,
            Capture,
            Path,
        }
        let action = tokio::select! {
            biased;
            _ = tokio::time::sleep_until((waiting.unwrap_or_else(Instant::now)+Duration::from_millis(250)).into()), if waiting.is_some()=> Action::Trace,
            changed = feedback.changed() => {changed?; Action::Report}
            _ = tokio::time::sleep_until(deadline.into()), if oldest.is_some() => Action::Timeout,
            _ = std::future::ready(()), if fits => Action::Transmit,
            changed = network.changed() => {changed?; Action::Path}
            changed = screens.changed() => {changed?; Action::Capture}
        };
        match action {
            Action::Trace => {
                timing.since(
                    Stage::CreditWait,
                    waiting.replace(Instant::now()),
                    w.queue.iter().map(|e| e.bytes).sum(),
                );
                continue;
            }
            Action::Path => continue,
            Action::Timeout => {
                // A silent decoder gets one fresh keyframe, never an unbounded retry train.
                ensure!(failures == 0, "Screen decoder stopped responding");
                failures += 1;
                if let Some(p) = &last {
                    p.report(SCREEN_DEADLINE, true);
                }
                w.queue.clear();
                w.slow();
                last = None;
                prepared = None;
                ready = true;
            }
            Action::Report => {
                let ack = *feedback.borrow_and_update();
                let prior = w.queue.len();
                if timing.session != 0
                    && let Some(p) = w.queue.iter().find(|p| p.serial == ack.0)
                {
                    p.timing.since(
                        if ack.1 {
                            Stage::Reject
                        } else {
                            Stage::Feedback
                        },
                        Some(p.sent),
                        p.bytes,
                    );
                }
                #[cfg(test)]
                if std::env::var_os("P63_DATA").is_some()
                    && let Some(pending) = w.queue.iter().find(|p| p.serial == ack.0)
                    && let Some(path) = connection.paths().iter().find(|p| p.is_selected())
                {
                    let s = path.stats();
                    println!(
                        "ACK64,{},{},{},{},{},{},{},{},{},{},{},{},{}",
                        ack.0,
                        ack.1,
                        pending.video,
                        pending.bytes,
                        pending.sent.elapsed().as_micros(),
                        s.rtt.as_micros(),
                        w.limit,
                        prior,
                        s.sent_packets,
                        s.lost_packets,
                        s.lost_bytes,
                        s.congestion_events,
                        s.cwnd
                    );
                }
                if let Some(p) = &last
                    && let Some(entry) = w.queue.iter().find(|e| e.serial == ack.0 && e.video)
                {
                    p.report(entry.sent.elapsed().saturating_sub(w.rtt), ack.1);
                }
                if w.feedback(ack, Instant::now())? {
                    failures += 1;
                    ensure!(failures <= 3, "Repeated screen decode failures");
                    last = None;
                    prepared = None;
                    ready = true;
                } else if prior > w.queue.len() && !ack.1 {
                    failures = 0;
                }
            }
            Action::Transmit => {
                if prepared.is_none() {
                    let current = screens
                        .borrow_and_update()
                        .clone()
                        .context("Missing screen")?;
                    let path = network.borrow().clone();
                    // Only one speculative preparation per pending serial.
                    w.attempted = Some(w.serial);
                    let began = Instant::now();
                    prep = start();
                    let Some((bytes, dependent)) = current
                        .clone()
                        .prepare(last.clone(), path, focus.map(|v| v.load(Ordering::Relaxed)))
                        .await?
                    else {
                        ready = false;
                        last = Some(current);
                        continue;
                    };
                    done = start();
                    w.last_size = bytes.len() + HEADER;
                    w.encode_cost = (w.encode_cost * 3 + began.elapsed()) / 4;
                    prepared = Some((current, bytes, dependent));
                    // Process any recovery report received during compression before sending.
                    continue;
                }
                let (current, bytes, dependent) = prepared.take().unwrap();
                ready = false;
                let now = Instant::now();
                let serial = w.push(bytes.len() + HEADER, now);
                if let Some(entry) = w.queue.back_mut() {
                    entry.video = bytes.starts_with(hybrid::MAGIC);
                    if let (Some(begin), Some(end)) = (prep, done) {
                        timing.epoch = w.epoch;
                        timing.serial = serial;
                        timing.base = if dependent { serial - 1 } else { 0 };
                        if !dependent {
                            timing.generation += 1;
                        }
                        entry.timing = timing;
                        current.capture_timing().report(timing, begin);
                        timing.record(
                            Stage::Prepare,
                            end.duration_since(begin).as_micros() as u64,
                            bytes.len(),
                        );
                        timing.since(Stage::Admission, done, 0);
                    }
                }
                if oldest.is_none() {
                    started.send_replace(Some(now));
                }
                let mut header = [0; HEADER];
                header[..8].copy_from_slice(&serial.to_be_bytes());
                if dependent {
                    header[8..].copy_from_slice(&(serial - 1).to_be_bytes());
                }
                let sent = tokio::time::timeout(SCREEN_DEADLINE, async {
                    if focus.is_some() && !dependent && bytes.starts_with(progressive::MAGIC) {
                        return progressive::send(connection, &header, &bytes).await;
                    }
                    let mut stream = connection.open_uni().await?;
                    #[cfg(test)]
                    if let Ok(rate) = std::env::var("P63_MBPS") {
                        let mbps = rate.parse::<u64>()?.clamp(1, 100);
                        stream.write_all(&header).await?;
                        let start = tokio::time::Instant::now();
                        let mut total = 0;
                        for part in bytes.chunks(4096) {
                            total += part.len() as u64;
                            tokio::time::sleep_until(
                                start + Duration::from_micros(total * 8 / mbps),
                            )
                            .await;
                            stream.write_all(part).await?;
                        }
                        return Ok(stream.finish().is_ok());
                    }
                    for part in [header.as_slice(), bytes.as_slice()] {
                        match stream.write_all(part).await {
                            Err(iroh::endpoint::WriteError::Stopped(_)) => return Ok(false),
                            result => result?,
                        }
                    }
                    Ok::<_, anyhow::Error>(stream.finish().is_ok())
                })
                .await
                .context("Screen write stalled")?;
                if sent? {
                    if timing.session != 0 {
                        timing.since(Stage::Write, Some(now), bytes.len() + HEADER);
                    }
                    last = Some(current);
                } else {
                    w.queue.pop_back();
                    w.slow();
                    failures += 1;
                    ensure!(failures <= 3, "Screen stream repeatedly stopped");
                    last = None;
                    prepared = None;
                    ready = true;
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
            }
            Action::Capture => {
                if let Some((_, data, _)) = prepared.take() {
                    timing.since(Stage::Superseded, done, data.len());
                }
                ready = true;
            }
        }
    }
}

pub(super) fn unpack(bytes: &[u8], previous: u64) -> Result<(u64, Option<&[u8]>)> {
    ensure!(bytes.len() >= HEADER, "Short screen header");
    let serial = u64::from_be_bytes(bytes[..8].try_into()?);
    ensure!(serial > previous, "Out-of-order screen");
    Ok((
        serial,
        (bytes[8..HEADER] == [0; 8]).then_some(&bytes[HEADER..]),
    ))
}
pub(super) const MAX_PACKET: usize = wire::MAX_FRAME + HEADER;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn path_change_preserves_credit_and_long_rtt_does_not_signal_decode_pressure() -> Result<()> {
        let mut w = Window::new();
        let mut info = Connectivity {
            rtt: Some(Duration::from_millis(450)),
            ..Default::default()
        };
        w.path(&info);
        let start = Instant::now();
        for _ in 0..8 {
            let id = w.push(128 * 1024, start);
            w.feedback((id, false), start + Duration::from_millis(470))?;
        }
        assert_eq!(w.limit, 4);
        let serial = w.push(MIB, start);
        info.network.epoch += 1;
        info.network.pressure = 2;
        info.network.send_bps = 1_000_000;
        w.path(&info);
        assert_eq!(w.limit, 2);
        assert!(!w.fits(1));
        assert_eq!(w.queue.front().unwrap().serial, serial);
        w.feedback((serial, false), start + Duration::from_millis(500))?;
        assert!(w.fits(MIB));
        Ok(())
    }

    #[test]
    fn speculative_credit_requires_opt_in() {
        let mut w = Window::new();
        let mut info = Connectivity {
            route: Some(Route::Direct),
            ..Default::default()
        };
        info.network.cwnd = 16_000;
        info.network.estimate_bps = Some(256_000);
        for enabled in [false, true, false] {
            w.experimental_credit = enabled;
            w.path(&info);
            assert_eq!(w.direct_recovery, enabled);
            assert_eq!(w.service.is_some(), enabled);
        }
    }

    #[test]
    fn deadline_keeps_first_and_blocks_a_stale_successor() {
        let mut w = Window::new();
        w.service = Some(256000);
        assert!(w.timely(Duration::from_secs(1)));
        w.push(3000, Instant::now());
        w.last_size = 2000;
        assert!(w.timely(Duration::ZERO));
        assert!(!w.timely(Duration::from_millis(300)));
        w.last_size = 64000;
        assert!(!w.timely(Duration::ZERO));
        w.direct_recovery = true;
        w.slow();
        assert!(w.fits(2000));
        assert!(!w.fits(128 * 1024));
    }
    #[test]
    fn relay_pairs_only_small_recent_updates() {
        let mut w = Window::new();
        let mut path = Connectivity {
            route: Some(Route::Relay),
            rtt: Some(Duration::from_millis(400)),
            ..Default::default()
        };
        path.network.send_bps = 500_000;
        w.path(&path);
        w.slow();
        w.push(30_000, Instant::now());
        assert!(w.fits(20_000));
        assert!(!w.fits(20_001));
        assert!(w.can_prepare());
        w.queue.back_mut().unwrap().video = true;
        assert!(!w.can_prepare());
        path.network.send_bps = 600_000;
        w.path(&path);
        assert!(w.can_prepare());
        path.network.pressure = 2;
        w.path(&path);
        assert!(!w.fits(1));
        path.route = Some(Route::Direct);
        path.network.pressure = 0;
        w.path(&path);
        assert!(!w.fits(1));
    }
    #[test]
    fn idle_relay_is_bounded_and_requires_a_standalone_image() {
        let mut w = Window::new();
        let mut info = Connectivity {
            route: Some(Route::Relay),
            rtt: Some(Duration::from_millis(400)),
            ..Default::default()
        };
        info.network.cwnd = 16000;
        info.network.app_limited = true;
        w.path(&info);
        w.slow();
        w.push(5000, Instant::now());
        assert!(!w.can_prepare());
        assert!(w.idle_fits(3000));
        assert!(!w.idle_fits(3001));
        assert!(w.admit_image(b"\xff\xd8", false));
        assert!(!w.admit_image(b"\xff\xd8", true));
        assert!(!w.admit_image(b"AVC1", false));
        w.queue[0].video = true;
        assert!(!w.idle_fits(1));
        w.queue[0].video = false;
        info.network.pressure = 1;
        w.path(&info);
        assert!(!w.idle_fits(1));
        info.network.pressure = 0;
        info.route = Some(Route::Direct);
        w.path(&info);
        assert!(!w.idle_fits(1));
    }

    #[test]
    fn delayed_duplicate_cumulative_and_invalid_feedback() -> Result<()> {
        let now = Instant::now();
        let mut w = Window::new();
        assert!(w.fits(wire::MAX_FRAME + HEADER));
        w.push(MIB + 1, now);
        assert!(!w.fits(MIB));
        w.push(200, now);
        assert!(!w.fits(1));
        assert!(w.feedback((3, false), now).is_err());
        w.feedback((2, false), now + Duration::from_millis(400))?;
        assert!(w.queue.is_empty());
        assert_eq!((w.limit, w.budget), (1, MIB));
        w.push(500, now);
        assert!(!w.feedback((2, true), now)?);
        assert_eq!(w.queue.len(), 1);
        assert!(w.feedback((3, true), now)?);
        for _ in 0..40 {
            let id = w.push(100, now);
            w.feedback((id, false), now + Duration::from_millis(40))?;
        }
        assert_eq!((w.limit, w.budget), (4, 4 * MIB));
        Ok(())
    }
    fn picture(width: u32) -> Result<Arc<Vec<u8>>> {
        Ok(Arc::new(
            Frame {
                width,
                height: 8,
                rgba: vec![width as u8; width as usize * 32],
            }
            .encode()?,
        ))
    }
    #[test]
    fn missing_base_and_resize_resynchronize() -> Result<()> {
        let mut data = vec![0; HEADER];
        data[7] = 2;
        data[15] = 1;
        assert!(unpack(&data, 0)?.1.is_none());
        assert!(unpack(&data[..10], 0).is_err());
        assert!(unpack(&data, 2).is_err());
        for width in [16, 32] {
            data.truncate(HEADER);
            data[7] += 1;
            data[15] = 0;
            data.extend_from_slice(&picture(width)?);
            let frame = Frame::decode(unpack(&data, 2)?.1.unwrap())?;
            assert_eq!((frame.width, frame.height), (width, 8));
            assert_eq!(frame.rgba, vec![width as u8; width as usize * 32]);
        }
        Ok(())
    }

    mod transport_lab {
        include!("transport_lab.rs");
    }
    async fn pair() -> Result<(Connection, Connection, EndpointGuard, EndpointGuard)> {
        let opts = HostOptions {
            relay: false,
            bind_ip: Some("127.0.0.1".parse()?),
            ..Default::default()
        };
        let host = endpoint(&opts).await?;
        let viewer = endpoint(&opts).await?;
        let (sender, receiver) = tokio::try_join!(
            async {
                viewer
                    .connect(host.addr(), wire::ALPN)
                    .await
                    .map_err(anyhow::Error::from)
            },
            async {
                host.accept()
                    .await
                    .context("Listener closed")?
                    .await
                    .map_err(anyhow::Error::from)
            }
        )?;
        Ok((sender, receiver, EndpointGuard(host), EndpointGuard(viewer)))
    }
    async fn read(c: &Connection) -> Result<Vec<u8>> {
        Ok(c.accept_uni().await?.read_to_end(MAX_PACKET).await?)
    }
    #[tokio::test]
    async fn delta_chain_recovers_with_outstanding_descendants() -> Result<()> {
        let (sender, receiver, _a, _b) = pair().await?;
        let (publish, screens) = watch::channel(None);
        let (started, _) = watch::channel(None);
        let (ack, feedback) = watch::channel((0, false));
        let (_network, rx) = watch::channel(Connectivity::default());
        let picture = |seq: u64| {
            let mut frame = Frame {
                width: 320,
                height: 240,
                rgba: vec![255; 320 * 240 * 4],
            };
            frame.rgba[0] = seq as u8;
            Arc::new(delta::Raw {
                refresh_epoch: 0,
                timing: Default::default(),
                streak: 0,
                encoder: Default::default(),
                frame: frame.into(),
                seq,
                profile: ScreenProfile::for_quality(None, false),
                damage: None,
                demand: Arc::new(AtomicU64::new(0)),
            })
        };
        let viewer = async {
            publish.send_replace(Some(picture(1)));
            let first = read(&receiver).await?;
            let base = Arc::new(delta::decode(&first, None)?);
            publish.send_replace(Some(picture(2)));
            let second = read(&receiver).await?;
            assert_eq!(u64::from_be_bytes(second[8..16].try_into()?), 1);
            assert_eq!(delta::decode(&second, Some((1, base)))?.rgba[0], 2);
            let recovery_started = Instant::now();
            ack.send_replace((1, true));
            let recovery = read(&receiver).await?;
            assert_eq!(unpack(&recovery, 2)?.0, 3);
            assert_eq!(delta::decode(&recovery, None)?.rgba[0], 2);
            println!("RECOVERY,{}", recovery_started.elapsed().as_micros());
            ack.send_replace((3, false));
            publish.send_replace(Some(picture(4)));
            let next = read(&receiver).await?;
            assert_eq!(u64::from_be_bytes(next[8..16].try_into()?), 3);
            Ok(())
        };
        tokio::select! {
        result=send_adaptive(&sender,screens,started,feedback,rx,None)=>bail!("sender exited {result:?}"),
        result=tokio::time::timeout(Duration::from_secs(10),viewer)=>result?,
        }
    }
    #[tokio::test]
    #[ignore = "live paced loopback, requires Phase 4.3 fixtures"]
    async fn paced_regions() -> Result<()> {
        let (sender, receiver, _a, _b) = pair().await?;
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
            let frames = delta::fixtures(&root, scene)?;
            for mbps in [1u64, 2, 5, 10] {
                for tile in if mbps == 1 || mbps == 5 {
                    [0, 32]
                } else {
                    [32, 0]
                } {
                    let mut previous = None;
                    let mut serial = 0u64;
                    for (i, f) in frames.iter().enumerate() {
                        let now = Instant::now();
                        let data = if tile == 0 {
                            if i > 0 && frames[i - 1].rgba == f.rgba {
                                None
                            } else {
                                Some((f.encode_jpeg()?, false))
                            }
                        } else {
                            delta::encode(
                                f,
                                i.checked_sub(1).map(|j| &frames[j]),
                                None,
                                ScreenProfile::for_quality(None, false),
                                tile,
                            )?
                        };
                        let Some((data, dependent)) = data else {
                            continue;
                        };
                        let mut packet = Vec::new();
                        packet.extend((serial + 1).to_be_bytes());
                        packet.extend((if dependent { serial } else { 0 }).to_be_bytes());
                        packet.extend(data);
                        let write = async {
                            let mut stream = sender.open_uni().await?;
                            let start = Instant::now();
                            let mut total = 0;
                            for chunk in packet.chunks(8192) {
                                total += chunk.len() as u64;
                                tokio::time::sleep_until(
                                    (start + Duration::from_micros(total * 8 / mbps)).into(),
                                )
                                .await;
                                stream.write_all(chunk).await?;
                            }
                            stream.finish()?;
                            Ok::<_, anyhow::Error>(())
                        };
                        let (_, bytes) = tokio::try_join!(write, read(&receiver))?;
                        ensure!(bytes == packet, "changed packet");
                        serial += 1;
                        let result = delta::decode(&bytes, previous)?;
                        previous = Some((serial, Arc::new(result)));
                        println!(
                            "LINK,{scene},{mbps},{tile},{i},{},{}",
                            bytes.len(),
                            now.elapsed().as_micros()
                        );
                    }
                }
            }
        }
        Ok(())
    }
    async fn exercise() -> Result<()> {
        let (sender, receiver, _a, _b) = pair().await?;
        let (publish, screens) = watch::channel(None);
        let (started, _) = watch::channel(None);
        let (ack, feedback) = watch::channel((0, false));
        publish.send_replace(Some(picture(8)?));
        let viewer = async {
            let first = read(&receiver).await?;
            assert_eq!(unpack(&first, 0)?.0, 1);
            publish.send_replace(Some(picture(12)?));
            let second = read(&receiver).await?;
            assert_eq!(unpack(&second, 1)?.0, 2);
            for w in 13..=40 {
                publish.send_replace(Some(picture(w)?));
            }
            assert!(
                tokio::time::timeout(Duration::from_millis(80), receiver.accept_uni())
                    .await
                    .is_err()
            );
            // Control traffic remains usable in the opposite direction with both slots occupied.
            let mut control = receiver.open_bi().await?.0;
            control.set_priority(2)?;
            wire::write(&mut control, &Message::Input(Input::Release)).await?;
            let (_, mut input) = sender.accept_bi().await?;
            assert!(matches!(
                wire::read::<Message>(&mut input).await?,
                Message::Input(Input::Release)
            ));
            ack.send_replace((2, false));
            let latest = read(&receiver).await?;
            assert_eq!(unpack(&latest, 2)?.1.unwrap(), picture(40)?.as_slice());
            ack.send_replace((3, true));
            let retry = read(&receiver).await?;
            assert_eq!(unpack(&retry, 3)?.1.unwrap(), picture(40)?.as_slice());
            Ok(())
        };
        tokio::select! {
            result = send(&sender,screens,started,feedback) => bail!("sender exited {result:?}"),
            result = viewer => result,
        }
    }
    #[tokio::test]
    async fn concurrent_sessions_backpressure_input_and_recovery() -> Result<()> {
        tokio::time::timeout(Duration::from_secs(20), async {
            tokio::try_join!(exercise(), exercise())
        })
        .await??;
        Ok(())
    }

    #[tokio::test]
    async fn lost_ack_retries_a_static_screen_once() -> Result<()> {
        let (sender, receiver, _a, _b) = pair().await?;
        let (publish, screens) = watch::channel(None);
        let (started, _) = watch::channel(None);
        let (_ack, feedback) = watch::channel((0, false));
        publish.send_replace(Some(picture(16)?));
        let observed = std::sync::atomic::AtomicBool::new(false);
        let viewer = async {
            let first = read(&receiver).await?;
            let retry = read(&receiver).await?;
            assert_eq!(unpack(&first, 0)?.1, unpack(&retry, 1)?.1);
            observed.store(true, std::sync::atomic::Ordering::Relaxed);
            assert!(
                tokio::time::timeout(
                    SCREEN_DEADLINE + Duration::from_secs(2),
                    receiver.accept_uni()
                )
                .await
                .is_err()
            );
            Ok::<(), anyhow::Error>(())
        };
        tokio::time::timeout(SCREEN_DEADLINE * 2 + Duration::from_secs(6), async {
            tokio::select! {
                result=send(&sender,screens,started,feedback)=>{
                    assert!(observed.load(std::sync::atomic::Ordering::Relaxed));
                    assert!(result.unwrap_err().to_string().contains("stopped responding"));
                    Ok::<(),anyhow::Error>(())
                }
                result=viewer=>{result?; bail!("No deadline")}
            }
        })
        .await?
    }

    #[tokio::test]
    #[ignore = "timing comparison, run separately with --nocapture"]
    async fn compare_loopback_senders() -> Result<()> {
        // Identical pre-encoded inputs and receiver for both senders.
        let mut seed = 7u32;
        let mut raw = Frame {
            width: 512,
            height: 288,
            rgba: (0..512 * 288 * 4)
                .map(|_| {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    (seed >> 24) as u8
                })
                .collect(),
        };
        let begin = Instant::now();
        let mut inputs = Vec::new();
        for i in 0..24 {
            raw.rgba[..4096].fill(i * 10);
            inputs.push(Arc::new(raw.encode_jpeg()?));
        }
        println!(
            "24 JPEG encodes {:?}, first {} bytes",
            begin.elapsed(),
            inputs[0].len()
        );
        for pipeline in [false, true, true, false] {
            let (sender, receiver, _a, _b) = pair().await?;
            let (publish, screens) = watch::channel(None);
            let (started, _) = watch::channel(None);
            let (ack, feedback) = watch::channel((0, false));
            let transmit = async {
                if pipeline {
                    send(&sender, screens, started, feedback).await
                } else {
                    send_screens(&sender, screens, started).await
                }
            };
            let start = Instant::now();
            let produce = async {
                for (i, pic) in inputs.iter().enumerate() {
                    tokio::time::sleep_until((start + Duration::from_millis(83 * i as u64)).into())
                        .await;
                    publish.send_replace(Some(pic.clone()));
                }
                std::future::pending::<()>().await;
            };
            let receive = async {
                let mut age = Vec::new();
                let mut codec = Duration::ZERO;
                let mut serial = 0;
                loop {
                    let data = read(&receiver).await?;
                    let bytes = if pipeline {
                        let (id, body) = unpack(&data, serial)?;
                        serial = id;
                        body.unwrap()
                    } else {
                        &data[..]
                    };
                    let i = inputs
                        .iter()
                        .position(|pic| pic.as_slice() == bytes)
                        .context("Unexpected image")?;
                    let before = Instant::now();
                    let offset = data.len() - bytes.len();
                    tokio::task::spawn_blocking(move || Frame::decode(&data[offset..])).await??;
                    codec += before.elapsed();
                    age.push(start.elapsed().as_millis().saturating_sub(83 * i as u128));
                    if pipeline {
                        ack.send_replace((serial, false));
                    }
                    if i + 1 == inputs.len() {
                        break;
                    }
                }
                age.sort();
                println!(
                    "pipeline={pipeline} count={} p95={}ms total_decode={codec:?}",
                    age.len(),
                    age[(age.len() * 95).div_ceil(100) - 1]
                );
                Ok::<(), anyhow::Error>(())
            };
            tokio::select! {
                result=transmit=>bail!("sender stopped {result:?}"),
                _=produce=>unreachable!(),
                result=tokio::time::timeout(Duration::from_secs(20),receive)=>result??,
            }
        }
        Ok(())
    }
}
