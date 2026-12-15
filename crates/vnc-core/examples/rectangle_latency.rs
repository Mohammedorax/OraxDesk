//! Local RFB probe. Hold a single Raw rectangle open across a complete
//! button/key sequence. The mock server never controls the actual desktop.
#[path = "../tests/common/mock_server.rs"]
mod mock_server;
use mock_server::{MockConfig, MockServer};
use std::time::{Duration, Instant};
use tokio::{
    sync::mpsc,
    time::{sleep, timeout},
};
use vnc_core::{
    types::{ClientCommand, ConnectOptions, SessionEvent, SessionState},
    Session,
};

#[tokio::main(flavor = "multi_thread", worker_threads = 3)]
async fn main() {
    let server = MockServer::start(MockConfig::new().size(1920, 1080)).await;
    let mut opts = ConnectOptions::vnc("127.0.0.1", server.port());
    opts.vnc_mut().allow_insecure = true;
    let (tx, mut rx) = mpsc::channel(128);
    let start = Instant::now();
    let handle = Session::spawn("local-rfb-probe".into(), opts, tx);
    timeout(Duration::from_secs(8), async {
        while !matches!(
            rx.recv().await.unwrap(),
            SessionEvent::StateChanged(SessionState::Connected)
        ) {}
    })
    .await
    .unwrap();
    println!("connected,{}", start.elapsed().as_micros());
    sleep(Duration::from_millis(150)).await;
    for i in 0..16u16 {
        let mut header = vec![0, 0, 0, 1, 0, 0, 0, 0, 7, 128, 4, 56, 0, 0, 0, 0];
        header.resize(16 + 4096, 0);
        let tail = vec![0; 1920 * 1080 * 4 - 4096];
        server.send_raw(header);
        sleep(Duration::from_millis(30)).await;
        let now = Instant::now();
        for down in [true, false] {
            handle
                .send(ClientCommand::Pointer {
                    x: i,
                    y: 10,
                    button_mask: u16::from(down),
                })
                .await
                .unwrap();
            handle
                .send(ClientCommand::Key {
                    keysym: 97,
                    keycode: Default::default(),
                    down,
                })
                .await
                .unwrap();
        }
        let wait = async {
            let n = usize::from(i) * 2 + 2;
            while server.key_events().len() < n || server.pointer_events().len() < n {
                sleep(Duration::from_millis(1)).await;
            }
            assert_eq!(&server.key_events()[n - 2..], &[(97, true), (97, false)]);
            assert_eq!(&server.pointer_events()[n - 2..], &[(i, 10, 1), (i, 10, 0)]);
            now.elapsed().as_micros()
        };
        let (us, ()) = tokio::join!(timeout(Duration::from_secs(4), wait), async {
            sleep(Duration::from_millis(100)).await;
            server.send_raw(tail);
        });
        println!("input,{i},{}", us.unwrap());
        sleep(Duration::from_millis(85)).await;
        while rx.try_recv().is_ok() {}
    }
    handle.send(ClientCommand::Disconnect).await.unwrap();
}
