//! Concurrent local protocol endurance. Neither endpoint is a real desktop.
mod common;
use common::*;
use std::time::{Duration, Instant};
use vnc_core::types::{ClientCommand, Rect, SessionState};

async fn exercise(id: u16, seconds: u64) {
    let server = MockServer::start(MockConfig::new().size(640, 480).flood(
        vec![
            RectSpec::Raw {
                rect: Rect::new(0, 0, 32, 32),
                colour: [255, 0, 0],
            },
            RectSpec::Raw {
                rect: Rect::new(32, 0, 32, 32),
                colour: [0, 255, 0],
            },
        ],
        Duration::from_millis(50),
    ))
    .await;
    let start = Instant::now();
    let (handle, mut events) = spawn_session(options(server.port()));
    events.wait_connected(DEFAULT_TIMEOUT).await;
    let connect = start.elapsed().as_micros();
    let run = Instant::now();
    let mut next = Duration::ZERO;
    let mut count = 0u64;
    while run.elapsed() < Duration::from_secs(seconds) {
        let (rects, _) = events.wait_framebuffer(DEFAULT_TIMEOUT).await;
        assert_eq!(rects.len(), 2);
        count += 1;
        // Recording every decoded RGBA buffer would measure the assertion log.
        events.seen.clear();
        if count == 1 {
            println!("CONNECT,{id},{connect},{}", start.elapsed().as_micros());
        }
        if run.elapsed() >= next {
            let sent = Instant::now();
            for down in [true, false] {
                send(
                    &handle,
                    ClientCommand::Pointer {
                        x: id,
                        y: 7,
                        button_mask: u16::from(down),
                    },
                )
                .await;
                send(
                    &handle,
                    ClientCommand::Key {
                        keysym: 97,
                        keycode: Default::default(),
                        down,
                    },
                )
                .await;
            }
            tokio::time::timeout(DEFAULT_TIMEOUT, async {
                while server.key_events().len() < 2 || server.pointer_events().len() < 2 {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
            .await
            .unwrap();
            assert_eq!(server.key_events(), vec![(97, true), (97, false)]);
            assert_eq!(server.pointer_events(), vec![(id, 7, 1), (id, 7, 0)]);
            println!(
                "INTERVAL,{id},{},{count},{},{}",
                run.elapsed().as_millis(),
                server.updates_sent(),
                sent.elapsed().as_micros()
            );
            server.clear_verified_messages();
            next = run.elapsed() + Duration::from_secs(5);
        }
    }
    assert!(count >= seconds * 5);
    send(&handle, ClientCommand::Disconnect).await;
    events
        .wait_state(DEFAULT_TIMEOUT, "disconnected", |s| {
            matches!(s, SessionState::Disconnected { .. }).then_some(())
        })
        .await;
    println!(
        "END,{id},{count},{},{}",
        server.updates_sent(),
        run.elapsed().as_millis()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "deliberate two-session run, 3600 seconds by default"]
async fn concurrent_endurance() {
    let seconds = std::env::var("SOAK_SECONDS")
        .map(|s| s.parse::<u64>().unwrap())
        .unwrap_or(3600);
    assert!(seconds > 0);
    tokio::join!(exercise(1, seconds), exercise(2, seconds));
}
