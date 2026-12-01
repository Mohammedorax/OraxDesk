//! Quality presets, SetEncodings list construction, and the adaptive Auto
//! tuner (PRD/09).
//!
//! [`AutoTuner`] keeps a windowed maximum of measured link capacity, decaying
//! averages of decode time and of how much of each tick the session spends
//! inside a FramebufferUpdate, walks the tier ladder in §3.2, and applies
//! mandatory hysteresis: a tier change must be sustained before it is offered,
//! and switches never happen more often than one per cooldown. Both of those
//! are split by direction (see [`SUSTAIN_UP`]), because a load spike and a
//! recovery are not the same event and should not be priced the same.
//!
//! The tuner has two actuators and they are not interchangeable. The tier
//! ladder changes BYTES PER UPDATE, which is the right lever when the wire is
//! the constraint. [`AutoTuner::wants_paced_updates`] asks the run loop to
//! govern UPDATES PER SECOND, which is the only lever that helps when the
//! client is drowning in frames it can carry individually but not at the rate
//! they arrive. Video is the case that separates them: every rect is small and
//! cheap, and there are sixty of them a second.

use std::time::{Duration, Instant};

use parking_lot::Mutex;

use crate::types::{encoding, ColorDepth, QualityPreset, QualitySettings, ServerCapabilities};

/// How long a desired point must hold before an UPGRADE is offered, and the
/// minimum spacing between accepted upgrades ([`COOLDOWN_UP`]). The downgrade
/// side ([`SUSTAIN_DOWN`], [`COOLDOWN_DOWN`]) is deliberately much shorter.
///
/// These used to be a single `SUSTAIN` of 2 s and a single `COOLDOWN` of 5 s
/// applied to every change in either direction, which prices a load spike and
/// a recovery identically. They are not the same event. Coming down is the
/// response to something that is already hurting the session, and up to seven
/// seconds of an unusable picture while the hysteresis runs its course is the
/// entire complaint. Going up is speculative: it is the tuner betting that
/// good conditions will hold, and betting slowly costs nothing but a few extra
/// seconds of a slightly softer image.
///
/// The anti-oscillation property is carried entirely by this slow side, which
/// is the correct place for it. A ladder that comes down quickly and climbs
/// slowly cannot cycle, because every cycle has to pay for the climb.
pub const SUSTAIN_UP: Duration = Duration::from_secs(2);
/// How long a desired point must hold before a DOWNGRADE is offered.
///
/// One second, not lower: the run loop calls [`AutoTuner::observe`] once per
/// stats tick (one second), so anything shorter would act on a single reading,
/// and one reading is a sample rather than a trend. Together with
/// [`COOLDOWN_DOWN`] the worst case from a load spike to a lower tier is about
/// two seconds, against seven under the old symmetric constants.
pub const SUSTAIN_DOWN: Duration = Duration::from_secs(1);
/// Minimum spacing between accepted upgrades. See [`SUSTAIN_UP`].
pub const COOLDOWN_UP: Duration = Duration::from_secs(5);
/// Minimum spacing between accepted downgrades. See [`SUSTAIN_DOWN`].
pub const COOLDOWN_DOWN: Duration = Duration::from_secs(1);
/// Client decode budget per frame; sustained overruns trigger compression
/// relief (PRD/09 §3.2).
pub const FRAME_BUDGET_MS: f32 = 16.0;

/// EWMA time constant. ~0.7 s gives an effective window of roughly 2 s.
const TAU_S: f64 = 0.7;

/// A burst must gather this many bytes before it is timed: a packet TRAIN
/// (~11 MSS), not a pair.
///
/// Timing one segment measures the *last hop's* line rate, a segment coming
/// off a gigabit NIC always reads gigabit whatever actually fed it. Requiring
/// a train bounds the error from residual buffering to roughly `1 + gap/T`
/// where `T = MIN_BURST_BYTES/rate`: at 1 Mbit/s, T is ~131ms so the error is
/// a few percent; at 1 Gbit/s the bound is meaningless, but the link is
/// already fast so it decides nothing. The slower the true link, the tighter
/// the guarantee.
pub(crate) const MIN_BURST_BYTES: u64 = 16 * 1024;

/// Minimum elapsed time for a completed burst to be trusted.
///
/// Below this we are timing syscall/wakeup overhead, not the wire, AND (the
/// bug this bound used to miss at 100 µs) a kernel socket buffer or an
/// in-process carrier (the SSH tunnel's mpsc channel) can hand a whole
/// backlog to one `poll_read` in well under a millisecond: that backlog was
/// genuinely queued, not delivered, but timing it over a sub-millisecond
/// interval reads it as multi-gigabit regardless of the real link. Several
/// milliseconds is long enough that a kernel/tunnel handoff (microseconds)
/// cannot pass for it, while still being far shorter than any real stall this
/// type needs to see through.
pub(crate) const MIN_BURST_S: f64 = 2e-3;

/// Reject a completed sample above this rate as a measurement artifact rather
/// than fold it into the window: nothing this client is ever plugged into
/// legitimately delivers more than this over the interface being measured, so
/// a "sample" past it is backlog draining, not the wire, and folding it in
/// would let one bad reading pin the ladder at High for up to `2*LINK_WINDOW`
/// (see [`AutoTuner::record_link`]). [`MIN_BURST_S`] already filters most of
/// these; this is the backstop for the ones that still clear it (a large
/// enough backlog can span a few milliseconds and still be absurd).
const PLAUSIBLE_CEILING_BPS: f64 = 2e9;

/// Abandon a burst that has not gathered [`MIN_BURST_BYTES`] within this long,
/// so an idle desktop can't slowly accrue traffic into a fake sample.
const MAX_BURST_S: f64 = 4.0;

/// How long a link-capacity sample stays eligible for the rotating max
/// (see [`AutoTuner::record_link`]).
const LINK_WINDOW: Duration = Duration::from_secs(5);

/// Nominal tier boundaries (PRD/09 §3.2), named so the hysteresis math in
/// [`Tier::from_link`] stays legible.
const HIGH_BPS: f64 = 20e6;
const MEDIUM_BPS: f64 = 5e6;
const LOWISH_BPS: f64 = 1e6;

/// Falling back below a boundary requires dropping under this fraction of
/// it, so a link oscillating right at the nominal value does not flap the
/// tier every sample: clearing the boundary upgrades, but only a genuine
/// drop below 0.8x of it downgrades back.
const DOWNGRADE_HYSTERESIS: f64 = 0.8;

/// Relief (see [`AutoTuner::observe_at`]) only ever engages when the link is
/// demonstrably fast enough that `decode_ms` measuring the CPU rather than
/// the wire is a safe assumption (PRD/09 §3.2, and the module doc on
/// `decode_ms`). `decode_rect` awaits socket reads, so on anything slower,
/// `decode_ms` is mostly telling you the LINK is slow, and reducing
/// compression in response is backwards. This threshold coincides with the
/// High tier's nominal boundary: relief is a High-tier-only behaviour.
const RELIEF_MIN_CAPACITY_BPS: f64 = HIGH_BPS;

/// Relief releases once `decode_ms` falls back under this fraction of
/// [`FRAME_BUDGET_MS`], not the instant it dips under the budget itself, so a
/// decode time hovering right at the budget does not flicker relief on and
/// off every sample.
const RELIEF_OFF_RATIO: f32 = 0.75;

/// Floor for the compression level the automatic ladder may ask for.
///
/// Tight compression level 0 does not mean "a bit less zlib", it means **no
/// zlib at all**: the server ships the basic-compression sub-encodings raw.
/// Measured against TightVNC on a 2880x1800 desktop that is a 5-10x increase
/// in payload, which is never a trade worth making to save the small amount of
/// client CPU that inflate costs.
///
/// Without this floor, relief on the High tier computed
/// `1u8.saturating_sub(2) == 0` and latched there permanently, via a feedback
/// loop that is easy to miss: relief triggers on `decode_ms`, `decode_rect`
/// awaits socket reads (see [`RELIEF_MIN_CAPACITY_BPS`]), and uncompressed
/// rects take LONGER to read off the wire. So the relief that was supposed to
/// bring `decode_ms` down pushed it up, which kept relief engaged, which kept
/// compression at 0. Observed end state on a 82 Mbit/s link: a steady
/// 9.9 MB/s per session, saturating both the link and the server's encoder,
/// which starves every other client connected to that server.
const MIN_AUTO_COMPRESSION: u8 = 1;

/// Above this server response time, the SERVER is the constraint and the
/// ladder must stop climbing, whatever the link can carry.
///
/// [`Tier::from_link`] chooses purely on measured link capacity, and its doc
/// comment argues correctly that RTT is not capacity. That reasoning holds for
/// ESTIMATING capacity and is incomplete as a control loop: it has no term for
/// what the chosen tier costs, so on a fast link in front of a slow server it
/// climbs to High and stays there while interactivity collapses.
///
/// Paired measurement against a real TightVNC-family server at 2880x1800 on an
/// 82 Mbit/s link, alternating 30 s arms so remote screen activity could not
/// drift between them, four rounds:
///
/// | tier   | duty cycle | throughput   | server response |
/// |--------|-----------|--------------|-----------------|
/// | High   | 42.7-43.2% | 36.3-36.5 Mbit/s | 426-434 ms  |
/// | Medium | 17.7-28.4% | 10.5-17.1 Mbit/s | 18-20 ms (quiet rounds) |
///
/// High buys about twice the bandwidth and costs about twenty times the round
/// trip. No user wants that trade, so cap the ladder once the server is
/// visibly struggling. 100 ms is chosen to sit far above Medium's healthy
/// 18-20 ms (so a well-behaved server is never capped) and far below High's
/// 426 ms (so a struggling one always is).
const SERVER_LATENCY_BUDGET_MS: f32 = 100.0;

/// Release threshold for the cap, well under [`SERVER_LATENCY_BUDGET_MS`] so a
/// server hovering near the budget does not toggle the cap every tick. Same
/// asymmetric-hysteresis reasoning as [`RELIEF_OFF_RATIO`].
const SERVER_LATENCY_RELEASE_MS: f32 = 60.0;

/// How long a tier stays penalised after it provoked the latency cap.
///
/// Without this the cap limit-cycles, because the release criterion is
/// measured in the state the cap itself created. Measured operating points on
/// the server that motivated the cap: 426 to 434 ms at High, 18 to 20 ms at
/// Medium. So the moment the cap drops the ladder to Medium the very next
/// sample reads 19 ms, the cap releases, `from_link` sees a fast link and
/// climbs straight back to High, and latency returns to 430 ms. With
/// [`SUSTAIN_UP`] at 2 s and [`COOLDOWN_UP`] at 5 s that is a visible flap every
/// 12 to 16 seconds, forever.
///
/// No hysteresis BAND can fix this: the two operating points are 19 ms and
/// 430 ms, and any threshold between them is stable under one tier and
/// unstable under the other, which is the definition of a limit cycle. What is
/// needed is a memory of "we tried that and it was bad" that survives the
/// improvement its own remedy produced.
///
/// Two minutes is chosen so the bad state is a small fraction of the time
/// (roughly 7 s to re-probe against 120 s of good behaviour, about 5%) while
/// still re-checking often enough to pick up a genuine improvement, for
/// instance the remote user closing whatever was repainting the screen.
const LATENCY_PENALTY: Duration = Duration::from_secs(120);

/// The best tier the ladder may choose while the latency cap is engaged.
///
/// Medium, not lower: the measurement above shows Medium already restores an
/// 18-20 ms round trip on the server that provoked the cap, so dropping
/// further would sacrifice picture quality for latency that has already been
/// recovered.
const LATENCY_CAP_TIER: Tier = Tier::Medium;

/// Time constant for the duty-cycle average, deliberately much longer than
/// [`TAU_S`].
///
/// Duty cycle is the one input that legitimately spends whole seconds pinned
/// at 1.0 without anything being wrong: dragging a window, scrolling a long
/// page, or any other burst of real work does it. What distinguishes the
/// condition worth acting on is that it does not stop. Three seconds gives an
/// effective window of roughly eight, so a single busy tick moves the average
/// by about a quarter of the way and it takes just under four seconds of
/// near-total saturation to cross [`DUTY_BUDGET`] from an idle baseline. That
/// is the shortest interval over which "the session is saturated" is a
/// statement about the session rather than about one thing the user did.
const DUTY_TAU_S: f64 = 3.0;

/// Above this fraction of the tick spent inside FramebufferUpdate handling,
/// the CLIENT is the constraint and the ladder must stop climbing, whatever
/// the link can carry.
///
/// This is the live client-side brake. Every other one is structurally dead on
/// the workload that needs it most. `rtt_ms` is not read at all (see
/// [`AutoTuner::observe`]). `decode_ms` measures almost nothing under video,
/// because JPEG and H.264 rects are passed through undecoded by this crate and
/// decoded in the webview, so the signal collapses toward zero on exactly the
/// content that is drowning the session. And the
/// [`SERVER_LATENCY_BUDGET_MS`] cap can only fire from update-pipeline round
/// trips, which the run loop cannot produce at all on a server that supports
/// Fence or ContinuousUpdates, which is most modern servers. Duty cycle is
/// measured locally, every tick, on every server, whatever the encoding.
///
/// 70% is chosen conservatively and it is a starting value picked by argument,
/// not a measured one. Two things bound it. The paired measurement recorded
/// under [`SERVER_LATENCY_BUDGET_MS`] found 42.7 to 43.2% duty at the High
/// tier on a server that was visibly struggling, and 17.7 to 28.4% at Medium
/// on an ordinary desktop, so anything at or under about 45% would fire on
/// sessions that are merely busy. At the other end, a client spending seven of
/// every ten milliseconds inside update handling has almost nothing left for
/// input, rendering or the rest of the select loop, which is the unusable
/// state this brake exists to catch, and under video the real figure sits near
/// 1.0 rather than near the threshold, so a wide margin costs no sensitivity
/// where it matters. Revisit it against a measured video session.
const DUTY_BUDGET: f32 = 0.70;

/// Release threshold for the duty cap, well under [`DUTY_BUDGET`] so a session
/// hovering near the budget does not toggle the cap every tick. Same
/// asymmetric-hysteresis reasoning as [`SERVER_LATENCY_RELEASE_MS`], and 50%
/// still sits above the 28% measured on a busy but healthy desktop, so a
/// session that genuinely recovered releases rather than sitting capped.
const DUTY_RELEASE: f32 = 0.50;

/// How long the duty cap holds after the reading that provoked it.
///
/// Exactly the limit cycle [`LATENCY_PENALTY`] describes, in the rate domain:
/// the cap's own remedy (pacing the updates) is what brings the duty cycle
/// down, so the release criterion is measured in the state the cap created.
/// Without a memory the cap would release the moment pacing worked, the flood
/// would resume, and ContinuousUpdates would be toggled on and off every few
/// seconds forever.
///
/// One minute rather than [`LATENCY_PENALTY`]'s two. The thing the latency cap
/// remembers is a property of the machine at the other end and will still be
/// true in two minutes. The thing this one remembers is a video clip or a
/// window animation, which is transient by nature, so re-probing sooner
/// recovers the unpaced state sooner and costs about seven seconds of flood
/// per minute, roughly a tenth of the time, against a permanently paced
/// session.
const DUTY_PENALTY: Duration = Duration::from_secs(60);

/// The best tier the ladder may choose while the duty cap is engaged.
///
/// Medium, the same rung [`LATENCY_CAP_TIER`] uses, and for a stronger reason
/// here: a high duty cycle is a RATE problem, and the ladder only moves bytes
/// per update, so capping it is the secondary measure and
/// [`AutoTuner::wants_paced_updates`] is the one that actually addresses the
/// condition. Capping exists mainly to stop the ladder doing the opposite of
/// what is needed, which is what it did before: on a fast link the burst
/// sampler measures a genuinely fast wire during video, so the ladder climbed
/// to High, the most expensive operating point it has, a few seconds after the
/// video started.
const DUTY_CAP_TIER: Tier = Tier::Medium;

/// Duty at which the cap drops a second rung, to [`DUTY_DEEP_CAP_TIER`].
///
/// Medium alone was not enough, and this is measured rather than reasoned. On
/// a 1920x1080 Windows desktop playing a YouTube video, the duty cycle sat
/// between 0.72 and 0.99 with the cap already holding the ladder at Medium,
/// and a right-click menu took 1359 ms to appear. Forced to Low by hand, on
/// the same video: duty 0.44 to 0.55, and the menu appeared in 508 ms. So
/// there IS a rung below Medium that buys back interactivity, and the comment
/// that used to sit here, that dropping below Medium trades picture quality
/// against a problem it cannot fix, was wrong.
///
/// Above 0.85 the session is spending almost every millisecond inside update
/// handling and has nothing left for the person driving it. Below that, the
/// Medium cap plus pacing is the gentler answer and keeps the picture.
const DUTY_DEEP_BUDGET: f32 = 0.85;

/// Release threshold for the deep rung, mirroring [`DUTY_RELEASE`]'s job for
/// the first one: well under the engage threshold so a session hovering at the
/// budget does not step up and down between Medium and Low.
const DUTY_DEEP_RELEASE: f32 = 0.65;

/// Where the deep rung caps. Low is jpeg quality 2, which measured 4.6 MB/s
/// against Medium's 6.4 on the same video: fewer and smaller tiles, which is
/// what both the server's encoder and this client's decoder are drowning in.
const DUTY_DEEP_CAP_TIER: Tier = Tier::Low;

/// The duty cap only engages when the link has also been measured at or above
/// this rate.
///
/// A high duty cycle on its own does not say WHAT is saturating: a slow link
/// and a slow encoder both leave the client parked inside an update. The
/// documentation on `SessionStats::server_duty_cycle` prescribes the pairing
/// directly: high duty with high throughput is a loaded link, high duty with
/// low throughput is a struggling server. A struggling server is the
/// Raspberry Pi case this crate has always refused to punish, and pacing it
/// would slow it down further for nothing.
///
/// The Medium boundary is the right place to draw the line, because below it
/// the ladder's own capacity term is already walking the session down and a
/// cap at Medium would be a no-op anyway. Note that until a burst has ever
/// completed, [`AutoTuner::capacity_bps`] reports the seeded 10 Mbit/s, so an
/// unmeasured link counts as fast enough: the brake stays armed on a session
/// so continuously saturated that the socket never goes empty long enough for
/// [`LinkMeter`] to open a burst, which is precisely the session that needs
/// it.
const DUTY_MIN_CAPACITY_BPS: f64 = MEDIUM_BPS;

/// Stall-anchored burst sampler (BBR's delivery-rate model, applied to a
/// single TCP read side).
///
/// Soundness argument: if the socket was observed EMPTY at t0, and B bytes
/// have been handed to us by t1, then all B bytes crossed the wire within
/// `[t0, t1]`, so the link carried at least `B / (t1 - t0)`. That is a valid
/// LOWER BOUND on capacity regardless of how slow the server's encoder is,
/// because a slow link cannot physically deliver a fast burst.
///
/// There is deliberately NO stall-classification heuristic here: at 1 Mbit/s
/// an inter-segment gap (~12 ms) and a Raspberry Pi encode stall (~30 ms) are
/// the same order of magnitude, so no threshold reliably tells one from the
/// other. A burst that straddles a server stall just reports a smaller
/// number and loses to the windowed max (see [`AutoTuner::record_link`]);
/// it is never wrong, only less tight.
///
/// Two further bounds keep the anchor itself honest against backlog, not
/// stalls: a completed burst must SPAN at least [`MIN_BURST_S`] of wall
/// clock, so a kernel socket buffer or an in-process carrier (the SSH
/// tunnel's mpsc channel) handing a whole backlog to one read cannot read as
/// an instantaneous, arbitrarily fast transfer; and any sample that still
/// clears that bar but comes out above [`PLAUSIBLE_CEILING_BPS`] is dropped
/// as a measurement artifact rather than folded into the window. Neither
/// bound can make a genuinely slow link look fast: both only ever throw a
/// sample away, never inflate one.
#[derive(Debug, Default)]
pub(crate) struct LinkMeter {
    /// The socket has been observed empty (a `Poll::Pending`) since the last
    /// completed burst.
    drained: bool,
    /// When the current burst started, if one is open.
    started: Option<Instant>,
    /// Bytes accumulated in the current burst.
    bytes: u64,
}

impl LinkMeter {
    /// Record that a poll found the socket empty. Must NOT end a burst in
    /// progress: on a genuinely slow link the socket goes empty between
    /// every segment, so ending bursts on stall would make slow links
    /// unmeasurable, the exact opposite of this type's purpose.
    pub(crate) fn stalled(&mut self) {
        self.drained = true;
    }

    /// Record `n` bytes delivered at `now`. Returns a completed sample in
    /// bits/sec, if this delivery completed one.
    pub(crate) fn received(&mut self, now: Instant, n: usize) -> Option<f64> {
        if n == 0 {
            return None;
        }
        if self.started.is_none() {
            if !self.drained {
                // No burst running and the socket was never observed empty:
                // there is nothing to anchor a start time to.
                return None;
            }
            // The bytes that just ENDED the stall are not counted: they had
            // already queued while we were decoding, and crediting them to an
            // interval they did not cross the wire in is exactly how a slow
            // link reads as gigabit.
            self.drained = false;
            self.started = Some(now);
            self.bytes = 0;
            return None;
        }

        let started = self.started.expect("checked above");
        self.bytes += n as u64;

        // Computed BEFORE the byte-threshold check (and used by it): a
        // delivery that happens to cross MIN_BURST_BYTES after the burst has
        // sat open for MAX_BURST_S must still be abandoned. It used to only
        // be checked in the branch below, so a burst that lingered under
        // threshold for 30 s and then finally crossed it on one delivery
        // completed anyway, timed over the whole 30 s, reading a gigabit LAN
        // as ~5 kbit/s.
        let elapsed = now.saturating_duration_since(started).as_secs_f64();
        if elapsed >= MAX_BURST_S {
            // This burst has been open too long: an idle desktop trickling
            // bytes must not slowly accrue into a fake sample, however this
            // particular delivery happened to land relative to the byte
            // threshold. Start over; a fresh stall is required to open the
            // next one.
            self.started = None;
            self.bytes = 0;
            self.drained = false;
            return None;
        }

        if self.bytes < MIN_BURST_BYTES {
            return None;
        }

        if elapsed < MIN_BURST_S {
            // Too little wall-clock time has passed to trust either the
            // clock or the sample: see `MIN_BURST_S`'s doc for why this also
            // guards against backlog (kernel buffer / SSH tunnel mpsc)
            // draining in a fraction of a millisecond. Keep accumulating.
            return None;
        }

        let bps = self.bytes as f64 * 8.0 / elapsed;
        if bps > PLAUSIBLE_CEILING_BPS {
            // Implausible for any real last-hop this client measures:
            // backlog draining, not the wire. Treat it like a burst that
            // never happened rather than fold it into the window; a fresh
            // stall is required to open the next one.
            self.started = None;
            self.bytes = 0;
            self.drained = false;
            return None;
        }
        // Reset so the next burst also starts from a known-empty socket.
        self.started = None;
        self.bytes = 0;
        self.drained = false;
        Some(bps)
    }
}

/// Resolve a protocol neutral preset into the RFB knobs it means.
///
/// An extension trait because [`QualityPreset`] now lives in `remote-core`
/// while [`QualitySettings`] stays here, so an inherent method cannot span the
/// two (PRDRDP/02 §2.2.1). Every call site keeps its old spelling,
/// `preset.settings()`, by importing this.
pub trait QualityResolve {
    fn settings(&self) -> QualitySettings;
}

impl QualityResolve for QualityPreset {
    fn settings(&self) -> QualitySettings {
        match self {
            // Auto starts at Medium and adapts (see quality::AutoTuner).
            QualityPreset::Auto | QualityPreset::Medium => QualitySettings {
                jpeg_quality: 6,
                compression: 3,
                pixel_format: ColorDepth::Full,
                allow_jpeg: true,
                allow_h264: true,
                grayscale_levels: None,
            },
            QualityPreset::High => QualitySettings {
                jpeg_quality: 9,
                compression: 1,
                pixel_format: ColorDepth::Full,
                allow_jpeg: true,
                allow_h264: false,
                grayscale_levels: None,
            },
            QualityPreset::Low => QualitySettings {
                jpeg_quality: 2,
                compression: 7,
                pixel_format: ColorDepth::Palette256,
                allow_jpeg: true,
                allow_h264: true,
                grayscale_levels: None,
            },
            QualityPreset::BlackAndWhite => QualitySettings {
                jpeg_quality: 0,
                compression: 9,
                // Rides the SAME 8-bit palette wire format as `Low` (see
                // `connection::pixel_format_for`): requesting full 32bpp true
                // colour here used to make this the single MOST expensive
                // preset on the wire, despite being the "survive a bad link"
                // choice. The server's colour map threads through the exact
                // path `Low` already uses; the client-side shader still does
                // the black-and-white quantisation via `grayscale_levels`.
                pixel_format: ColorDepth::Grayscale,
                // JPEG on top of an already colour-reduced, near-flat image
                // buys nothing: zlib/ZRLE over low-entropy palette indices
                // compresses harder than re-encoding it as a lossy
                // photographic format would.
                allow_jpeg: false,
                allow_h264: false,
                grayscale_levels: Some(2),
            },
        }
    }
}

/// Resolve a preset to concrete protocol knobs (Auto resolves to its
/// starting point, Medium).
pub fn settings_for(preset: QualityPreset) -> QualitySettings {
    preset.settings()
}

/// Build the SetEncodings list for the given settings + server capabilities,
/// in preference order, followed by the pseudo-encodings the client always
/// wants, plus the JPEG-quality and compression-level pseudo-encodings.
pub fn encodings_for(settings: &QualitySettings, caps: &ServerCapabilities) -> Vec<i32> {
    let mut v = Vec::with_capacity(24);

    // Real encodings, most preferred first.
    v.push(encoding::TIGHT);
    if settings.allow_h264 && caps.supports_h264 {
        v.push(encoding::OPEN_H264);
    }
    v.push(encoding::ZRLE);
    v.push(encoding::COPY_RECT);
    v.push(encoding::HEXTILE);
    v.push(encoding::ZLIB);
    v.push(encoding::RAW);

    // Pseudo-encodings we always advertise.
    v.extend_from_slice(&[
        encoding::PSEUDO_LAST_RECT,
        encoding::PSEUDO_DESKTOP_NAME,
        encoding::PSEUDO_EXTENDED_DESKTOP_SIZE,
        encoding::PSEUDO_CURSOR,
        encoding::PSEUDO_X_CURSOR,
        encoding::PSEUDO_CURSOR_WITH_ALPHA,
        encoding::PSEUDO_FENCE,
        encoding::PSEUDO_CONTINUOUS_UPDATES,
        encoding::PSEUDO_EXTENDED_MOUSE_BUTTONS,
        encoding::PSEUDO_QEMU_EXT_KEY_EVENT,
        encoding::PSEUDO_QEMU_LED_STATE,
        encoding::PSEUDO_EXTENDED_CLIPBOARD,
    ]);

    if settings.allow_jpeg {
        v.push(encoding::jpeg_quality(settings.jpeg_quality.min(9)));
    }
    v.push(encoding::compression_level(settings.compression.min(9)));
    v
}

// ---------------------------------------------------------------------------
// Tier ladder (PRD/09 §3.2)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tier {
    High,
    Medium,
    /// "Low-ish": JPEG q4, 256 colours.
    LowIsh,
    /// Floor: JPEG q2, 64 colours, high compression.
    Low,
}

impl Tier {
    /// `link_bps` is a LOWER BOUND on link capacity from stall-anchored burst
    /// sampling (see [`LinkMeter`]), not achieved throughput: it is what the
    /// link proved it could carry during a burst, never contaminated by how
    /// slowly the server encoded between bursts.
    ///
    /// RTT is deliberately not consulted. RTT is not capacity: a 1 Mbit/s DSL
    /// line has a low RTT and a 100 Mbit/s satellite link has a high one. Our
    /// own fence reply, the only way we obtain RTT, queues behind framebuffer
    /// data on the same TCP stream, so it measures queue depth plus server
    /// responsiveness, which is the very confound this sampling scheme exists
    /// to remove. A "use RTT when available" rule would also split the client
    /// into two algorithms where the untested path is the one most deployed
    /// servers (libvncserver, x11vnc, TightVNC, Vino) actually take.
    ///
    /// `current` is the tier the session is running at now, consulted only
    /// for directional hysteresis (see [`DOWNGRADE_HYSTERESIS`]): clearing a
    /// boundary upgrades into the tier above it, but falling back below that
    /// SAME boundary only downgrades once the value drops under 0.8x of it.
    /// Without this, a link sampled right at a boundary (a real link, e.g. a
    /// 20 Mbit/s cap measured as 19.9 then 20.1) would re-evaluate to a
    /// different tier every sample; the sustain requirement alone does not
    /// prevent this, because each flip restarts holding the SAME desired
    /// point, which re-satisfies sustain repeatedly.
    fn from_link(link_bps: f64, current: Tier) -> Self {
        // Each boundary's lenient (downgrade) threshold applies ONLY when
        // `current` is the tier immediately above that specific boundary,
        // i.e. the session is actually resting at that edge right now. A
        // boundary two tiers below `current` gets no leniency: there is no
        // oscillation to guard against there, and a link that has genuinely
        // collapsed several tiers at once must not be slowed down reaching
        // the bottom by hysteresis meant for a different edge.
        let high_th = if current == Tier::High {
            HIGH_BPS * DOWNGRADE_HYSTERESIS
        } else {
            HIGH_BPS
        };
        if link_bps > high_th {
            return Tier::High;
        }
        let medium_th = if current == Tier::Medium {
            MEDIUM_BPS * DOWNGRADE_HYSTERESIS
        } else {
            MEDIUM_BPS
        };
        if link_bps > medium_th {
            return Tier::Medium;
        }
        let lowish_th = if current == Tier::LowIsh {
            LOWISH_BPS * DOWNGRADE_HYSTERESIS
        } else {
            LOWISH_BPS
        };
        if link_bps > lowish_th {
            return Tier::LowIsh;
        }
        Tier::Low
    }

    /// The sample that would downgrade AWAY from this tier (the hysteresis
    /// floor below the boundary this tier sits above), or `0.0` for `Low`,
    /// which has nowhere further to fall.
    ///
    /// Used by the fast-downgrade path in [`AutoTuner::observe_at`]: the
    /// windowed max is a max over two [`LINK_WINDOW`]s, so on its own a
    /// single stale fast sample can rule for up to `2*LINK_WINDOW` after the
    /// link has genuinely dropped. A fresh sample that already reads below
    /// the CURRENT tier's own downgrade floor is trusted directly instead of
    /// waiting for that stale sample to age out of the window.
    fn downgrade_threshold_bps(self) -> f64 {
        match self {
            Tier::High => HIGH_BPS * DOWNGRADE_HYSTERESIS,
            Tier::Medium => MEDIUM_BPS * DOWNGRADE_HYSTERESIS,
            Tier::LowIsh => LOWISH_BPS * DOWNGRADE_HYSTERESIS,
            Tier::Low => 0.0,
        }
    }

    /// Rank on the ladder, 0 being the best picture. Only used for `cap_at`;
    /// the enum deliberately does not derive `Ord`, because "greater tier" is
    /// ambiguous when the variants are ordered best-first.
    fn rank(self) -> u8 {
        match self {
            Tier::High => 0,
            Tier::Medium => 1,
            Tier::LowIsh => 2,
            Tier::Low => 3,
        }
    }

    /// This tier, or `limit` if this one is better than `limit` allows.
    /// Never RAISES the tier: a link that already warrants Low stays at Low
    /// when the server-latency cap says "no better than Medium".
    fn cap_at(self, limit: Tier) -> Tier {
        if self.rank() < limit.rank() {
            limit
        } else {
            self
        }
    }

    /// The automatic ladder moves JPEG quality and compression ONLY, never the
    /// pixel format.
    ///
    /// The lower two tiers used to drop to 256 and then 64 colours, and both
    /// of the things that makes a machine do are ones a user reads as a broken
    /// picture rather than as an adaptation. Posterising a photographic desktop
    /// to 64 colours is drastic and instantly visible, and worse, changing the
    /// format mid-session forces the full-screen redraw documented in
    /// `run_loop::apply_quality`. On a LAN with a server that encodes slowly
    /// (a Raspberry Pi is the standard example) the throughput estimate reads
    /// low even though the link is idle, so the ladder walked all the way down
    /// and the session ended up posterised AND repainting in waves, with the
    /// user moving the mouse around to force the stale regions to redraw.
    ///
    /// Colour-depth reduction still exists, as the explicit `Low` and
    /// `BlackAndWhite` presets. That is the point: it is a big enough change
    /// to be worth choosing, and choosing it is not the same as having it
    /// applied on your behalf by a guess about the link. JPEG quality and
    /// compression give Auto the bandwidth range it needs and need no format
    /// change, so nothing has to be redrawn to apply them.
    fn settings(self) -> QualitySettings {
        match self {
            // NOT `QualityPreset::High.settings()`: the manual High preset
            // disables H.264 (a deliberate choice for the "I picked this
            // explicitly" preset), but Auto's ladder must only ever trade off
            // quality/compression, never the codec. Reusing the manual
            // preset here made Auto silently toggle H.264 on and off every
            // time it crossed the 20 Mbit/s boundary, each toggle costing the
            // decoder a restart and a keyframe.
            Tier::High => QualitySettings {
                jpeg_quality: 9,
                compression: 1,
                pixel_format: ColorDepth::Full,
                allow_jpeg: true,
                allow_h264: true,
                grayscale_levels: None,
            },
            Tier::Medium => QualityPreset::Medium.settings(),
            Tier::LowIsh => QualitySettings {
                jpeg_quality: 4,
                compression: 6,
                pixel_format: ColorDepth::Full,
                allow_jpeg: true,
                allow_h264: true,
                grayscale_levels: None,
            },
            Tier::Low => QualitySettings {
                // TigerVNC's entire automatic range is q6-q8, precisely
                // because its link estimator is untrustworthy. Ours is
                // better but not perfect, and q2 is a setting a user should
                // have to choose deliberately, the identical argument already
                // applied above to colour depth: Auto's floor stops one notch
                // short of the explicit `Low`/`BlackAndWhite` presets.
                jpeg_quality: 3,
                compression: 9,
                // The bottom rung, and the ONLY automatic tier that reduces
                // colour. Below ~1 Mbit/s the 4x saving of 8bpp over 32bpp is
                // worth more than the colours, which is the trade every mature
                // client makes down here. It was briefly removed while a
                // quality inversion elsewhere was being misdiagnosed as
                // format-switch corruption; the inversion was the real cause,
                // and taking a genuine adaptation away from genuinely bad
                // links along with it was the wrong call.
                pixel_format: ColorDepth::Palette256,
                allow_jpeg: true,
                allow_h264: true,
                grayscale_levels: None,
            },
        }
    }

    fn preset(self) -> QualityPreset {
        match self {
            Tier::High => QualityPreset::High,
            Tier::Medium => QualityPreset::Medium,
            Tier::LowIsh | Tier::Low => QualityPreset::Low,
        }
    }
}

// ---------------------------------------------------------------------------
// AutoTuner
// ---------------------------------------------------------------------------

/// Desired operating point: a tier plus whether decode-time relief
/// (reduced compression) is active.
type Desired = (Tier, bool);

/// The wire settings an operating point resolves to.
///
/// The mapping is deliberately many-to-one, which is why this is a function
/// rather than something inlined at the one place that used it: see
/// [`AutoTuner::recommended`] for what that costs when it is not noticed.
fn resolve(tier: Tier, relief: bool) -> QualitySettings {
    let mut s = tier.settings();
    if relief {
        s.compression = s.compression.saturating_sub(2).max(MIN_AUTO_COMPRESSION);
    }
    s
}

#[derive(Debug)]
struct Shared {
    /// Tier the session is currently running at (last taken recommendation).
    current: Tier,
    /// Whether the taken recommendation included compression relief.
    relief_applied: bool,
    /// A desired point differing from current, and since when it has held.
    candidate: Option<(Tier, bool, Instant)>,
    /// When the last recommendation was taken.
    last_switch: Option<Instant>,
    /// Switch that passed hysteresis and awaits `recommended()`.
    ready: Option<Desired>,
    /// Whether the server-latency cap is currently holding the ladder down.
    /// See [`SERVER_LATENCY_BUDGET_MS`].
    latency_capped: bool,
    /// Until when the ladder stays capped REGARDLESS of the current reading,
    /// because a better tier already provoked the cap once. See
    /// [`LATENCY_PENALTY`]. This is what stops the cap limit-cycling on its
    /// own success.
    latency_penalty_until: Option<Instant>,
    /// Whether the duty-cycle cap is currently holding the ladder down.
    /// See [`DUTY_BUDGET`].
    duty_capped: bool,
    /// Whether the cap has dropped its second rung. See [`DUTY_DEEP_BUDGET`].
    duty_deep_capped: bool,
    /// The duty cap's equivalent of `latency_penalty_until`. See
    /// [`DUTY_PENALTY`].
    duty_penalty_until: Option<Instant>,
    /// What [`AutoTuner::wants_paced_updates`] reports. Stored rather than
    /// recomputed on read so the answer cannot depend on when the run loop
    /// happens to ask: it is a decision made once per `observe`, on the same
    /// clock as everything else here, which also keeps it deterministic under
    /// `observe_at` in tests.
    paced: bool,
}

/// Adaptive quality tuner for the Auto preset (PRD/09 §3).
///
/// Feed it measurements via [`AutoTuner::observe`]; poll
/// [`AutoTuner::recommended`] for a settings change. Taking a recommendation
/// is recorded, so the same switch is never returned twice.
#[derive(Debug)]
pub struct AutoTuner {
    /// Highest link-capacity sample seen in the current [`LINK_WINDOW`].
    link_cur_bps: f64,
    /// Highest sample from the PREVIOUS window, kept so a slow window right
    /// after a fast one does not instantly forget the fast sample.
    link_prev_bps: f64,
    /// When the current window started. `None` means no sample has arrived
    /// yet, windows rotate only when a sample ARRIVES, never on a timer, a
    /// quiet session keeps its estimate because silence is not evidence of
    /// slowness.
    link_window_start: Option<Instant>,
    decode_ms: f32,
    /// Decaying average of the fraction of each tick spent inside a
    /// FramebufferUpdate. See [`DUTY_BUDGET`] and [`DUTY_TAU_S`].
    duty: f32,
    last_observe: Option<Instant>,
    /// Whether any window has ever carried enough traffic to measure capacity.
    /// Until one does, the seeded starting tier stands.
    have_real_sample: bool,
    shared: Mutex<Shared>,
}

impl Default for AutoTuner {
    fn default() -> Self {
        Self::new()
    }
}

impl AutoTuner {
    pub fn new() -> Self {
        Self {
            // Seed inside the Medium band so we do not recommend a change
            // before real measurements arrive (Auto starts at Medium).
            link_cur_bps: 10e6,
            link_prev_bps: 0.0,
            link_window_start: None,
            decode_ms: 5.0,
            // A session starts idle, so the duty average starts at zero. Note
            // that 0.0 is a MEANINGFUL reading here, unlike `decode_ms` where
            // it means "not measured": an idle desktop genuinely spends none
            // of its tick inside an update. That also makes the unmeasured
            // case fail safe, since a caller with nothing to report passes
            // 0.0 and the brake stays disengaged.
            duty: 0.0,
            last_observe: None,
            have_real_sample: false,
            shared: Mutex::new(Shared {
                current: Tier::Medium,
                relief_applied: false,
                candidate: None,
                last_switch: None,
                ready: None,
                latency_capped: false,
                latency_penalty_until: None,
                duty_capped: false,
                duty_deep_capped: false,
                duty_penalty_until: None,
                paced: false,
            }),
        }
    }

    /// The capacity estimate the ladder decides on: the larger of the current
    /// and previous window's maxima. Every sample is a lower bound, so the
    /// correct aggregator is MAX, the tightest bound is the largest; an
    /// average would be biased low by construction.
    fn capacity_bps(&self) -> f64 {
        self.link_cur_bps.max(self.link_prev_bps)
    }

    /// Fold one completed [`LinkMeter`] sample into the two-window rotating
    /// max. Windows rotate only when a sample ARRIVES, never on a timer.
    fn record_link(&mut self, now: Instant, bps: f64) {
        match self.link_window_start {
            None => {
                self.link_window_start = Some(now);
                self.link_cur_bps = bps;
            }
            Some(start) => {
                let age = now.saturating_duration_since(start);
                if age >= LINK_WINDOW * 2 {
                    // Both windows are stale: nothing carries forward.
                    self.link_prev_bps = 0.0;
                    self.link_cur_bps = bps;
                    self.link_window_start = Some(now);
                } else if age >= LINK_WINDOW {
                    // Rotate: the current window becomes the previous one.
                    self.link_prev_bps = self.link_cur_bps;
                    self.link_cur_bps = bps;
                    self.link_window_start = Some(now);
                } else {
                    self.link_cur_bps = self.link_cur_bps.max(bps);
                }
            }
        }
    }

    /// Record one measurement tick: a completed link-capacity sample from
    /// [`LinkMeter`] (or `None` if nothing loaded the link this tick), decode
    /// time of the last update, server response time, and the fraction of the
    /// tick spent inside FramebufferUpdate handling. A non-positive
    /// `decode_ms` is treated as "no sample".
    ///
    /// `server_latency_ms` is how long the SERVER is taking to answer, and it
    /// is used to stop the ladder climbing past what the server can actually
    /// serve rather than to estimate capacity (see [`Tier::from_link`]). Pass
    /// 0.0 when no measurement is available, which disables that cap.
    ///
    /// `duty_cycle` is `SessionStats::server_duty_cycle`, in 0.0 to 1.0. It is
    /// a separate input from `server_latency_ms` on purpose and neither is
    /// derived from the other: the latency cap asks whether the SERVER is
    /// keeping up and can only be measured on a minority of servers, while
    /// this asks whether WE are, and is measured locally on every session.
    /// Conflating them would also reintroduce the propagation-delay defect
    /// that `latency_cap_ignores_propagation_delay` exists to catch. 0.0 is a
    /// real reading (an idle desktop), not a "no sample" sentinel.
    ///
    /// `rtt_ms` is accepted and deliberately ignored. It has never been read:
    /// [`Tier::from_link`] argues at length why round trip time is not
    /// capacity, and nothing else here wants it. The parameter stays because
    /// the call site has it to hand and because dropping it would make the
    /// argument disappear along with the value, but there is no averaged RTT
    /// behind it any more. If a future control law wants one, it should say
    /// what question it is answering first.
    pub fn observe(
        &mut self,
        link_bps: Option<f64>,
        rtt_ms: f32,
        decode_ms: f32,
        server_latency_ms: f32,
        duty_cycle: f32,
    ) {
        self.observe_at(
            Instant::now(),
            link_bps,
            rtt_ms,
            decode_ms,
            server_latency_ms,
            duty_cycle,
        );
    }

    fn observe_at(
        &mut self,
        now: Instant,
        link_bps: Option<f64>,
        _rtt_ms: f32,
        decode_ms: f32,
        server_latency_ms: f32,
        duty_cycle: f32,
    ) {
        // A caller that has lost count can hand us something outside the unit
        // interval (the run loop clamps for its own reasons, but this type
        // must not depend on that), and a NaN would silently disable the brake
        // by making every comparison false, so pin it here.
        let duty_cycle = if duty_cycle.is_finite() {
            duty_cycle.clamp(0.0, 1.0)
        } else {
            0.0
        };
        match self.last_observe {
            Some(prev) => {
                let dt = now.saturating_duration_since(prev).as_secs_f64();
                if dt > 0.0 {
                    let a = 1.0 - (-dt / TAU_S).exp();
                    // Decode cost is meaningful on every sample.
                    if decode_ms > 0.0 {
                        self.decode_ms += (a as f32) * (decode_ms - self.decode_ms);
                    }
                    // Duty cycle gets its own, slower time constant: see
                    // `DUTY_TAU_S` for why a busy second must not be enough.
                    let ad = 1.0 - (-dt / DUTY_TAU_S).exp();
                    self.duty += (ad as f32) * (duty_cycle - self.duty);
                }
            }
            None => {
                // First sample: seed the decode average directly, but NOT the
                // duty average. The first tick of every session carries the
                // initial full-framebuffer transfer, so its duty cycle is
                // close to 1.0 on a perfectly healthy connection; seeding from
                // it would engage the brake on every session at connect and
                // hold it for a full `DUTY_PENALTY`. Leaving `duty` at its
                // zero start costs the same few seconds of convergence the
                // brake is designed around anyway.
                if decode_ms > 0.0 {
                    self.decode_ms = decode_ms;
                }
            }
        }
        self.last_observe = Some(now);

        // A completed burst is a LOWER BOUND on capacity (see [`LinkMeter`]),
        // so fold it into the windowed max. `None` is NOT a low reading, it
        // means nothing loaded the link this tick, not that the link is slow,
        // so the estimate must stand rather than decay toward zero.
        //
        // `fresh_sample` also feeds the fast-downgrade path below: it is only
        // `Some` on a tick that a real burst completed THIS call, never a
        // carried-forward window value.
        let mut fresh_sample: Option<f64> = None;
        if let Some(bps) = link_bps {
            if bps > 0.0 {
                self.record_link(now, bps);
                self.have_real_sample = true;
                fresh_sample = Some(bps);
            }
        }
        let windowed = self.capacity_bps();

        let mut sh = self.shared.lock();

        // Client flood brake, and the only one that works under video. Built
        // on the same control law as the server-latency cap: engage above a
        // budget, cap the ladder, and remember the engagement with a penalty
        // so the remedy's own success cannot release it (see `DUTY_PENALTY`).
        //
        // Deliberately evaluated BEFORE the `have_real_sample` gate below. A
        // session saturated hard enough never lets the socket go empty, so
        // `LinkMeter` never opens a burst and no capacity sample ever arrives:
        // gating the brake on one would disarm it in exactly the case it
        // exists for. Nothing here moves the ladder on its own, it only
        // decides how good a tier the ladder is allowed to pick.
        let link_fast_enough = windowed > DUTY_MIN_CAPACITY_BPS;
        // The brake engages on the AVERAGE, and only on the average.
        //
        // It used to have a second, faster path: a single saturated tick on
        // top of an average that was already loaded counted on its own, so
        // the brake engaged in about two seconds instead of four. It looked
        // like a strict improvement and it was not, and the reason is worth
        // writing down so it is not put back.
        //
        // The average's time constant is three seconds, so TWO SECONDS of
        // saturation carries it to about 0.49 -- and the fast path's floor
        // was 0.45. A person dragging a window, or scrolling a long page,
        // pins the duty cycle at nearly 1.0 for exactly that long, on a
        // perfectly healthy connection, and the brake would then hold the
        // session at a paced update rate for a MINUTE. The repository has a
        // test for that case, and it is right: a two second burst of real
        // work is not a flooded session.
        //
        // The slow time constant is the measured answer to the question
        // "how long is a burst", and it is the only thing standing between a
        // drag and a minute of degraded video. A fast path that fires on the
        // same signal cannot tell a burst from a stall, because they are the
        // same signal for the first two seconds.
        //
        // Making the tuner respond faster is a real goal, and it belongs on
        // the LADDER's side, where the delay actually is: the link window is
        // five seconds and a tier change waits for it. That is a different
        // measurement with a different answer, and it is where the work
        // belongs.
        let flooded = link_fast_enough
            && if sh.duty_capped {
                self.duty > DUTY_RELEASE
            } else {
                self.duty > DUTY_BUDGET
            };
        // Arm the penalty on EVERY rising edge, which is where this diverges
        // from the latency cap. That one only arms when the running tier was
        // better than the cap allows, because its remedy is the cap itself and
        // engaging at or below the cap tier teaches it nothing. This one's
        // real remedy is `wants_paced_updates`, which acts at every tier
        // including the cap tier, so an engagement at Medium is just as
        // informative as one at High and has to be remembered the same way. It
        // still cannot latch forever: a session that stays flooded never
        // produces another rising edge, so the penalty expires while
        // `duty_capped` carries the state instead.
        if flooded && !sh.duty_capped {
            sh.duty_penalty_until = Some(now + DUTY_PENALTY);
        }
        sh.duty_capped = flooded;
        // The second rung, on the same engage/release shape so it cannot
        // chatter between Medium and Low while duty hovers at the budget.
        sh.duty_deep_capped = link_fast_enough
            && if sh.duty_deep_capped {
                self.duty > DUTY_DEEP_RELEASE
            } else {
                self.duty > DUTY_DEEP_BUDGET
            };
        let duty_penalised = sh.duty_penalty_until.is_some_and(|until| now < until);
        if !duty_penalised {
            sh.duty_penalty_until = None;
        }
        let duty_cap_active = duty_penalised || sh.duty_capped;
        // The rate lever. Published every tick, independent of SUSTAIN and
        // COOLDOWN: those exist to stop the picture visibly changing back and
        // forth, and turning ContinuousUpdates off changes nothing the user
        // can see, so it should not wait behind a hysteresis budget meant for
        // something else.
        sh.paced = duty_cap_active;

        if !self.have_real_sample {
            // Never move the ladder before a real capacity sample exists:
            // the seeded starting tier stands.
            return;
        }

        // Fast downgrade: `windowed` is a MAX over two `LINK_WINDOW`s, so a
        // single earlier high sample can rule for up to `2*LINK_WINDOW` after
        // the link has genuinely dropped (a real downgrade otherwise takes
        // 12-15 s to act). When the freshest sample already reads below the
        // CURRENT tier's own downgrade floor, trust it directly instead of
        // waiting for the stale high sample to age out of the window. This
        // only changes which capacity number feeds the decision below; the
        // sustain and cooldown constants still gate whether a switch is
        // actually taken.
        let capacity = match fresh_sample {
            Some(bps) if bps < sh.current.downgrade_threshold_bps() => bps,
            _ => windowed,
        };

        let mut target = Tier::from_link(capacity, sh.current);

        // Server-bound cap. `from_link` answers "what can the WIRE carry",
        // which on a fast link in front of a slow server is the wrong question
        // to decide alone: measured, High bought 2x the bandwidth of Medium
        // and cost 20x the response time (see `SERVER_LATENCY_BUDGET_MS`).
        // A measurement of 0.0 means "no sample", so leave the cap untouched
        // rather than reading it as a perfectly fast server.
        if server_latency_ms > 0.0 {
            let capped_now = if sh.latency_capped {
                server_latency_ms > SERVER_LATENCY_RELEASE_MS
            } else {
                server_latency_ms > SERVER_LATENCY_BUDGET_MS
            };
            // Arm the penalty on the RISING edge, and only when the tier we
            // were actually running is better than the cap allows. That is the
            // case where we have just learned something: "at this tier, this
            // server cannot keep up". Engaging while already at or below the
            // cap teaches nothing, so it must not extend the penalty, or a
            // permanently slow server would hold the penalty forever and never
            // re-probe.
            if capped_now && !sh.latency_capped && sh.current.rank() < LATENCY_CAP_TIER.rank() {
                sh.latency_penalty_until = Some(now + LATENCY_PENALTY);
            }
            sh.latency_capped = capped_now;
        }
        // The penalty outlives the reading that caused it. Without it the cap
        // releases the instant the tier it forced makes latency look healthy
        // again, which is every single time, and the ladder flaps forever.
        let penalised = sh.latency_penalty_until.is_some_and(|until| now < until);
        if !penalised {
            sh.latency_penalty_until = None;
        }
        let latency_cap_active = penalised || sh.latency_capped;
        if latency_cap_active {
            target = target.cap_at(LATENCY_CAP_TIER);
        }
        // The two caps are applied separately rather than folded into one
        // flag: they answer different questions, they may grow different cap
        // tiers, and `cap_at` never raises a tier, so applying both in turn
        // simply takes the stricter of the two.
        if duty_cap_active {
            target = target.cap_at(DUTY_CAP_TIER);
        }
        // Stricter still while the client is drowning. `cap_at` never raises a
        // tier, so this simply takes over from the Medium cap above.
        if sh.duty_deep_capped {
            target = target.cap_at(DUTY_DEEP_CAP_TIER);
        }
        let cap_active = latency_cap_active || duty_cap_active;

        // Client CPU-bound: sustained decode overruns ask for lower
        // compression at the same tier. Gated on a demonstrably fast link
        // (see `RELIEF_MIN_CAPACITY_BPS`'s doc): `decode_rect` awaits socket
        // reads, so on a slow link `decode_ms` mostly measures the WIRE, and
        // relief would reduce compression exactly when the link can least
        // afford it. Asymmetric on/off thresholds (`FRAME_BUDGET_MS` vs
        // `RELIEF_OFF_RATIO` of it) stop decode time hovering at the budget
        // from flickering relief on and off every sample.
        // Relief lowers the compression LEVEL, which means the server spends
        // less CPU and puts more bytes on the wire. When the latency cap is
        // engaged the server is already the bottleneck, so handing it a larger
        // payload is precisely backwards: measured with the cap engaged but
        // relief still free to act, the tuner held JPEG quality at 6 (correct)
        // but pulled compression 3 down to 1, and throughput stayed at
        // 4.5 MB/s instead of the 620 KB/s a plain Medium session uses.
        //
        // The duty cap suppresses relief for the same reason and more
        // bluntly: a client that is already spending most of its time inside
        // update handling must not be handed larger updates.
        //
        // Worth recording why the lever is weak in general: zlib DEcompression
        // cost barely depends on the level the encoder chose, so lowering it
        // does not measurably speed the client's inflate. What it does do is
        // add bytes, and `decode_ms` (relief's own trigger) includes socket
        // reads, so relief tends to worsen the number it is reacting to. It is
        // kept rather than deleted because the ladder may grow a rung between
        // High and Medium where it would have room to act; note that under
        // video it is doubly inert, since JPEG and H.264 rects are handed to
        // the webview undecoded and `decode_ms` never sees their real cost.
        let fast_link = capacity > RELIEF_MIN_CAPACITY_BPS;
        let relief = fast_link
            && !cap_active
            && if sh.relief_applied {
                self.decode_ms > FRAME_BUDGET_MS * RELIEF_OFF_RATIO
            } else {
                self.decode_ms > FRAME_BUDGET_MS
            };
        let desired: Desired = (target, relief);

        if desired == (sh.current, sh.relief_applied) {
            // Back where we already are: abandon any pending change.
            sh.candidate = None;
            sh.ready = None;
            return;
        }
        // Which pair of time constants applies is decided by the DIRECTION of
        // the change being contemplated, not by the direction of the last one.
        // Only a genuine drop down the ladder earns the fast path: that is the
        // one change that reliably reduces what the session is asking for.
        // Everything else, including a relief toggle at the same tier (relief
        // ADDS bytes), goes through the slow side.
        let downgrade = desired.0.rank() > sh.current.rank();
        let (sustain, cooldown) = if downgrade {
            (SUSTAIN_DOWN, COOLDOWN_DOWN)
        } else {
            (SUSTAIN_UP, COOLDOWN_UP)
        };
        match sh.candidate {
            Some((t, r, since)) if (t, r) == desired => {
                let sustained = now.saturating_duration_since(since) >= sustain;
                let cooled = sh
                    .last_switch
                    .is_none_or(|ls| now.saturating_duration_since(ls) >= cooldown);
                if sustained && cooled {
                    sh.ready = Some(desired);
                }
            }
            _ => {
                // The desired point changed: restart the sustain clock.
                sh.candidate = Some((desired.0, desired.1, now));
                sh.ready = None;
            }
        }
    }

    /// Recommended settings if a tier change is warranted (hysteresis
    /// applied), else `None`. Returning `Some` records the switch as taken:
    /// the tuner's current tier advances, and the cooldown timer restarts
    /// UNLESS the recommendation resolves to the settings already in force.
    ///
    /// That exception is not a nicety. The operating point is a tier plus a
    /// relief flag, but two distinct operating points can resolve to identical
    /// wire settings: at `Tier::High` compression is already 1, and relief
    /// computes `1.saturating_sub(2).max(MIN_AUTO_COMPRESSION)`, which is also
    /// 1 again. So relief engaging or releasing at High produced a "switch"
    /// that changed nothing, and the old unconditional `last_switch` write
    /// burned a full cooldown on it, during which a genuine downgrade could
    /// not be applied. A recommendation that asks for what is already applied
    /// has to be free.
    pub fn recommended(&self) -> Option<QualitySettings> {
        let mut sh = self.shared.lock();
        let (tier, relief) = sh.ready.take()?;
        let before = resolve(sh.current, sh.relief_applied);
        let after = resolve(tier, relief);
        sh.current = tier;
        sh.relief_applied = relief;
        sh.candidate = None;
        if after != before {
            sh.last_switch = self.last_observe.or_else(|| Some(Instant::now()));
        }
        Some(after)
    }

    /// Whether the update RATE should be governed: true while the client is
    /// judged to be flooded (see [`DUTY_BUDGET`]).
    ///
    /// The run loop answers this by turning ContinuousUpdates off and falling
    /// back to its one-outstanding-request pipeline, which is the only rate
    /// lever the RFB protocol offers. It matters because every other actuator
    /// this type has changes BYTES PER UPDATE and nothing changes UPDATES PER
    /// SECOND, and under video the rate term is the one that dominates: the
    /// individual rects are small, there are simply sixty of them a second and
    /// the client cannot keep up with the cadence.
    pub fn wants_paced_updates(&self) -> bool {
        self.shared.lock().paced
    }

    /// The tier the tuner currently considers active (as a preset).
    pub fn current_tier(&self) -> QualityPreset {
        self.shared.lock().current.preset()
    }

    /// The raw ladder rung, for tests that need to tell `Tier::High` from
    /// `Tier::Medium` without going through the lossy `preset()` mapping.
    #[cfg(test)]
    fn current_tier_raw(&self) -> Tier {
        self.shared.lock().current
    }

    /// Align the tuner's internal bookkeeping to settings applied from
    /// OUTSIDE it (a manual preset via `SetQuality`).
    ///
    /// Without this, a manual preset detour desyncs the tuner: `SetQuality`
    /// applies settings to the wire directly, but `Shared::current` still
    /// holds whatever tier Auto was last at, so switching back to Auto does
    /// nothing until fresh measurements happen to walk the ladder back to
    /// wherever it actually is. Called from the `SetQuality` command arm
    /// whenever quality changes, manual or Auto, so the tuner is never more
    /// than one command stale.
    pub fn resync(&mut self, qs: &QualitySettings) {
        // Presets don't line up with tier settings byte-for-byte (Low's q2
        // vs. the auto floor's q3, for one), so match on the ordinal that
        // actually varies monotonically across the ladder: JPEG quality.
        let tier = if qs.jpeg_quality >= QualityPreset::High.settings().jpeg_quality {
            Tier::High
        } else if qs.jpeg_quality >= QualityPreset::Medium.settings().jpeg_quality {
            Tier::Medium
        } else if qs.jpeg_quality >= Tier::LowIsh.settings().jpeg_quality {
            Tier::LowIsh
        } else {
            Tier::Low
        };
        let mut sh = self.shared.lock();
        sh.current = tier;
        sh.relief_applied = false;
        sh.candidate = None;
        sh.ready = None;
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
