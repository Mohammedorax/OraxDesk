//! Sustained-load soak: a session under a continuous update stream stays
//! connected, keeps delivering frames for the whole window, and tears down
//! cleanly — the long-session confidence the rest of the suite cannot give,
//! because every other test is over in milliseconds.
//!
//! Deliberately `#[ignore]`d, like the keychain and live-server tests:
//!
//! ```sh
//! SOAK_SECONDS=300 cargo test -p vnc-core --test soak -- --ignored --nocapture
//! ```
//!
//! The default 20 s keeps a manual run cheap. A CI soak job can raise
//! `SOAK_SECONDS` into the tens of minutes; the assertions below do not
//! change with the window.
//!
//! What it asserts, and what it does not: frames keep ARRIVING (a stalled
//! loop or a decode panic ends the test) and teardown completes. It does not
//! measure RSS — an allocator-level check needs a counter hook the crate does
//! not have, and a wrong number is worse than no number. The queue bounds
//! that matter for memory (the per-update byte budget in `run_loop`, the
//! renderer's pending caps) have their own unit tests.

mod common;

use std::time::Duration;

use common::*;

use vnc_core::types::{ClientCommand, Rect, SessionState};

const RED: Rgb = [255, 0, 0];
const GREEN: Rgb = [0, 255, 0];

#[tokio::test]
#[ignore = "sustained-load soak; run deliberately with --ignored"]
async fn a_flooded_session_stays_healthy_and_tears_down_cleanly() {
    let seconds: u64 = std::env::var("SOAK_SECONDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(20);

    let a = Rect {
        x: 0,
        y: 0,
        width: 32,
        height: 32,
    };
    let b = Rect {
        x: 32,
        y: 0,
        width: 32,
        height: 32,
    };
    // A stateless-encoding flood at 20 Hz: enough traffic to keep the read
    // branch busy continuously, which is exactly the condition that hid the
    // responsiveness defects (see `responsiveness.rs`).
    let server = MockServer::start(
        MockConfig::new()
            .security(&[SEC_NONE])
            .size(640, 480)
            .flood(
                vec![
                    RectSpec::Raw {
                        rect: a,
                        colour: RED,
                    },
                    RectSpec::Raw {
                        rect: b,
                        colour: GREEN,
                    },
                ],
                Duration::from_millis(50),
            ),
    )
    .await;

    let (handle, mut events) = spawn_session(options(server.port()));
    events.wait_connected(DEFAULT_TIMEOUT).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds);
    let mut frames = 0usize;
    let mut rects = 0usize;
    while tokio::time::Instant::now() < deadline {
        let (delivered, _damage) = events.wait_framebuffer(Duration::from_secs(10)).await;
        frames += 1;
        rects += delivered.len();
    }
    assert!(frames > 0, "no framebuffer arrived in {seconds}s");
    // 20 Hz of two-rect updates: a delivered count anywhere near the floor
    // means the pipeline stalled and recovered, which is a finding.
    let floor = seconds as usize * 5;
    assert!(
        frames >= floor,
        "only {frames} frames in {seconds}s (expected at least {floor}): the pipeline is stalling under load"
    );

    // Teardown must be prompt and complete: no panic, no hang, no half-open
    // session left behind — the failure mode a soak is uniquely able to find.
    send(&handle, ClientCommand::Disconnect).await;
    events
        .wait_state(Duration::from_secs(10), "disconnected", |s| match s {
            SessionState::Disconnected { .. } => Some(()),
            _ => None,
        })
        .await;

    println!("soak ok: {frames} frames / {rects} rects over {seconds}s");
}

/// Resource growth across repeated connect/disconnect cycles.
///
/// The original soak counts frames but explicitly declines to measure memory.
/// This samples the resident working set on Linux or Windows and reports a
/// skip on other platforms.
/// It is `#[ignore]`d so the normal suite stays fast:
///
/// ```sh
/// SOAK_CYCLES=60 cargo test -p vnc-core --test soak -- --ignored --nocapture
/// ```
#[tokio::test]
#[ignore = "reconnect resource-growth soak; run deliberately with --ignored"]
async fn repeated_connections_do_not_grow_memory_without_bound() {
    if !cfg!(any(target_os = "linux", target_os = "windows")) {
        println!("SKIP resource-growth soak: RSS sampling is available on Linux and Windows");
        return;
    }
    let cycles: usize = std::env::var("SOAK_CYCLES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(40);

    fn rss_kb() -> Option<u64> {
        if cfg!(target_os = "windows") {
            let command = format!("(Get-Process -Id {}).WorkingSet64", std::process::id());
            let output = std::process::Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command", &command])
                .output()
                .ok()?;
            if !output.status.success() {
                return None;
            }
            return Some(
                std::str::from_utf8(&output.stdout)
                    .ok()?
                    .trim()
                    .parse::<u64>()
                    .ok()?
                    / 1024,
            );
        }
        let text = std::fs::read_to_string("/proc/self/status").ok()?;
        text.lines().find_map(|line| {
            line.strip_prefix("VmRSS:")?
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        })
    }

    let mut samples = Vec::new();
    for i in 0..cycles {
        let server = MockServer::start(MockConfig::new().security(&[SEC_NONE]).size(64, 48)).await;
        let (handle, mut events) = spawn_session(options(server.port()));
        events.wait_connected(DEFAULT_TIMEOUT).await;
        send(&handle, ClientCommand::Disconnect).await;
        events
            .wait_state(Duration::from_secs(10), "disconnected", |s| match s {
                SessionState::Disconnected { .. } => Some(()),
                _ => None,
            })
            .await;
        drop(handle);
        drop(server);
        if i % 5 == 4 {
            if let Some(kb) = rss_kb() {
                samples.push(kb);
            }
        }
    }
    assert!(
        samples.len() >= 3,
        "need at least 15 cycles and three RSS samples"
    );
    // Allow warm-up, then require the trend to plateau. A linear leak per
    // connection would keep climbing past this bound.
    let warm = samples[1];
    let last = *samples.last().expect("samples exist");
    let ceiling = warm.saturating_mul(3) / 2 + 16 * 1024;
    assert!(
        last <= ceiling,
        "RSS grew from {warm} KiB to {last} KiB after {cycles} cycles (ceiling {ceiling}): possible session leak"
    );
    println!("resource-growth ok: {warm} -> {last} KiB over {cycles} cycles");
}
