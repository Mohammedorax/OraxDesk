//! A paired computer can go offline, return, and take OraxDesk's input again
//! through the same viewer handle. Uses public discovery like the desktop app.
use boundary_driver::BoundaryDriver;
use boundary_session::{
    unattended::{self, Access, Notice},
    Desktop, Frame, HostOptions, Input,
};
use remote_core::{
    ClientCommand, ConnectOptions, ProtocolDriver, ProtocolEvent, SessionEvent, SessionState,
};
use std::{
    path::{Path, PathBuf},
    process::{Child, Command},
    time::Duration,
};
use tokio::{sync::mpsc, time::timeout};

struct Fake(PathBuf);
impl Desktop for Fake {
    fn capture(&mut self) -> anyhow::Result<Frame> {
        Ok(Frame {
            captured_ms: None,
            width: 4,
            height: 4,
            rgba: vec![9; 64],
        })
    }

    fn input(&mut self, input: Input) -> anyhow::Result<()> {
        if let Input::Move { x, .. } = input {
            let pixel = (x * 3.0).round() as u8;
            std::fs::write(
                self.0.with_extension(format!("input-{pixel}")),
                b"received pointer",
            )?;
        }
        Ok(())
    }

    fn release(&mut self) {}
}

const HOST_DIR: &str = "ORAX_RECOVERY_TEST_HOST_DIR";
const HOST_PHASE: &str = "ORAX_RECOVERY_TEST_HOST_PHASE";

struct HostProcess(Child);

impl HostProcess {
    fn start(dir: &Path, phase: &str) -> Self {
        Self(
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "recovery_test_host", "--ignored", "--nocapture"])
                .env(HOST_DIR, dir)
                .env(HOST_PHASE, phase)
                .spawn()
                .unwrap(),
        )
    }
}

impl Drop for HostProcess {
    fn drop(&mut self) {
        // Kill this test's synthetic host without a protocol close, as with a lost link.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
#[ignore = "child process for the paired recovery test"]
async fn recovery_test_host() {
    let Some(dir) = std::env::var_os(HOST_DIR).map(PathBuf::from) else {
        return;
    };
    let phase = std::env::var(HOST_PHASE).unwrap();
    let marker = dir.join(format!("{phase}.input"));
    let key = unattended::load_or_create_key(&dir.join("machine.key")).unwrap();
    let mut listener = unattended::listen(
        HostOptions::default(),
        key,
        dir.join("access.json"),
        move || Ok(Box::new(Fake(marker.clone()))),
    );
    loop {
        match listener.notices.recv().await.unwrap() {
            Notice::Ready { .. } => {
                std::fs::write(dir.join(format!("{phase}.ready")), b"ready").unwrap()
            }
            Notice::Connected { session, .. } => {
                // Keep the accepted session alive until the parent test stops this process.
                let _session = session;
                std::future::pending::<()>().await;
            }
            Notice::Finished(result) => panic!("synthetic host stopped: {result:?}"),
            _ => {}
        }
    }
}

async fn wait_for_marker(marker: &Path) {
    timeout(Duration::from_secs(15), async {
        while !marker.is_file() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {}", marker.display()));
}

async fn wait_for_control_and_frame(rx: &mut mpsc::Receiver<SessionEvent>) {
    let mut control = None;
    loop {
        match rx.recv().await.unwrap() {
            SessionEvent::Protocol(ProtocolEvent::Boundary {
                control: allowed, ..
            }) => control = Some(allowed),
            SessionEvent::FramebufferUpdate { .. } => {
                assert_eq!(
                    control,
                    Some(true),
                    "the paired control grant must be active"
                );
                return;
            }
            SessionEvent::StateChanged(SessionState::Disconnected { reason, .. }) => {
                panic!("{reason}")
            }
            _ => {}
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "uses the public relay and discovery"]
async fn a_paired_computer_recovers_after_a_failed_redial_and_takes_input_again() {
    timeout(Duration::from_secs(180), async {
        let dir = std::env::temp_dir().join(format!("boundary-recovery-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let machine_key = unattended::load_or_create_key(&dir.join("machine.key")).unwrap();
        let machine = unattended::machine_id(&machine_key);
        let helper = unattended::SecretKey::generate();
        let mut access = Access::default();
        access.enabled = true;
        access
            .trust(&helper.public().to_string(), "OraxDesk", true)
            .unwrap();
        access.save(&dir.join("access.json")).unwrap();

        let initial_host = HostProcess::start(&dir, "initial");
        wait_for_marker(&dir.join("initial.ready")).await;
        let driver = BoundaryDriver::default();
        driver.set_identity(helper);
        let (tx, mut rx) = mpsc::channel(64);
        let viewer = driver
            .spawn("paired".into(), ConnectOptions::boundary(machine), tx)
            .unwrap();
        wait_for_control_and_frame(&mut rx).await;
        viewer
            .send(ClientCommand::Pointer {
                x: 1,
                y: 1,
                button_mask: 0,
            })
            .await
            .unwrap();
        wait_for_marker(&dir.join("initial.input-1")).await;
        viewer.send(ClientCommand::SetViewOnly(true)).await.unwrap();
        let initial_forbidden = dir.join("initial.input-2");
        viewer
            .send(ClientCommand::Pointer {
                x: 2,
                y: 2,
                button_mask: 0,
            })
            .await
            .unwrap();
        assert!(
            timeout(Duration::from_secs(1), wait_for_marker(&initial_forbidden))
                .await
                .is_err()
        );
        drop(initial_host);

        // The host stays offline until at least one automatic redial has failed.
        loop {
            match rx.recv().await.unwrap() {
                SessionEvent::StateChanged(SessionState::Reconnecting { attempt: 2, .. }) => break,
                SessionEvent::StateChanged(SessionState::Disconnected { reason, .. }) => {
                    panic!("the viewer stopped while the host was offline: {reason}")
                }
                _ => {}
            }
        }

        let recovered_host = HostProcess::start(&dir, "recovered");
        wait_for_marker(&dir.join("recovered.ready")).await;
        wait_for_control_and_frame(&mut rx).await;
        let recovered_forbidden = dir.join("recovered.input-2");
        viewer
            .send(ClientCommand::Pointer {
                x: 2,
                y: 2,
                button_mask: 0,
            })
            .await
            .unwrap();
        assert!(
            timeout(
                Duration::from_secs(1),
                wait_for_marker(&recovered_forbidden)
            )
            .await
            .is_err(),
            "the local view-only setting must block input after reconnection"
        );
        viewer
            .send(ClientCommand::SetViewOnly(false))
            .await
            .unwrap();
        viewer
            .send(ClientCommand::Pointer {
                x: 3,
                y: 2,
                button_mask: 0,
            })
            .await
            .unwrap();
        wait_for_marker(&dir.join("recovered.input-3")).await;
        assert!(!recovered_forbidden.is_file());
        viewer.shutdown();
        drop(recovered_host);
        let _ = std::fs::remove_dir_all(dir);
    })
    .await
    .expect("timed out recovering the original viewer");
}
