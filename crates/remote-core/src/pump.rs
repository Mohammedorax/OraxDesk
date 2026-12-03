//! Protocol-neutral mechanics shared by the VNC and RDP connected pumps.
//!
//! This is deliberately NOT a shared run loop. The two pumps make different,
//! load-bearing choices — VNC reads between rectangles and serves input
//! fairly, RDP decodes synchronously and biases its socket before commands —
//! so unifying their `select!` would change latency and reconnect semantics.
//! What IS identical is the command queue depth, the 1 Hz stats cadence and
//! the two-clock liveness probe. Keeping one definition of those stops one
//! protocol from quietly drifting.

use std::time::{Duration, Instant};

/// Bounded session command channel. Shell input uses `try_send`, so a full
/// queue sheds keystrokes rather than blocking a session.
pub const COMMAND_QUEUE: usize = 256;

/// One stats sample per second, with missed ticks skipped rather than burst.
pub const STATS_TICK: Duration = Duration::from_secs(1);

/// A probe message the peer's own loop must answer may stay unanswered this
/// long before the session is declared wedged. TCP keepalive cannot replace
/// this: a loop wedged while its kernel still ACKs is a live socket forever.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Re-send an unanswered probe after this. Only the answer clock moves; the
/// dead-peer anchor stays with the FIRST probe of the streak, so a peer that
/// never answers still reaches `PROBE_TIMEOUT`.
pub const PROBE_STALE: Duration = Duration::from_secs(5);

/// Consecutive oversized answers before the probe is disabled for the rest of
/// the session. Two, so a window that happened to open during one probe does
/// not switch the readout off for good.
pub const PROBE_FULL_REPAINT_STRIKES: u8 = 2;

/// Build the shared stats interval. Both pumps reset it so the first sample
/// arrives after a full second, not immediately on connect.
pub fn stats_interval() -> tokio::time::Interval {
    let mut interval = tokio::time::interval(STATS_TICK);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    interval.reset();
    interval
}

/// Counters shared by the connected pumps. Start a fresh window on a new
/// transport and sample using elapsed time, including skipped timer ticks.
#[derive(Debug, Default)]
pub struct StatsWindow {
    last_tick: Option<Instant>,
    received: u64,
    sent: u64,
}

#[derive(Debug)]
pub struct StatsRates {
    pub elapsed_secs: f64,
    pub received_bps: f64,
    pub sent_bps: f64,
    pub fps: f32,
}

impl StatsWindow {
    pub fn last_tick(&self) -> Option<Instant> {
        self.last_tick
    }

    pub fn sample(&mut self, now: Instant, received: u64, sent: u64, frames: u32) -> StatsRates {
        let elapsed_secs = self
            .last_tick
            .replace(now)
            .map_or(STATS_TICK.as_secs_f64(), |last| {
                now.saturating_duration_since(last).as_secs_f64().max(0.001)
            });
        let bytes_in = received.saturating_sub(std::mem::replace(&mut self.received, received));
        let bytes_out = sent.saturating_sub(std::mem::replace(&mut self.sent, sent));
        StatsRates {
            elapsed_secs,
            received_bps: bytes_in as f64 * 8.0 / elapsed_secs,
            sent_bps: bytes_out as f64 * 8.0 / elapsed_secs,
            fps: (f64::from(frames) / elapsed_secs) as f32,
        }
    }
}

#[test]
fn stats_use_elapsed_time_and_handle_reset_counters() {
    let start = Instant::now();
    let mut window = StatsWindow::default();
    assert_eq!(window.sample(start, 1000, 50, 2).received_bps, 8000.0);
    let next = window.sample(start + Duration::from_secs(2), 3000, 550, 6);
    assert_eq!(
        (next.received_bps, next.sent_bps, next.fps),
        (8000.0, 2000.0, 3.0)
    );
    let reset = window.sample(start + Duration::from_secs(3), 5, 2, 0);
    assert_eq!((reset.received_bps, reset.sent_bps), (0.0, 0.0));
}

/// The protocol-neutral part of a liveness probe.
///
/// Both protocols ask the peer a tiny question when the stream goes quiet and
/// read any later bytes as the answer. The instruments differ — RFB takes a
/// one-pixel `FramebufferUpdateRequest` and times its header; RDP asks for a
/// one-pixel Refresh Rect and compares receive counters — but the two clocks,
/// the re-send rule, the dead verdict and the oversized-answer strikes are the
/// same. Keeping that state machine here makes it impossible for a fix on one
/// side to leave the other with a subtly different deadline.
#[derive(Debug, Clone, Default)]
pub struct LivenessProbe {
    answer_clock: Option<Instant>,
    deadline_anchor: Option<Instant>,
    full_answers: u8,
    /// A decaying state, not a terminal one: a server that rounds two probes
    /// to a full repaint is telling us the probe cannot measure RTT on THIS
    /// server, but it is still alive enough to fail later. Disabling it for
    /// the rest of a session that can last days meant a genuinely wedged loop
    /// above a keepalive-ACKing kernel was never detected. The probe resumes
    /// after quiet traffic proves the desktop is still moving again.
    disabled_until: Option<Instant>,
}

/// How long an unreliable-probe penalty lasts before the probe is tried again.
pub const PROBE_DISABLE_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(30);

impl LivenessProbe {
    /// The instant the outstanding probe went out, if one is out. RFB uses it
    /// for the round-trip sample; RDP uses the paired receive counter.
    pub fn answer_clock(&self) -> Option<Instant> {
        self.answer_clock
    }

    /// Close the answer clock and return when the probe went out. RFB needs
    /// this instant to time the round trip before applying the strike rule.
    pub fn take_answer_clock(&mut self) -> Option<Instant> {
        self.answer_clock.take()
    }

    /// Close the clocks and apply the strike rule in one step, for protocols
    /// that learn the answer and its size together.
    pub fn answered(&mut self, oversized: bool) {
        self.answer_clock = None;
        self.deadline_anchor = None;
        self.note_answer(oversized);
    }

    /// End the dead streak on proof of life. The size of the answer is not
    /// known at the header, so the strike rule is applied separately by
    /// `note_answer` once the update has been read.
    pub fn clear_deadline(&mut self) {
        self.deadline_anchor = None;
    }

    /// Apply the oversized-answer strike rule. Does not touch the clocks: an
    /// answer has already closed them when its header arrived.
    pub fn note_answer(&mut self, oversized: bool) {
        if oversized {
            self.full_answers = self.full_answers.saturating_add(1);
            if self.full_answers >= PROBE_FULL_REPAINT_STRIKES {
                self.disabled_until = Some(Instant::now() + PROBE_DISABLE_COOLDOWN);
            }
        } else {
            self.full_answers = 0;
            // A normal-sized answer proves the server is answering small
            // requests again; there is no reason to keep the penalty.
            self.disabled_until = None;
        }
    }

    /// Forget only the answer clock after `PROBE_STALE`. The deadline anchor
    /// deliberately survives: a lost answer is not a live peer.
    pub fn forget_answer_clock(&mut self) {
        self.answer_clock = None;
    }

    /// Send the first probe of a quiet streak: arm both clocks, but never move
    /// an anchor that is already armed.
    pub fn note_sent(&mut self, now: Instant) {
        self.answer_clock = Some(now);
        self.deadline_anchor.get_or_insert(now);
    }

    /// Re-send after a stale answer. Moves only the answer clock.
    pub fn note_resent(&mut self, now: Instant) {
        self.answer_clock = Some(now);
    }

    /// The first unanswered probe of the current streak, when one is armed.
    pub fn deadline_anchor(&self) -> Option<Instant> {
        self.deadline_anchor
    }

    /// Arm the dead-peer deadline without an outstanding answer clock. Used
    /// when a paused session resumes a streak across an internal handoff.
    pub fn arm_deadline(&mut self, since: Instant) {
        self.deadline_anchor = Some(since);
    }

    /// True while the unreliable-probe penalty is still running.
    pub fn disabled(&self) -> bool {
        self.disabled_until
            .is_some_and(|until| Instant::now() < until)
    }

    /// Consecutive oversized answers seen so far, for diagnostics/tests.
    pub fn full_answers(&self) -> u8 {
        self.full_answers
    }

    /// True once the first unanswered probe of the streak is older than the
    /// shared deadline.
    pub fn is_dead(&self, now: Instant) -> bool {
        self.deadline_anchor
            .is_some_and(|since| now.saturating_duration_since(since) > PROBE_TIMEOUT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn stats_interval_waits_a_full_second_and_skips_missed_ticks() {
        let mut interval = stats_interval();
        // A freshly reset interval does not fire in the first 100 ms.
        assert!(
            tokio::time::timeout(Duration::from_millis(100), interval.tick())
                .await
                .is_err()
        );
        // Finish the first second; exactly one sample lands.
        tokio::time::advance(STATS_TICK - Duration::from_millis(100)).await;
        interval.tick().await;
        // Two missed seconds produce one tick, not two bursts.
        tokio::time::advance(STATS_TICK * 2).await;
        interval.tick().await;
        assert!(
            tokio::time::timeout(Duration::from_millis(1), interval.tick())
                .await
                .is_err()
        );
    }

    #[test]
    fn probe_deadline_is_anchored_once_and_resend_does_not_move_it() {
        let mut probe = LivenessProbe::default();
        let first = Instant::now() - PROBE_STALE;
        probe.note_sent(first);
        // A stale re-send refreshes only the answer clock.
        probe.note_resent(Instant::now() - PROBE_STALE / 2);
        assert!(!probe.is_dead(Instant::now()));
        assert_eq!(probe.deadline_anchor(), Some(first));
        // Once the FIRST probe's budget is spent, the streak is dead even
        // though the re-send was recent.
        probe.arm_deadline(Instant::now() - PROBE_TIMEOUT - Duration::from_millis(1));
        assert!(probe.is_dead(Instant::now()));
    }

    #[test]
    fn oversized_answers_disable_after_two_strikes_and_an_answer_clears_deadline() {
        let mut probe = LivenessProbe::default();
        probe.note_sent(Instant::now());
        probe.clear_deadline(); // the answer header arrived
        probe.note_answer(true);
        assert!(!probe.disabled());
        assert_eq!(probe.full_answers(), 1);
        probe.note_sent(Instant::now());
        probe.clear_deadline();
        probe.note_answer(true);
        assert!(probe.disabled());
        assert!(!probe.is_dead(Instant::now()));
        probe.note_sent(Instant::now());
        probe.clear_deadline();
        probe.note_answer(false); // a clean answer also lifts the penalty
        assert_eq!(probe.full_answers(), 0);
        assert!(!probe.disabled(), "a normal answer re-arms the probe");
    }

    #[test]
    fn the_probe_penalty_expires_on_its_own() {
        let mut probe = LivenessProbe::default();
        probe.note_answer(true);
        probe.note_answer(true);
        assert!(probe.disabled());
        // Simulate the cooldown elapsing (a real 30 s sleep would make the
        // suite uselessly slow; the check is on the expiry arithmetic).
        probe.disabled_until = Some(Instant::now() - Duration::from_millis(1));
        assert!(
            !probe.disabled(),
            "a long session must not lose dead-peer detection forever"
        );
    }
}
