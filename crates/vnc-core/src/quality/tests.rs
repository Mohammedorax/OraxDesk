use super::*;

// -- encodings_for / settings_for ---------------------------------------

#[test]
fn settings_for_mirrors_presets() {
    for p in [
        QualityPreset::Auto,
        QualityPreset::High,
        QualityPreset::Medium,
        QualityPreset::Low,
        QualityPreset::BlackAndWhite,
    ] {
        assert_eq!(settings_for(p), p.settings());
    }
}

#[test]
fn encodings_order_and_pseudo_levels() {
    let caps = ServerCapabilities::default();
    let s = settings_for(QualityPreset::Medium);
    let list = encodings_for(&s, &caps);
    // Preference order without H.264 (server does not support it).
    assert_eq!(
        &list[..7],
        &[
            encoding::TIGHT,
            encoding::ZRLE,
            encoding::COPY_RECT,
            encoding::HEXTILE,
            encoding::ZLIB,
            encoding::RAW,
            encoding::PSEUDO_LAST_RECT,
        ]
    );
    assert!(list.contains(&encoding::PSEUDO_EXTENDED_CLIPBOARD));
    assert!(list.contains(&encoding::PSEUDO_QEMU_EXT_KEY_EVENT));
    assert!(list.contains(&encoding::PSEUDO_EXTENDED_MOUSE_BUTTONS));
    assert!(list.contains(&encoding::PSEUDO_FENCE));
    assert!(list.contains(&encoding::PSEUDO_CONTINUOUS_UPDATES));
    // Medium: JPEG q6 (-29), compression 3 (-250).
    assert!(list.contains(&encoding::jpeg_quality(6)));
    assert!(list.contains(&encoding::compression_level(3)));
    assert!(!list.contains(&encoding::OPEN_H264));
}

#[test]
fn encodings_h264_and_jpeg_gating() {
    let caps = ServerCapabilities {
        supports_h264: true,
        ..Default::default()
    };
    let s = settings_for(QualityPreset::Medium); // allow_h264: true
    let list = encodings_for(&s, &caps);
    assert_eq!(list[1], encoding::OPEN_H264, "H.264 right after Tight");

    // High disallows H.264 even when the server supports it.
    let s = settings_for(QualityPreset::High);
    assert!(!encodings_for(&s, &caps).contains(&encoding::OPEN_H264));

    // B&W disables JPEG entirely: no quality pseudo-encoding at all.
    let s = settings_for(QualityPreset::BlackAndWhite);
    let list = encodings_for(&s, &caps);
    assert!(!list.iter().any(|&e| (-32..=-23).contains(&e)));
    assert!(list.contains(&encoding::compression_level(9)));
}

// -- AutoTuner ----------------------------------------------------------

const STEP: Duration = Duration::from_millis(200);

#[test]
fn sustained_fast_link_upgrades_to_high_once() {
    let mut t = AutoTuner::new();
    assert_eq!(t.current_tier(), QualityPreset::Medium);
    let base = Instant::now();
    let mut now = base;
    for _ in 0..30 {
        // 6 s of 60 Mbit/s, 1 ms RTT
        now += STEP;
        t.observe_at(now, Some(60e6), 1.0, 4.0, 0.0, 0.0);
    }
    let rec = t.recommended().expect("sustained fast link must upgrade");
    // NOT `QualityPreset::High.settings()`: Auto's High tier keeps
    // `allow_h264: true` (see `Tier::settings`) so the ladder never
    // toggles the codec on its own; only the manual High preset turns
    // H.264 off.
    assert_eq!(
        rec,
        QualitySettings {
            allow_h264: true,
            ..QualityPreset::High.settings()
        }
    );
    assert_eq!(t.current_tier(), QualityPreset::High);
    // Taking the recommendation records it: not returned again.
    assert_eq!(t.recommended(), None);
    // And with unchanged conditions, no new recommendation appears.
    now += STEP;
    t.observe_at(now, Some(60e6), 1.0, 4.0, 0.0, 0.0);
    assert_eq!(t.recommended(), None);
}

#[test]
fn sustained_slow_link_downgrades() {
    let mut t = AutoTuner::new();
    let base = Instant::now();
    let mut now = base;
    for _ in 0..30 {
        // 6 s of ~200 kbit/s
        now += STEP;
        t.observe_at(now, Some(0.2e6), 300.0, 4.0, 0.0, 0.0);
    }
    let rec = t.recommended().expect("sustained slow link must downgrade");
    assert_eq!(rec.jpeg_quality, 3);
    assert!(rec.compression >= 7);
    assert_eq!(t.current_tier(), QualityPreset::Low);
}

/// The time constants are asymmetric on purpose: a load spike gets a fast
/// answer, a recovery gets a slow one. Pinned as an invariant because the
/// anti-oscillation argument depends on the ORDER, not on the values: a
/// ladder that comes down faster than it climbs cannot cycle, because
/// every cycle has to pay for the climb.
#[test]
fn the_time_constants_are_asymmetric() {
    assert!(
        SUSTAIN_DOWN < SUSTAIN_UP,
        "a downgrade must be offered sooner than an upgrade"
    );
    assert!(
        COOLDOWN_DOWN < COOLDOWN_UP,
        "downgrades must be spaced more tightly than upgrades"
    );
}

#[test]
fn flapping_input_does_not_oscillate() {
    // Alternate 1 s blocks between the Medium band (10 Mbit/s) and the
    // Low band (50 kbit/s). The desired tier flips roughly every second,
    // and the tuner must hold steady and recommend nothing.
    //
    // What guards this is now SUSTAIN_DOWN rather than the old symmetric
    // SUSTAIN, and this test is the reason SUSTAIN_DOWN is a full second
    // rather than something smaller. A block is five 200 ms ticks, so a
    // candidate can be held for at most 800 ms inside one, which is under
    // SUSTAIN_DOWN and therefore never offered. Cut the downgrade sustain
    // below about 800 ms and this input starts producing switches again.
    // The upgrade side is untouched and far slower still.
    let mut t = AutoTuner::new();
    let base = Instant::now();
    let mut now = base;
    let mut recommendations = 0;
    for block in 0..20 {
        let bps = if block % 2 == 0 { 10e6 } else { 0.05e6 };
        for _ in 0..5 {
            now += STEP;
            t.observe_at(now, Some(bps), 30.0, 5.0, 0.0, 0.0);
            if t.recommended().is_some() {
                recommendations += 1;
            }
        }
    }
    assert_eq!(recommendations, 0, "flapping input must not cause switches");
    assert_eq!(t.current_tier(), QualityPreset::Medium);
}

/// The cooldown still blocks rapid consecutive switches, but it is no
/// longer one number: this asserts the ASYMMETRY that replaced it.
///
/// The test used to drive a link crash and assert that nothing happened
/// for a full 5 s, which was the honest reading of a symmetric cooldown
/// and also the bug. Five seconds of an unusable picture is the complaint,
/// not the remedy. The property actually worth protecting is that the
/// ladder cannot cycle, and that is carried by the SLOW side alone: coming
/// down is cheap, climbing back is expensive, so every oscillation has to
/// pay for a climb it cannot afford.
#[test]
fn cooldown_blocks_rapid_consecutive_switches() {
    let mut t = AutoTuner::new();
    let base = Instant::now();
    let mut now = base;
    // Upgrade to High.
    for _ in 0..30 {
        now += STEP;
        t.observe_at(now, Some(60e6), 1.0, 4.0, 0.0, 0.0);
    }
    assert!(t.recommended().is_some());
    let up_at = now;

    // Crash the link. The fresh sample is already below High's own
    // downgrade floor, so the fast-downgrade path rules directly rather
    // than waiting for the 60 Mbit/s sample to age out of both windows.
    // The downgrade must arrive quickly, but not instantly: one bad tick
    // is still a sample rather than a trend.
    let mut down_at = None;
    while now.duration_since(up_at) < 2 * LINK_WINDOW + COOLDOWN_UP {
        now += STEP;
        t.observe_at(now, Some(0.05e6), 300.0, 4.0, 0.0, 0.0);
        if t.recommended().is_some() {
            down_at = Some(now);
            break;
        }
    }
    let down_at = down_at.expect("a crashed link must produce a downgrade");
    let took = down_at.duration_since(up_at);
    assert!(
        took >= SUSTAIN_DOWN,
        "a single bad tick must not switch anything, took {took:?}"
    );
    assert!(
        took <= SUSTAIN_DOWN + COOLDOWN_DOWN + 2 * STEP,
        "a crashed link must come down on the fast constants, took {took:?}"
    );
    assert_eq!(t.current_tier(), QualityPreset::Low);

    // Now hand the link straight back. Climbing is the expensive
    // direction: nothing may be offered until the slow constants are both
    // satisfied, which is what stops this pair of transitions repeating.
    // The bound is on the tick ABOUT to be observed, not the last one:
    // the first tick that lands exactly on COOLDOWN_UP is allowed to
    // switch, and asserting `None` for it would be asserting the opposite
    // of what this test is for.
    while now.duration_since(down_at) + STEP < COOLDOWN_UP {
        now += STEP;
        t.observe_at(now, Some(60e6), 1.0, 4.0, 0.0, 0.0);
        assert_eq!(
            t.recommended(),
            None,
            "an upgrade must wait out the full COOLDOWN_UP, {:?} in",
            now.duration_since(down_at)
        );
    }
    // And once it is satisfied, the upgrade does arrive: the slow side is
    // slow, not broken.
    let mut up_again = false;
    while now.duration_since(down_at) < COOLDOWN_UP + SUSTAIN_UP + 2 * STEP {
        now += STEP;
        t.observe_at(now, Some(60e6), 1.0, 4.0, 0.0, 0.0);
        if t.recommended().is_some() {
            up_again = true;
            break;
        }
    }
    assert!(up_again, "a restored link must eventually climb again");
}

#[test]
fn sustained_decode_overrun_holds_the_compression_floor() {
    // This test used to assert relief drove compression BELOW the High
    // tier's level of 1, i.e. to 0. That was the bug, see
    // `MIN_AUTO_COMPRESSION` and `relief_never_disables_compression_entirely`.
    //
    // The lever was mis-specified in the first place: zlib decompression
    // cost barely depends on the level the ENCODER used, so lowering the
    // compression level does not speed the client's decode. It lowers the
    // SERVER's CPU and raises the byte count. Since relief only engages
    // above `RELIEF_MIN_CAPACITY_BPS`, and any link that fast selects
    // `Tier::High`, whose compression is already at the floor, the
    // compression lever is now inert. Left in place rather than deleted
    // because the tier ladder may grow a rung between High and Medium
    // where it would have room to act.
    let mut t = AutoTuner::new();
    let base = Instant::now();
    let mut now = base;
    for _ in 0..30 {
        // `decode_rect` awaits socket reads, so decode_ms only trusts a
        // CPU-bound diagnosis on a link fast enough to rule out the wire
        // (see `RELIEF_MIN_CAPACITY_BPS`): 60 Mbit/s, comfortably above
        // the High tier's 20 Mbit/s floor, decoding 30 ms per frame.
        now += STEP;
        t.observe_at(now, Some(60e6), 5.0, 30.0, 0.0, 0.0);
    }
    let rec = t
        .recommended()
        .expect("CPU-bound client on a fast link warrants relief");
    let high = QualityPreset::High.settings();
    assert_eq!(t.current_tier(), QualityPreset::High, "tier: High");
    assert_eq!(rec.jpeg_quality, high.jpeg_quality);
    assert_eq!(
        rec.compression, 1,
        "relief must never disable zlib. Asserting the literal 1 on purpose: \
             `>= MIN_AUTO_COMPRESSION` is unconditionally true for a u8 and \
             would still pass with the floor deleted."
    );
}

/// Drive the tuner to a settled tier under a given link, server latency
/// and duty cycle.
///
/// The duty cycle is a required argument rather than an implied zero
/// because it is now a discriminator in its own right: "no duty reported"
/// and "an idle session" have to be spelled the same way at every call
/// site so it is visible which case a test is modelling.
fn settle(link_bps: f64, server_latency_ms: f32, duty: f32) -> Tier {
    let mut t = AutoTuner::new();
    let mut now = Instant::now();
    for _ in 0..200 {
        now += STEP;
        t.observe_at(now, Some(link_bps), 5.0, 4.0, server_latency_ms, duty);
        let _ = t.recommended();
    }
    t.current_tier_raw()
}

#[test]
fn server_latency_caps_the_ladder_below_high() {
    // 80 Mbit/s says High on capacity alone. But measured against a real
    // server, High sat at 426 to 434 ms response while Medium sat at 18 to
    // 20 ms for only half the bandwidth. A link that fast in front of a
    // server that slow must not climb.
    assert_eq!(
        settle(80e6, 430.0, 0.0),
        Tier::Medium,
        "a server answering in 430 ms must cap the ladder at Medium"
    );
    // Same link, healthy server: nothing to cap, High is correct.
    assert_eq!(
        settle(80e6, 19.0, 0.0),
        Tier::High,
        "a fast link in front of a responsive server should still reach High"
    );
}

#[test]
fn latency_cap_also_suppresses_compression_relief() {
    // Relief trades compression level for bytes. A server that is already
    // too slow must not be handed a bigger payload, so the cap suppresses
    // relief as well as pinning the tier.
    let mut t = AutoTuner::new();
    let mut now = Instant::now();
    // Fast link, heavy decode (relief's trigger), slow server (the cap's).
    for _ in 0..200 {
        now += STEP;
        t.observe_at(now, Some(80e6), 5.0, 40.0, 430.0, 0.0);
        if let Some(rec) = t.recommended() {
            assert_eq!(
                rec.compression,
                Tier::Medium.settings().compression,
                "relief must not lower compression while the server is the bottleneck"
            );
        }
    }
    assert_eq!(t.current_tier_raw(), Tier::Medium);
}

#[test]
fn no_latency_sample_leaves_the_cap_disengaged() {
    // 0.0 means "not measured", which is what every server without a
    // usable round-trip source reports. It must not read as "instant".
    assert_eq!(settle(80e6, 0.0, 0.0), Tier::High);
}

#[test]
fn latency_cap_never_raises_a_tier() {
    // A genuinely slow link belongs at the bottom. The cap limits how GOOD
    // a tier may be chosen; it must never drag a bad link upward.
    assert_eq!(settle(0.2e6, 500.0, 0.0), Tier::Low);
}

#[test]
fn latency_cap_does_not_limit_cycle_when_the_remedy_looks_healthy() {
    // The failure this guards: the cap's release criterion is measured in
    // the state the cap created. Measured, High reads 430 ms and Medium
    // reads 19 ms, so a naive cap drops to Medium, immediately sees 19 ms,
    // releases, climbs back to High, and flaps every 12 to 16 seconds.
    //
    // Model that feedback explicitly: latency is a FUNCTION of the tier the
    // tuner has chosen, which is exactly what the earlier test with its
    // constant 25 ms could not express.
    let mut t = AutoTuner::new();
    let mut now = Instant::now();
    let mut switches = 0;
    let mut at_high_ticks = 0;
    for _ in 0..900 {
        now += STEP;
        let latency = match t.current_tier_raw() {
            Tier::High => 430.0,
            _ => 19.0,
        };
        if t.current_tier_raw() == Tier::High {
            at_high_ticks += 1;
        }
        t.observe_at(now, Some(80e6), 5.0, 4.0, latency, 0.0);
        if t.recommended().is_some() {
            switches += 1;
        }
    }
    // Without the penalty this cycles continuously. STEP is 1 s, so 900
    // ticks is 15 minutes; at a 120 s penalty that is at most about 8
    // re-probes, each costing a pair of switches.
    assert!(
        switches <= 20,
        "ladder flapped {switches} times in 900 ticks: the cap is limit-cycling"
    );
    // And it must spend most of its time in the good state, not oscillate
    // evenly between them.
    assert!(
        at_high_ticks < 200,
        "spent {at_high_ticks} of 900 ticks at High, which the server cannot serve"
    );
}

#[test]
fn latency_cap_ignores_propagation_delay() {
    // A fast link with a genuinely high NETWORK round trip (satellite,
    // transcontinental) must still reach High. The cap is about the server
    // failing to keep up, not about distance. In the real system this is
    // enforced upstream, in `run_loop`, by only passing the
    // update-pipeline source through; here we assert the tuner's own
    // contract: a caller that has no server-latency measurement passes
    // 0.0, and 0.0 must never be read as "capped".
    //
    // Regression for a real defect: the first version of this cap was fed
    // `stats.rtt_ms` whatever its source, so a 130 ms Fence measurement on
    // an 80 Mbit/s WAN link pinned the session to Medium for its entire
    // life, with no way back because 60 ms is not reachable at the speed of
    // light.
    assert_eq!(
        settle(80e6, 0.0, 0.0),
        Tier::High,
        "no server-latency sample must leave the ladder free"
    );
    // A high RTT passed as the tuner's RTT argument (not as server
    // latency) must also leave the ladder free.
    let mut t = AutoTuner::new();
    let mut now = Instant::now();
    for _ in 0..200 {
        now += STEP;
        t.observe_at(now, Some(80e6), 130.0, 4.0, 0.0, 0.0);
        let _ = t.recommended();
    }
    assert_eq!(
        t.current_tier_raw(),
        Tier::High,
        "130 ms of propagation on an 80 Mbit/s link is still a High-tier link"
    );
}

#[test]
fn latency_cap_releases_with_hysteresis() {
    let mut t = AutoTuner::new();
    let mut now = Instant::now();
    // Engage the cap.
    for _ in 0..120 {
        now += STEP;
        t.observe_at(now, Some(80e6), 5.0, 4.0, 430.0, 0.0);
        let _ = t.recommended();
    }
    assert_eq!(t.current_tier_raw(), Tier::Medium, "cap should be engaged");

    // Between the release threshold (60 ms) and the budget (100 ms): a
    // server hovering here must NOT flip the cap off, or the ladder
    // oscillates every tick.
    for _ in 0..120 {
        now += STEP;
        t.observe_at(now, Some(80e6), 5.0, 4.0, 80.0, 0.0);
        let _ = t.recommended();
    }
    assert_eq!(
        t.current_tier_raw(),
        Tier::Medium,
        "80 ms is under the budget but over the release threshold: stay capped"
    );

    // Comfortably recovered: the cap releases and High becomes reachable.
    for _ in 0..200 {
        now += STEP;
        t.observe_at(now, Some(80e6), 5.0, 4.0, 25.0, 0.0);
        let _ = t.recommended();
    }
    assert_eq!(
        t.current_tier_raw(),
        Tier::High,
        "a recovered server should let the ladder climb again"
    );
}

// -- Duty-cycle brake ---------------------------------------------------

/// The bug this brake exists for. A fast link carrying video: the burst
/// sampler measures a genuinely fast wire, so the capacity term says High
/// and the ladder climbs to the most expensive operating point it has,
/// then stays there because no capacity sample below High's floor ever
/// arrives on a link that really is fast.
///
/// The duty cycle is the input that says the client cannot keep up. Note
/// what this test does NOT assert: that the ladder never touches High. It
/// does, briefly. The duty average needs a few seconds to establish that
/// the saturation is not just a busy moment (see `DUTY_TAU_S`), and
/// SUSTAIN_UP is shorter than that, so a cold start can climb before the
/// brake has anything to say. What changed is the exit: the asymmetric
/// constants bring it back down about three seconds later instead of
/// leaving it there for the length of the video.
#[test]
fn a_flooded_client_on_a_fast_link_is_capped_and_paced() {
    let mut t = AutoTuner::new();
    let mut now = Instant::now();
    let mut at_high_ticks = 0;
    // 60 s of an 80 Mbit/s link with the client inside update handling
    // 95% of the time, which is what a full-screen video looks like.
    for _ in 0..300 {
        now += STEP;
        t.observe_at(now, Some(80e6), 5.0, 4.0, 0.0, 0.95);
        let _ = t.recommended();
        if t.current_tier_raw() == Tier::High {
            at_high_ticks += 1;
        }
    }
    // Low, not Medium. 0.95 is past `DUTY_DEEP_BUDGET`, and this test's
    // own comment above says what 0.95 models: a full-screen video. That
    // is precisely the case where Medium measured 1359 ms to open a
    // right-click menu and Low measured 508 ms on the same video, so the
    // deep rung is the whole point rather than an over-reaction.
    assert_eq!(
        t.current_tier_raw(),
        Tier::Low,
        "a client inside update handling 95% of the time must drop to the \
             rung that measurably buys interactivity back, not stop at Medium"
    );
    assert!(
        t.wants_paced_updates(),
        "the rate lever is the one that addresses this, and it must be asked for"
    );
    assert!(
        at_high_ticks <= 20,
        "spent {at_high_ticks} of 300 ticks at High: the excursion before the \
             duty average settles must be seconds, not the whole session"
    );
}

/// The counterpart to `a_slow_server_on_a_fast_link_never_downgrades`, and
/// the pairing `SessionStats::server_duty_cycle` prescribes: high duty
/// with high throughput is a loaded link, high duty with low throughput is
/// a struggling server. Pacing a struggling server would only slow it
/// down, and the ladder's own capacity term already has the slow case
/// covered, so the brake stays out of it.
#[test]
fn a_high_duty_cycle_on_a_slow_link_does_not_request_pacing() {
    let mut t = AutoTuner::new();
    let mut now = Instant::now();
    for _ in 0..300 {
        now += STEP;
        t.observe_at(now, Some(0.8e6), 200.0, 4.0, 0.0, 0.98);
        let _ = t.recommended();
    }
    assert!(
        !t.wants_paced_updates(),
        "a saturated 800 kbit/s link is a bandwidth problem, not a rate problem"
    );
    assert_eq!(
        t.current_tier_raw(),
        Tier::Low,
        "and the capacity term should have walked it down on its own"
    );
}

/// Releasing on the reading alone would limit-cycle, because pacing is
/// what brought the duty cycle down in the first place. The penalty is the
/// memory that survives its own remedy, exactly as `LATENCY_PENALTY` is
/// for the latency cap.
#[test]
fn the_duty_cap_has_two_rungs_and_moderate_load_keeps_the_picture() {
    // Busy but not drowning: past `DUTY_BUDGET`, short of
    // `DUTY_DEEP_BUDGET`. This is a window being dragged or an animation,
    // where the Medium cap plus pacing is the right answer and throwing
    // the picture away would be an over-reaction.
    let mut t = AutoTuner::new();
    let mut now = Instant::now();
    for _ in 0..300 {
        now += STEP;
        t.observe_at(now, Some(80e6), 5.0, 4.0, 0.0, 0.78);
        let _ = t.recommended();
    }
    assert_eq!(
        t.current_tier_raw(),
        Tier::Medium,
        "moderate saturation caps at Medium and keeps the picture"
    );
    assert!(t.wants_paced_updates(), "the rate lever still applies");

    // Now it gets worse, the way a video starting makes it worse.
    for _ in 0..300 {
        now += STEP;
        t.observe_at(now, Some(80e6), 5.0, 4.0, 0.0, 0.95);
        let _ = t.recommended();
    }
    assert_eq!(
        t.current_tier_raw(),
        Tier::Low,
        "deep saturation drops the second rung"
    );
}

#[test]
fn duty_returning_to_normal_releases_the_cap_after_the_penalty() {
    let mut t = AutoTuner::new();
    let mut now = Instant::now();
    for _ in 0..200 {
        now += STEP;
        t.observe_at(now, Some(80e6), 5.0, 4.0, 0.0, 0.95);
        let _ = t.recommended();
    }
    assert!(t.wants_paced_updates(), "the cap must engage first");
    assert_eq!(
        t.current_tier_raw(),
        Tier::Low,
        "0.95 duty is the deep rung"
    );

    // The video stops. The duty average falls below the release threshold
    // within a couple of seconds, but the penalty outlives it.
    let calm = now;
    let mut released = None;
    while now.duration_since(calm) < DUTY_PENALTY + Duration::from_secs(20) {
        now += STEP;
        t.observe_at(now, Some(80e6), 5.0, 4.0, 0.0, 0.05);
        let _ = t.recommended();
        if !t.wants_paced_updates() {
            released = Some(now);
            break;
        }
    }
    let after = released
        .expect("the cap must release eventually, or a video clip costs the session forever")
        .duration_since(calm);
    assert!(
        after >= Duration::from_secs(10),
        "released after {after:?}: releasing as soon as pacing works is the limit cycle"
    );
    assert!(
        after <= DUTY_PENALTY,
        "released after {after:?}, which is longer than the penalty it should have been"
    );

    // And with the brake off the ladder is free again.
    for _ in 0..100 {
        now += STEP;
        t.observe_at(now, Some(80e6), 5.0, 4.0, 0.0, 0.05);
        let _ = t.recommended();
    }
    assert_eq!(
        t.current_tier_raw(),
        Tier::High,
        "a recovered session on an 80 Mbit/s link belongs at High"
    );
}

/// Dragging a window or scrolling a long page pins the duty cycle at
/// nearly 1.0 for a second or two on a perfectly healthy session. That
/// must not turn ContinuousUpdates off for a minute, which is why the duty
/// average has its own slow time constant (`DUTY_TAU_S`).
#[test]
fn a_brief_duty_spike_does_not_trip_the_brake() {
    let mut t = AutoTuner::new();
    let mut now = Instant::now();
    for _ in 0..100 {
        now += STEP;
        t.observe_at(now, Some(80e6), 5.0, 4.0, 0.0, 0.05);
        let _ = t.recommended();
    }
    assert!(!t.wants_paced_updates());

    // Two seconds of near-total saturation. Against a 3 s time constant
    // that carries the average to about 0.50, which is deliberately close
    // to but clear of the 0.70 budget: this is the near miss the margin
    // was chosen for, not a comfortable one.
    for _ in 0..10 {
        now += STEP;
        t.observe_at(now, Some(80e6), 5.0, 4.0, 0.0, 0.98);
        let _ = t.recommended();
        assert!(
            !t.wants_paced_updates(),
            "a two second burst of real work is not a flooded session"
        );
    }
    for _ in 0..50 {
        now += STEP;
        t.observe_at(now, Some(80e6), 5.0, 4.0, 0.0, 0.05);
        let _ = t.recommended();
        assert!(!t.wants_paced_updates(), "and it must not trip afterwards");
    }
}

/// The idle desktop case, which every input added to this type has to be
/// checked against: a client that is doing nothing must never be told it
/// is drowning. Pacing an idle session would cost a round trip per frame
/// for nothing.
#[test]
fn a_healthy_idle_session_is_never_paced() {
    let mut t = AutoTuner::new();
    assert!(
        !t.wants_paced_updates(),
        "a tuner that has observed nothing has no grounds to pace"
    );
    let start = Instant::now();
    for i in 1..=60 {
        t.observe_at(start + Duration::from_secs(i), None, 0.4, 1.0, 0.0, 0.0);
        assert!(
            !t.wants_paced_updates(),
            "60 s of a static desktop must leave the rate lever alone"
        );
    }
    assert_eq!(t.current_tier(), QualityPreset::Medium);
}

/// REGRESSION: two distinct operating points can resolve to identical wire
/// settings, and the tuner used to charge a full cooldown for switching
/// between them. At `Tier::High` compression is 1 and relief computes
/// `1.saturating_sub(2).max(MIN_AUTO_COMPRESSION)`, which is also 1, so
/// relief engaging there changed nothing, restarted `last_switch` anyway,
/// and bought five seconds during which a genuine downgrade could not be
/// applied. A recommendation for what is already applied has to be free.
#[test]
fn a_no_op_recommendation_does_not_consume_the_cooldown() {
    let mut t = AutoTuner::new();
    let mut now = Instant::now();
    for _ in 0..30 {
        now += STEP;
        t.observe_at(now, Some(80e6), 5.0, 4.0, 0.0, 0.0);
    }
    let applied = t.recommended().expect("must upgrade to High");
    assert_eq!(t.current_tier_raw(), Tier::High);
    let switch_at = t.shared.lock().last_switch;
    assert!(switch_at.is_some(), "the real upgrade must record a switch");

    // Now drive decode past the frame budget so relief engages. On a link
    // this fast the tier is High, where relief is a no-op on the wire.
    let mut noop = None;
    for _ in 0..60 {
        now += STEP;
        t.observe_at(now, Some(80e6), 5.0, 40.0, 0.0, 0.0);
        if let Some(rec) = t.recommended() {
            noop = Some(rec);
            break;
        }
    }
    let noop = noop.expect("relief must engage on a fast link with a heavy decode");
    assert_eq!(
        noop, applied,
        "relief at High resolves to the settings already in force"
    );
    assert_eq!(
        t.shared.lock().last_switch,
        switch_at,
        "a recommendation that changes nothing must not restart the cooldown"
    );
}

#[test]
fn relief_never_disables_compression_entirely() {
    // Regression: the High tier's compression is 1, and relief used a bare
    // `saturating_sub(2)`, so a CPU-bound client on a fast link landed on
    // compression 0. That is not "less zlib", it is NO zlib, and it grew
    // payloads 5-10x. Worse, it latched: relief keys off `decode_ms`,
    // `decode_rect` awaits socket reads, and uncompressed rects take
    // longer to read, so the relief meant to lower `decode_ms` raised it
    // and kept itself engaged. Measured end state against a real server:
    // a steady 9.9 MB/s, saturating the link and the server's encoder and
    // starving every other client on it.
    let mut t = AutoTuner::new();
    let mut now = Instant::now();
    // Fast link + heavy decode: the exact conditions that engage relief,
    // driven well past the sustain and cooldown windows so the ladder
    // settles.
    let mut last = None;
    for _ in 0..200 {
        now += STEP;
        t.observe_at(now, Some(80e6), 5.0, 40.0, 0.0, 0.0);
        if let Some(rec) = t.recommended() {
            assert!(
                rec.compression >= 1,
                "auto ladder asked for compression {}, which disables zlib",
                rec.compression
            );
            last = Some(rec);
        }
    }
    let rec = last.expect("relief should have engaged at least once");
    assert_eq!(
        rec.compression, 1,
        "settled compression must be exactly the High tier's 1, not 0"
    );
}

/// `decode_rect` awaits socket reads, so on a slow link `decode_ms`
/// mostly measures the WIRE, not the CPU. Relief must never fire there:
/// reducing compression on an already-slow link is backwards.
#[test]
fn decode_ms_on_a_slow_link_never_triggers_relief() {
    let mut t = AutoTuner::new();
    let base = Instant::now();
    let mut now = base;
    for _ in 0..30 {
        // Medium-band link (well under the 20 Mbit/s relief floor) with
        // an "overrun" decode time that is really queueing time.
        now += STEP;
        t.observe_at(now, Some(10e6), 90.0, 30.0, 0.0, 0.0);
    }
    assert_eq!(
        t.recommended(),
        None,
        "no relief without a demonstrably fast link, and the tier is already Medium"
    );
    assert_eq!(t.current_tier(), QualityPreset::Medium);
}

/// Relief's on/off thresholds are asymmetric: it engages once decode
/// exceeds `FRAME_BUDGET_MS`, but releases only once decode falls under
/// `RELIEF_OFF_RATIO` of it, so a decode time hovering right at the
/// budget does not flicker relief on and off every sample.
#[test]
fn relief_off_threshold_is_lower_than_the_on_threshold() {
    let mut t = AutoTuner::new();
    let base = Instant::now();
    let mut now = base;

    // Engage relief on a fast link with a sustained decode overrun.
    for _ in 0..30 {
        now += STEP;
        t.observe_at(now, Some(60e6), 2.0, 30.0, 0.0, 0.0);
    }
    t.recommended().expect("relief should engage");

    // Decode drops to 14 ms: under the 16 ms ON threshold but still
    // above the 12 ms (0.75x) OFF threshold. Relief must hold.
    for _ in 0..30 {
        now += STEP;
        t.observe_at(now, Some(60e6), 2.0, 14.0, 0.0, 0.0);
    }
    assert_eq!(
        t.recommended(),
        None,
        "relief must not release the instant decode dips under the ON threshold"
    );

    // Only once decode genuinely falls under the OFF threshold does
    // relief release.
    for _ in 0..30 {
        now += STEP;
        t.observe_at(now, Some(60e6), 2.0, 8.0, 0.0, 0.0);
    }
    let rec = t
        .recommended()
        .expect("relief must release once decode is genuinely fast");
    assert_eq!(
        rec.compression,
        QualityPreset::High.settings().compression,
        "compression must return to the un-relieved High value"
    );
}

#[test]
fn no_recommendation_without_measurements() {
    let t = AutoTuner::new();
    assert_eq!(t.recommended(), None);
    assert_eq!(t.current_tier(), QualityPreset::Medium);
}

/// The bug the user hit: a gigabit LAN showing a desktop nobody is
/// touching. No burst ever completes, and the old tuner read wall-clock
/// idleness as a slow link and walked down to 64 colours, which also
/// forced a full-screen redraw on every step ("the picture repaints in
/// waves").
#[test]
fn an_idle_fast_link_never_downgrades() {
    let mut t = AutoTuner::new();
    let start = Instant::now();
    // 60 seconds of a static desktop: nothing loads the link, so every
    // tick observes `None` (this guards `have_real_sample`: the seeded
    // starting tier must hold with no real sample ever seen).
    for i in 1..=60 {
        t.observe_at(start + Duration::from_secs(i), None, 0.4, 1.0, 0.0, 0.0);
    }
    assert!(
        t.recommended().is_none(),
        "an idle link must not trigger a quality change"
    );
    assert_eq!(t.current_tier(), QualityPreset::Medium);
}

/// ...but a link that is genuinely being loaded and genuinely slow must
/// still be detected, or Auto would be useless.
#[test]
fn a_loaded_slow_link_still_downgrades() {
    let mut t = AutoTuner::new();
    let start = Instant::now();
    // ~800 kbit/s sustained with real traffic in every window.
    for i in 1..=12 {
        // 100 KiB that genuinely took a full second to transfer: ~800 kbit/s.
        let bps = (100.0 * 1024.0 * 8.0) / 1.0;
        t.observe_at(
            start + Duration::from_secs(i),
            Some(bps),
            90.0,
            2.0,
            0.0,
            0.0,
        );
    }
    let rec = t.recommended().expect("a loaded slow link must downgrade");
    assert!(
        rec.jpeg_quality <= 4,
        "expected a lower-quality tier, got {rec:?}"
    );
}

/// The whole point of switching to stall-anchored burst sampling: a
/// server whose OWN encoder is slow (a Raspberry Pi is the standard
/// example) must not read as a slow link just because the socket sits
/// empty between rects. Every rect here opens on a real stall, then
/// delivers its data as a fast burst, exactly what a gigabit LAN behind
/// a slow encoder actually looks like on the wire.
///
/// The contract this test carries changed when the duty-cycle brake
/// arrived, and the change is worth stating plainly. A fast link behind a
/// slow encoder and a fast link in front of a drowning client look
/// identical from the capacity estimator's point of view: both measure a
/// fast wire, both deliver less than it could carry. The old version of
/// this test relied on the SECOND case being unrepresentable, so any fast
/// link that was not delivering had to be a slow server. That is what let
/// video climb the ladder to High and stay there.
///
/// So the discriminator is now an explicit input rather than an absent
/// one. This session reports the duty cycle it actually has: the Pi holds
/// the socket empty for 30 ms of every 32.5 ms rect and sends five rects a
/// second, so the client spends around 1% of each tick inside update
/// handling, and the same fast link with a duty cycle near 1.0 is a
/// different session that gets a different answer (see
/// `a_flooded_client_on_a_fast_link_is_capped_and_paced`). Low duty on a
/// fast link means the server is the one struggling, and this crate has
/// never punished a struggling server: the ladder stays free.
#[test]
fn a_slow_server_on_a_fast_link_never_downgrades() {
    let mut t = AutoTuner::new();
    let mut meter = LinkMeter::default();
    let mut now = Instant::now();

    for _ in 0..20 {
        let mut best: Option<f64> = None;
        for _ in 0..5 {
            // The Pi's encoder holds the socket empty for ~30 ms per
            // rect: that time is the SERVER's, not the link's.
            meter.stalled();
            now += Duration::from_millis(30);
            let opening = meter.received(now, 4 * 1024);
            assert_eq!(
                opening, None,
                "the bytes that end a stall must not be timed: they \
                     queued during the stall, not while crossing the wire"
            );
            // Once the queued rect starts flowing it arrives as a fast
            // burst (gigabit LAN), which is what proves the link, not
            // the server: enough bytes across enough wall time to clear
            // both MIN_BURST_BYTES and MIN_BURST_S in this one delivery,
            // so the burst completes within THIS rep rather than
            // bleeding into the next one's stall/opening (a burst still
            // open when the next rep starts would swallow its "opening"
            // bytes into an ongoing accumulation instead of discarding
            // them, breaking the assertion above).
            now += Duration::from_micros(2500);
            if let Some(bps) = meter.received(now, 80 * 1024) {
                best = Some(best.map_or(bps, |b: f64| b.max(bps)));
            }
        }
        let sample = best.expect("a burst must complete every second");
        assert!(
            sample > 100e6,
            "a burst timed on a gigabit LAN must read as fast, got {sample}"
        );
        // The duty cycle this modelled session really has: five rects a
        // second, each 2.5 ms of delivery after 30 ms of the server
        // thinking, so about 12.5 ms of every 1000 ms inside update
        // handling. Rounded up to 5% rather than stated as 0.0, because
        // "the client is barely working" is the fact under test and a
        // literal zero would read as "nothing reported".
        t.observe_at(now, Some(sample), 1.0, 2.0, 0.0, 0.05);
        now += Duration::from_millis(850);
    }

    assert!(
        !t.wants_paced_updates(),
        "a client that is idle 95% of the time is not flooded: pacing a \
             slow server only slows it down further"
    );
    let medium = QualityPreset::Medium.settings();
    if let Some(rec) = t.recommended() {
        assert!(
            rec.jpeg_quality >= medium.jpeg_quality,
            "must never drop below Medium's quality: {rec:?}"
        );
    }
    assert_ne!(
        t.current_tier(),
        QualityPreset::Low,
        "a Pi's slow encoder must never read as a slow link"
    );
}

/// ...but a link that is genuinely slow, not merely fed by a slow
/// server, must still be caught, driven with realistic segment-sized
/// deliveries and a stall before every single one, which is exactly what
/// proves stalls-mid-burst do not truncate a sample: a truly slow link
/// stalls constantly (the wire itself is the bottleneck), so if a stall
/// ended a burst this link could never accumulate enough to be measured.
#[test]
fn a_genuinely_slow_link_still_downgrades() {
    let mut t = AutoTuner::new();
    let mut meter = LinkMeter::default();
    let start = Instant::now();
    let mut now = start;
    const SEGMENT: usize = 1448; // one Ethernet MSS' worth of payload

    while now.duration_since(start) < Duration::from_secs(20) {
        meter.stalled();
        now += Duration::from_millis(12); // ~965 kbit/s worth of spacing
        if let Some(bps) = meter.received(now, SEGMENT) {
            assert!(
                bps < 1.5e6,
                "a ~965 kbit/s link must not read as fast, got {bps}"
            );
            t.observe_at(now, Some(bps), 40.0, 2.0, 0.0, 0.0);
        }
    }

    let rec = t
        .recommended()
        .expect("a genuinely slow link must downgrade");
    assert_eq!(rec.jpeg_quality, 3, "must land on the new automatic floor");
    assert_eq!(t.current_tier(), QualityPreset::Low);
}

/// A single fast burst (a fluke: a backlog flushing all at once, say)
/// must not pin the link estimate at high quality forever. The windowed
/// max keeps it alive for up to 2*LINK_WINDOW, but a link that is
/// genuinely slow the rest of the time still has to win once the fluke
/// ages out.
#[test]
fn one_fluke_burst_cannot_pin_a_slow_link_at_high_quality() {
    let mut t = AutoTuner::new();
    let start = Instant::now();
    let mut now = start;

    t.observe_at(now, Some(200e6), 1.0, 2.0, 0.0, 0.0);

    while now.duration_since(start) < Duration::from_secs(20) {
        now += Duration::from_millis(200);
        t.observe_at(now, Some(0.4e6), 200.0, 2.0, 0.0, 0.0);
    }

    let rec = t
        .recommended()
        .expect("the outlier must age out and the link must downgrade");
    assert_eq!(t.current_tier(), QualityPreset::Low);
    assert_eq!(rec.jpeg_quality, 3);
}

/// A measured estimate must not erode just because nothing loads the
/// link for a while: silence is not evidence of slowness. Windows rotate
/// only when a sample ARRIVES (see `AutoTuner::record_link`), never on a
/// timer.
#[test]
fn a_quiet_spell_does_not_erode_a_measured_estimate() {
    let mut t = AutoTuner::new();
    let start = Instant::now();
    let mut now = start;
    for _ in 0..30 {
        now += STEP;
        t.observe_at(now, Some(60e6), 1.0, 2.0, 0.0, 0.0);
    }
    t.recommended()
        .expect("sustained fast burst must upgrade to High");
    assert_eq!(t.current_tier(), QualityPreset::High);

    // A quiet spell: nobody moves the mouse, no burst ever completes, so
    // every tick observes `None`.
    for _ in 0..60 {
        now += Duration::from_secs(1);
        t.observe_at(now, None, 1.0, 2.0, 0.0, 0.0);
    }
    assert_eq!(
        t.recommended(),
        None,
        "a quiet spell must not trigger a downgrade"
    );
    assert_eq!(t.current_tier(), QualityPreset::High);
}

// -- LinkMeter ------------------------------------------------------

/// Data that queued while the socket was empty and then all arrives at
/// once must not be timed as if it crossed the wire in zero time. The
/// burst that delivery OPENS is then timed normally.
#[test]
fn bytes_that_were_already_waiting_are_never_timed() {
    let mut meter = LinkMeter::default();
    let mut now = Instant::now();

    meter.stalled();
    assert_eq!(
        meter.received(now, 64 * 1024),
        None,
        "data that queued during a stall must not be credited to a zero-time interval"
    );

    now += Duration::from_millis(10);
    let bps = meter
        .received(now, 32 * 1024)
        .expect("the burst this opened must complete once it reaches MIN_BURST_BYTES");
    let expected = (32.0 * 1024.0 * 8.0) / 0.010;
    assert!(
        (bps - expected).abs() / expected < 1e-6,
        "got {bps}, expected {expected}"
    );
}

/// A stall arriving WHILE a burst is still accumulating must not
/// truncate or reset it: on a genuinely slow link the socket goes empty
/// between every segment, so ending bursts on stall would make slow
/// links unmeasurable, the exact opposite of what this type is for.
#[test]
fn a_stall_inside_a_burst_does_not_end_it() {
    let mut meter = LinkMeter::default();
    let mut now = Instant::now();

    meter.stalled();
    assert_eq!(meter.received(now, 4096), None); // opens the burst

    now += Duration::from_millis(1);
    assert_eq!(meter.received(now, 4096), None); // 4 KiB, below the 16 KiB train

    // A stall mid-burst.
    meter.stalled();

    now += Duration::from_millis(1);
    assert_eq!(meter.received(now, 4096), None); // 8 KiB
    now += Duration::from_millis(1);
    assert_eq!(meter.received(now, 4096), None); // 12 KiB

    now += Duration::from_millis(1);
    let bps = meter
        .received(now, 4096)
        .expect("16 KiB reached: the burst completes as ONE continuous interval");
    let expected = (16.0 * 1024.0 * 8.0) / 0.004;
    assert!(
        (bps - expected).abs() / expected < 1e-6,
        "the stall in the middle must not have reset the burst: got {bps}, expected {expected}"
    );
}

/// A trickle that never gathers a full packet train must never complete
/// a burst, or a nearly-idle link would read as an arbitrarily fast one
/// off a handful of bytes.
#[test]
fn an_idle_trickle_never_completes_a_burst() {
    let mut meter = LinkMeter::default();
    let mut now = Instant::now();
    for _ in 0..60 {
        meter.stalled();
        now += Duration::from_secs(1);
        assert_eq!(
            meter.received(now, 300),
            None,
            "a 300 B/s trickle must never complete a burst"
        );
    }
}

/// REGRESSION: the MAX_BURST_S abandonment check used to run only in the
/// under-`MIN_BURST_BYTES` branch, so a delivery that crossed the byte
/// threshold skipped it entirely: a burst partially filled, then left
/// idle for MAX_BURST_S, then finally topped up by one more delivery
/// completed anyway, timed over the WHOLE idle span. That read a
/// gigabit LAN as ~5 kbit/s and walked Auto all the way down to
/// `Tier::Low`.
#[test]
fn a_burst_left_idle_past_max_burst_s_is_abandoned_even_when_the_next_delivery_crosses_the_threshold(
) {
    let mut meter = LinkMeter::default();
    let mut now = Instant::now();

    meter.stalled();
    // Opens the burst; partially fills it, well under MIN_BURST_BYTES.
    assert_eq!(meter.received(now, 4 * 1024), None);

    // Idle far past MAX_BURST_S with the burst still open.
    now += Duration::from_secs(30);

    // This delivery crosses MIN_BURST_BYTES, the branch the bug never
    // checked MAX_BURST_S in. It must still be abandoned, not completed
    // and timed over the full 30 s gap.
    assert_eq!(
        meter.received(now, 16 * 1024),
        None,
        "a burst idle past MAX_BURST_S must be abandoned even on the delivery \
             that crosses MIN_BURST_BYTES, not completed and timed over the whole gap"
    );

    // The abandonment must actually have reset state: a fresh stall can
    // open (and complete) a new, plausible burst right away.
    meter.stalled();
    now += Duration::from_millis(1);
    assert_eq!(meter.received(now, 4 * 1024), None); // opens
    now += Duration::from_millis(4);
    let bps = meter
        .received(now, 16 * 1024)
        .expect("a fresh burst after abandonment must still complete normally");
    assert!(
        bps < 100e6,
        "the fresh burst must be timed on its own short span, not the stale one: got {bps}"
    );
}

/// REGRESSION: a kernel socket buffer or an in-process carrier (the SSH
/// tunnel's mpsc channel) can hand a whole backlog to one `poll_read` in
/// a slice of a millisecond. That backlog was genuinely QUEUED, not
/// delivered at that rate; timing it naively reads a 5 Mbit/s link as
/// multi-gigabit and pins Auto at High via back-pressure. The plausible-
/// rate ceiling must reject it instead of folding it into the window.
#[test]
fn a_backlog_dump_right_after_a_stall_is_rejected_as_implausible() {
    let mut meter = LinkMeter::default();
    let mut now = Instant::now();

    meter.stalled();
    assert_eq!(meter.received(now, 64 * 1024), None); // opens, discarded

    // The rest of a large backlog draining in one shot: 256 MiB in 3 ms
    // is ~700 Gbit/s, comfortably clearing MIN_BURST_S but nowhere near
    // plausible for a real last hop.
    now += Duration::from_millis(3);
    assert_eq!(
        meter.received(now, 256 * 1024 * 1024),
        None,
        "an implausible rate must be rejected as a measurement artifact, \
             not folded into the window"
    );

    // Rejection must reset state: a subsequent stall can still open and
    // complete a fresh, plausible burst.
    meter.stalled();
    now += Duration::from_millis(5);
    assert_eq!(meter.received(now, 4096), None); // opens
    now += Duration::from_millis(5);
    let bps = meter
        .received(now, 32 * 1024)
        .expect("a plausible burst must still complete after the rejection");
    assert!(bps < 1e9, "expected a plausible rate, got {bps}");
}

/// REGRESSION: the automatic ladder must never change the pixel format.
///
/// Every tier it can reach has to stay at full colour, because a format
/// change costs a full-screen redraw (`run_loop::apply_quality`) and
/// posterising to 64 colours reads as a broken picture, not as an
/// adaptation. This is what made a Raspberry Pi on a LAN, whose slow
/// encoder reads as a slow link, end up both pixelated and repainting in
/// patches as the user moved the mouse.
#[test]
fn the_automatic_ladder_never_reduces_colour_depth() {
    // Everything except the bottom rung stays at full colour: a format
    // switch costs a full redraw, so it is reserved for the one tier where
    // the bandwidth saving genuinely outweighs that.
    for tier in [Tier::High, Tier::Medium, Tier::LowIsh] {
        assert_eq!(
            tier.settings().pixel_format,
            ColorDepth::Full,
            "{tier:?} must not change the pixel format"
        );
    }
    assert_eq!(
        Tier::Low.settings().pixel_format,
        ColorDepth::Palette256,
        "the sub-1 Mbit/s rung keeps its colour reduction"
    );
    // The explicit presets go further still:
    // choosing it is not the same as having it chosen for you.
    assert_eq!(
        QualityPreset::Low.settings().pixel_format,
        ColorDepth::Palette256
    );
    assert_eq!(
        QualityPreset::BlackAndWhite.settings().pixel_format,
        ColorDepth::Grayscale
    );
}

/// The ladder must still span a real bandwidth range, or Auto cannot
/// adapt at all once colour depth is off the table.
#[test]
fn the_ladder_still_spans_a_useful_quality_range() {
    let q = |t: Tier| t.settings().jpeg_quality;
    assert!(
        q(Tier::High) > q(Tier::Medium)
            && q(Tier::Medium) > q(Tier::LowIsh)
            && q(Tier::LowIsh) > q(Tier::Low),
        "each tier down must actually cost quality"
    );
    let c = |t: Tier| t.settings().compression;
    assert!(
        c(Tier::Low) > c(Tier::High),
        "the slow end must compress harder"
    );
}

/// A fast link that is actually being used must be recognised as fast.
///
/// This assertion was re-examined when the duty-cycle brake went in,
/// because the climb it asserts is the same climb that made video
/// unusable: on a fast wire the ladder reaches High, the most expensive
/// operating point it has, a few seconds in. It is kept, and the reason is
/// that the climb was never wrong, only underdetermined. High is exactly
/// what a 40 Mbit/s link with a client comfortably keeping up should be
/// running, and the information that used to be missing (whether the
/// client is keeping up) is now an argument rather than an assumption.
///
/// So the scenario is stated fully: 20% duty, inside the 17.7 to 28.4%
/// band measured on a healthy Medium-tier session, which is a link being
/// genuinely used by a client with plenty of headroom. The same link at a
/// duty cycle near 1.0 must NOT climb, and
/// `a_flooded_client_on_a_fast_link_is_capped_and_paced` pins that half.
/// Between them the two tests say what one test alone could not.
#[test]
fn a_loaded_fast_link_upgrades() {
    let mut t = AutoTuner::new();
    let start = Instant::now();
    // ~40 Mbit/s with sub-millisecond RTT.
    for i in 1..=12 {
        // 5 MiB in a second of actual transfer: ~40 Mbit/s.
        let bps = (5.0 * 1024.0 * 1024.0 * 8.0) / 1.0;
        t.observe_at(
            start + Duration::from_secs(i),
            Some(bps),
            0.5,
            3.0,
            0.0,
            0.2,
        );
    }
    let rec = t.recommended().expect("a loaded fast link must upgrade");
    assert!(rec.jpeg_quality >= 8, "expected high quality, got {rec:?}");
    assert!(
        !t.wants_paced_updates(),
        "a busy but healthy session must not be paced"
    );
}

// -- Tier hysteresis / relief gating / fast downgrade / resync ----------

/// Directional hysteresis at a tier boundary: clearing it upgrades, but
/// only falling below `DOWNGRADE_HYSTERESIS` (0.8x) of it downgrades back.
/// Without this a link sampled right at the boundary re-evaluates to a
/// different tier on every sample.
#[test]
fn tier_boundary_has_directional_hysteresis() {
    // Once at High, a small dip below 20 Mbit/s (but still above the
    // 16 Mbit/s floor) must not read as a downgrade.
    assert_eq!(Tier::from_link(19e6, Tier::High), Tier::High);
    assert_eq!(Tier::from_link(20.5e6, Tier::High), Tier::High);
    // Falling below the 0.8x floor genuinely downgrades.
    assert_eq!(Tier::from_link(15e6, Tier::High), Tier::Medium);
    // From Medium, climbing back requires clearing the FULL boundary,
    // not just the hysteresis floor a High session would tolerate.
    assert_eq!(Tier::from_link(17e6, Tier::Medium), Tier::Medium);
    assert_eq!(Tier::from_link(20.1e6, Tier::Medium), Tier::High);
}

/// A link oscillating 19-21 Mbit/s across a boundary reads, via the
/// windowed max (every sample is a lower bound, see `capacity_bps`), as
/// "at least ~21 Mbit/s" continuously, so it correctly settles at High
/// and stays there for as long as the oscillation continues, which this
/// confirms; it is `a_link_settled_at_high_does_not_downgrade_from_a_dip_
/// within_the_hysteresis_band` below, where the 21 Mbit/s samples stop
/// recurring and the windowed max genuinely converges on 19 Mbit/s, that
/// isolates what the hysteresis fix actually changes.
#[test]
fn an_oscillating_link_near_the_high_boundary_settles_at_high_and_holds() {
    let mut t = AutoTuner::new();
    let base = Instant::now();
    let mut now = base;
    let mut recommendations = 0;
    for cycle in 0..20 {
        let bps = if cycle % 2 == 0 { 21e6 } else { 19e6 };
        for _ in 0..7 {
            now += STEP; // ~1.4 s per half-period
            t.observe_at(now, Some(bps), 2.0, 3.0, 0.0, 0.0);
            if t.recommended().is_some() {
                recommendations += 1;
            }
        }
    }
    assert_eq!(
        recommendations, 1,
        "must settle into High once and hold, not flap back and forth"
    );
    assert_eq!(t.current_tier(), QualityPreset::High);
}

/// REGRESSION (directional hysteresis): once genuinely settled at High
/// with the seeding fast sample long aged out of both `LINK_WINDOW`s, a
/// sustained dip to 19 Mbit/s, below the nominal 20 Mbit/s boundary but
/// above the 16 Mbit/s (0.8x) floor a High session tolerates, must not
/// downgrade. The OLD flat-threshold ladder read every sample under
/// 20 Mbit/s as a downgrade the instant the fast seed aged out.
#[test]
fn a_link_settled_at_high_does_not_downgrade_from_a_dip_within_the_hysteresis_band() {
    let mut t = AutoTuner::new();
    let base = Instant::now();
    let mut now = base;
    for _ in 0..30 {
        now += STEP;
        t.observe_at(now, Some(60e6), 1.0, 2.0, 0.0, 0.0);
    }
    t.recommended().expect("must upgrade to High");
    assert_eq!(t.current_tier(), QualityPreset::High);

    // Sustained at 19 Mbit/s for long enough (> 2*LINK_WINDOW) that the
    // windowed max fully forgets the 60 Mbit/s seed and genuinely
    // converges on 19 Mbit/s.
    let switch_time = now;
    let deadline = 2 * LINK_WINDOW + Duration::from_secs(2);
    while now.duration_since(switch_time) < deadline {
        now += STEP;
        t.observe_at(now, Some(19e6), 2.0, 3.0, 0.0, 0.0);
        assert_eq!(
            t.recommended(),
            None,
            "a dip to 19 Mbit/s (above the 0.8x hysteresis floor) must not downgrade High"
        );
    }
    assert_eq!(t.current_tier(), QualityPreset::High);
}

/// REGRESSION: `capacity_bps()` is a MAX over two `LINK_WINDOW`s, so a
/// single spurious high sample used to rule for up to `2*LINK_WINDOW`
/// even after the link genuinely dropped, taking 12-15 s to react. A
/// fresh sample already below the CURRENT tier's own downgrade floor must
/// be trusted directly, downgrading within SUSTAIN_DOWN + COOLDOWN_DOWN
/// instead. The bound tightened when the time constants were split by
/// direction: this used to be allowed the 2 s and 5 s of the symmetric
/// pair, and a crashed link now has to be answered inside about two
/// seconds.
#[test]
fn a_single_low_sample_downgrades_within_sustain_plus_cooldown_not_two_windows() {
    let mut t = AutoTuner::new();
    let base = Instant::now();
    let mut now = base;
    for _ in 0..30 {
        now += STEP;
        t.observe_at(now, Some(60e6), 1.0, 4.0, 0.0, 0.0);
    }
    assert!(t.recommended().is_some(), "must upgrade to High first");
    assert_eq!(t.current_tier(), QualityPreset::High);
    let switch_time = now;

    // A single, sustained low sample (2 Mbit/s, well under High's
    // 16 Mbit/s downgrade floor): must rule directly rather than wait for
    // the stale 60 Mbit/s sample to age out of the windowed max.
    let mut rec = None;
    while now.duration_since(switch_time) < SUSTAIN_DOWN + COOLDOWN_DOWN + Duration::from_secs(1) {
        now += STEP;
        t.observe_at(now, Some(2e6), 100.0, 4.0, 0.0, 0.0);
        if let Some(r) = t.recommended() {
            rec = Some(r);
            break;
        }
    }
    let elapsed = now.duration_since(switch_time);
    assert!(
        elapsed < 2 * LINK_WINDOW,
        "must not wait for the windowed max to age out, took {elapsed:?}"
    );
    assert!(
        rec.is_some(),
        "must downgrade within SUSTAIN_DOWN + COOLDOWN_DOWN of the crash, took {elapsed:?}"
    );
    assert_ne!(t.current_tier(), QualityPreset::High);
}

/// `resync` must realign the tuner's bookkeeping to settings applied from
/// OUTSIDE it (a manual `SetQuality`), or a manual detour desyncs Auto:
/// switching back to it would do nothing until fresh measurements happen
/// to walk the ladder back to wherever it actually is.
#[test]
fn resync_realigns_the_tuner_after_a_manual_preset_detour() {
    let mut t = AutoTuner::new();
    let base = Instant::now();
    let mut now = base;
    // Establish Auto at High with real measurements.
    for _ in 0..30 {
        now += STEP;
        t.observe_at(now, Some(60e6), 1.0, 4.0, 0.0, 0.0);
    }
    t.recommended().expect("must upgrade to High");
    assert_eq!(t.current_tier(), QualityPreset::High);

    // The user manually detours to Low. Without resync, `current` would
    // still say High.
    t.resync(&QualityPreset::Low.settings());
    assert_eq!(
        t.current_tier(),
        QualityPreset::Low,
        "resync must realign current_tier() to the manual preset"
    );

    // Immediately observing the SAME link that was already High-band
    // must not instantly flip back: resync must also have cleared any
    // stale candidate, so a fresh sustain period is required.
    now += STEP;
    t.observe_at(now, Some(60e6), 1.0, 4.0, 0.0, 0.0);
    assert_eq!(
        t.recommended(),
        None,
        "a single sample right after resync must not immediately recommend a switch"
    );
}
