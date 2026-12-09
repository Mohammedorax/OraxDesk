//! Unattended access end to end, over real encrypted connections on this
//! machine: pairing during an attended session, then a paired helper, an
//! unknown one, the password, the lockout and the off switch.

use boundary_session::{
    Approval, Desktop, Event, Frame, HostOptions, Input, ScreenQuality, Session,
    unattended::{self, Access, Notice},
};
use std::{path::PathBuf, time::Duration};
use tokio::time::timeout;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn desktop_receiver_asks_for_approval_with_no_access_file() -> anyhow::Result<()> {
    timeout(Duration::from_secs(15), async {
        let dir = tempfile::tempdir()?;
        let access_path = dir.path().join("access.json");
        let mut listener = unattended::listen_with_requests(
            local(),
            unattended::SecretKey::generate(),
            access_path.clone(),
            || Ok(Box::new(Fake)),
        );
        let address = loop {
            match listener.notices.recv().await {
                Some(Notice::Ready { address, .. }) => break address,
                Some(Notice::Finished(result)) => panic!("listener ended: {result:?}"),
                Some(_) => {}
                None => panic!("listener stopped"),
            }
        };
        assert!(unattended::check_receiver_at(address.clone(), local()).await?);
        assert!(
            listener.notices.try_recv().is_err(),
            "A readiness check sent an approval request"
        );
        let helper = unattended::connect_to(
            Ok(address),
            "Request test".into(),
            None,
            unattended::SecretKey::generate(),
            local(),
        );
        loop {
            match listener.notices.recv().await {
                Some(Notice::Ask { answer, .. }) => {
                    assert!(
                        answer
                            .send(unattended::Asked {
                                approval: Approval::View,
                                tools: false,
                                grants: None,
                                pair: false,
                            })
                            .is_ok()
                    );
                    break;
                }
                Some(Notice::Refused { reason, .. }) => panic!("unexpected refusal: {reason}"),
                Some(_) => {}
                None => panic!("listener stopped"),
            }
        }
        assert!(!outcome(helper).await.map_err(anyhow::Error::msg)?);
        assert!(!access_path.exists());
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn upload_resumes_with_the_same_helper_after_reconnect() -> anyhow::Result<()> {
    use boundary_session::tools::{Reply, Request};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    const ID: &str = "2a171c6c-6d65-4b63-b62f-dced1d174fab";
    const CHUNK_BYTES: usize = 256 * 1024;
    const CHUNKS: usize = 128;
    const SPLIT: usize = CHUNKS / 2;
    let size = (CHUNK_BYTES * CHUNKS) as u64;
    let split_at = (CHUNK_BYTES * SPLIT) as u64;
    timeout(Duration::from_secs(90), async {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("received.bin");
        let access_path = dir.path().join("access.json");
        let key = unattended::SecretKey::generate();
        let other_key = unattended::SecretKey::generate();
        let mut access = Access::default();
        access.enabled = true;
        for peer in [&key, &other_key] {
            let id = peer.public().to_string();
            access.trust(&id, "Helper", true)?;
            assert!(access.allow_tools(&id, true));
        }
        access.save(&access_path)?;
        let mut listener = unattended::listen(
            local(),
            unattended::SecretKey::generate(),
            access_path,
            || Ok(Box::new(OutageDesktop { moved: false })),
        );
        let address = loop {
            if let Some(Notice::Ready { address, .. }) = listener.notices.recv().await {
                break address;
            }
        };
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let registry_url = format!("http://{}", server.local_addr()?);
        let serving = tokio::spawn(async move {
            while let Ok((mut stream, _)) = server.accept().await {
                tokio::spawn(async move {
                    let health_request = {
                        let mut reader = BufReader::new(&mut stream);
                        let mut header = Vec::new();
                        reader.read_until(b'\n', &mut header).await?;
                        let health_request = header.starts_with(b"GET /healthz ");
                        loop {
                            header.clear();
                            if reader.read_until(b'\n', &mut header).await? == 0
                                || header == b"\r\n"
                            {
                                break;
                            }
                        }
                        health_request
                    };
                    let (status, body) = if health_request {
                        ("200 OK", r#"{"status":"ok","api":"v1","db":"ok"}"#)
                    } else {
                        ("404 Not Found", "{}")
                    };
                    let response = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    stream.write_all(response.as_bytes()).await?;
                    stream.shutdown().await
                });
            }
        });
        let connect = |key| {
            unattended::connect_to_with_tools(
                Ok(address.clone()),
                "Helper".into(),
                None,
                key,
                HostOptions {
                    directory: Some(boundary_session::DirectoryOptions {
                        url: registry_url.clone(), signing_key: None,
                    }),
                    ..local()
                },
            )
        };
        async fn connected(
            viewer: &mut Session,
        ) -> anyhow::Result<boundary_session::tools::Client> {
            loop {
                match viewer.events.recv().await {
                    Some(Event::Connected { .. }) => {
                        return viewer
                            .tools()
                            .ok_or_else(|| anyhow::anyhow!("Files unavailable"));
                    }
                    Some(Event::Finished(result)) => anyhow::bail!("Session ended: {result:?}"),
                    None => anyhow::bail!("Session ended"),
                    _ => {}
                }
            }
        }
        let begin = |version: &str| Request::BeginUploadResume {
            id: ID.into(),
            target: target.to_string_lossy().into_owned(),
            size,
            version: version.into(),
        };
        let budget = Duration::from_secs(3);
        let mut first = connect(key.clone());
        let first_client = connected(&mut first).await?;
        let registry = orax_registry::Client::new(&registry_url)?;
        let health = registry.health().await
            .map_err(|error| anyhow::anyhow!("The isolated registry did not start: {error:#}"))?;
        assert_eq!(health.status, "ok");
        let mut registry_server = Some(serving);
        assert!(first_client.supports_upload_resume());
        assert!(matches!(
            first_client.call(&begin("v1"), &[], budget).await?.0,
            Reply::UploadOffset(0)
        ));
        let write = |offset| Request::WriteUploadResume {
            id: ID.into(),
            offset,
        };
        for chunk in 0..SPLIT {
            if chunk == 1 {
                // Only this fixture's HTTP listener goes away. The same
                // authenticated transport must still accept the rest.
                let task = registry_server.take().expect("registry fixture was running");
                task.abort();
                assert!(task.await.unwrap_err().is_cancelled());
                assert!(registry.health().await.is_err());
                first.input(Input::Move { x: 1.0, y: 1.0 })?;
                first.frames.wait_for(|frame| {
                    frame.as_ref().is_some_and(|frame| frame.rgba[0] < 100)
                }).await?;
            }
            let offset = (chunk * CHUNK_BYTES) as u64;
            let data = vec![chunk as u8; CHUNK_BYTES];
            assert!(matches!(
                first_client.call(&write(offset), &data, budget).await?.0,
                Reply::UploadOffset(written) if written == offset + CHUNK_BYTES as u64
            ));
        }
        assert!(!target.exists());
        first.stop();
        drop(first);
        drop(first_client);

        let mut other = connect(other_key);
        let other_client = connected(&mut other).await?;
        assert!(matches!(
            other_client.call(&write(split_at), b"BAD", budget).await?.0,
            Reply::Failed(_)
        ));
        other.stop();

        let mut retried = connect(key);
        let client = connected(&mut retried).await?;
        assert!(matches!(
            client.call(&begin("changed"), &[], budget).await?.0,
            Reply::Failed(_)
        ));
        assert!(matches!(
            client.call(&begin("v1"), &[], budget).await?.0,
            Reply::UploadOffset(offset) if offset == split_at
        ));
        for chunk in SPLIT..CHUNKS {
            let offset = (chunk * CHUNK_BYTES) as u64;
            let data = vec![chunk as u8; CHUNK_BYTES];
            assert!(matches!(
                client.call(&write(offset), &data, budget).await?.0,
                Reply::UploadOffset(written) if written == offset + CHUNK_BYTES as u64
            ));
        }
        let finish = Request::FinishUploadResume { id: ID.into() };
        for _ in 0..2 {
            assert!(matches!(
                client.call(&finish, &[], budget).await?.0,
                Reply::Path(_)
            ));
        }
        let mut receiving_sessions = 0;
        let mut receiver = loop {
            match listener.notices.recv().await {
                Some(Notice::Connected { session, .. }) => {
                    receiving_sessions += 1;
                    if receiving_sessions == 3 {
                        break session;
                    }
                }
                Some(Notice::Finished(result)) => panic!("listener ended: {result:?}"),
                Some(_) => {}
                None => panic!("listener stopped"),
            }
        };
        loop {
            match receiver.events.recv().await {
                Some(Event::ReceivedFile(path)) => {
                    assert_eq!(PathBuf::from(path).canonicalize()?, target.canonicalize()?);
                    break;
                }
                Some(Event::Finished(result)) => panic!("receiver ended: {result:?}"),
                Some(_) => {}
                None => panic!("receiver stopped"),
            }
        }
        let received = std::fs::read(target)?;
        assert_eq!(received.len() as u64, size);
        for (chunk, bytes) in received.chunks_exact(CHUNK_BYTES).enumerate() {
            assert!(
                bytes.iter().all(|byte| *byte == chunk as u8),
                "chunk {chunk}"
            );
        }
        assert!(client.supports_file_integrity());
        let corrupt_target = dir.path().join("corrupt.bin");
        const CORRUPT_ID: &str = "50f1a627-b6cb-4ba0-b677-6a6a639456e5";
        // SHA-256 of "abc" must reject a same-length corrupt upload.
        let expected = "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(matches!(
            client
                .call(
                    &Request::BeginUploadResume {
                        id: CORRUPT_ID.into(),
                        target: corrupt_target.to_string_lossy().into_owned(),
                        size: 3,
                        version: expected.into(),
                    },
                    &[],
                    budget
                )
                .await?
                .0,
            Reply::UploadOffset(0)
        ));
        assert!(matches!(
            client
                .call(
                    &Request::WriteUploadResume {
                        id: CORRUPT_ID.into(),
                        offset: 0,
                    },
                    b"bad",
                    budget
                )
                .await?
                .0,
            Reply::UploadOffset(3)
        ));
        assert!(matches!(
            client
                .call(
                    &Request::FinishUploadResume {
                        id: CORRUPT_ID.into()
                    },
                    &[],
                    budget
                )
                .await?
                .0,
            Reply::Failed(_)
        ));
        assert!(!corrupt_target.exists());
        listener.stop();
        Ok(())
    })
    .await?
}

struct OutageDesktop {
    moved: bool,
}

impl Desktop for OutageDesktop {
    fn capture(&mut self) -> anyhow::Result<Frame> {
        let mut frame = Fake.capture()?;
        if self.moved {
            frame.rgba.fill(64);
        }
        Ok(frame)
    }

    fn input(&mut self, input: Input) -> anyhow::Result<()> {
        if matches!(input, Input::Move { .. }) {
            self.moved = true;
        }
        Ok(())
    }

    fn release(&mut self) {}
}

struct Fake;
impl Desktop for Fake {
    fn capture(&mut self) -> anyhow::Result<Frame> {
        Ok(Frame {
            captured_ms: None,
            width: 1440,
            height: 8,
            // A captured desktop is opaque. Keep this fixture equivalent
            // through both lossless region PNG and legacy JPEG transport.
            rgba: [200, 200, 200, 255].repeat(1440 * 8),
        })
    }
    fn input(&mut self, _: Input) -> anyhow::Result<()> {
        Ok(())
    }
    fn release(&mut self) {}
}

fn local() -> HostOptions {
    HostOptions {
        relay: false,
        relay_url: None,
        bind_ip: None,
        directory: None,
    }
}
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "boundary-unattended-{name}-{}-{}",
        std::process::id(),
        unattended_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
fn unattended_nanos() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

/// Wait for a helper session to end, and say how.
async fn outcome(mut session: Session) -> Result<bool, String> {
    connection_outcome(&mut session).await
}

async fn connection_outcome(session: &mut Session) -> Result<bool, String> {
    loop {
        match session.events.recv().await {
            Some(Event::Connected { control, .. }) => return Ok(control),
            Some(Event::Finished(Err(error))) => return Err(format!("{error:#}")),
            Some(Event::Finished(Ok(()))) | None => return Err("ended without a word".into()),
            _ => {}
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_helper_paired_in_person_comes_back_unattended_and_others_are_refused() {
    timeout(Duration::from_secs(60), async {
        let dir = scratch("flow");
        let machine_key = unattended::load_or_create_key(&dir.join("machine.key")).unwrap();
        let again = unattended::load_or_create_key(&dir.join("machine.key")).unwrap();
        assert_eq!(
            unattended::machine_id(&machine_key),
            unattended::machine_id(&again),
            "the identity lasts"
        );
        let helper_key = unattended::load_or_create_key(&dir.join("helper.key")).unwrap();
        let access_path = dir.join("access.json");

        // 1. An ordinary attended session, where the person pairs the helper.
        let mut host = boundary_session::host(local(), || Ok(Box::new(Fake)));
        let ticket = loop {
            if let Some(Event::Invitation(t)) = host.events.recv().await {
                break t;
            }
        };
        let mut helper =
            boundary_session::viewer_as(ticket, "Godwin".into(), local(), Some(helper_key.clone()));
        let peer = loop {
            match host.events.recv().await {
                Some(Event::Approval { answer, .. }) => {
                    let _ = answer.send(Approval::Control);
                }
                Some(Event::Connected { peer, .. }) => break peer,
                _ => {}
            }
        };
        assert_eq!(
            peer,
            helper_key.public().to_string(),
            "the host sees the helper's lasting key"
        );
        let mut access = Access::default();
        access.enabled = true;
        access.trust(&peer, "Godwin", true).unwrap();
        access.save(&access_path).unwrap();
        let machine = unattended::machine_id(&machine_key);
        host.offer_pairing(machine.clone(), "Office PC".into())
            .unwrap();
        let (paired_id, paired_name) = loop {
            if let Some(Event::Paired { machine, name }) = helper.events.recv().await {
                break (machine, name);
            }
        };
        assert_eq!(
            (paired_id.as_str(), paired_name.as_str()),
            (machine.as_str(), "Office PC")
        );
        host.stop();
        helper.stop();

        // 2. The machine listens unattended.
        let mut listener = unattended::listen(local(), machine_key, access_path.clone(), || {
            Ok(Box::new(Fake))
        });
        let address = loop {
            match listener.notices.recv().await {
                Some(Notice::Ready {
                    address,
                    machine: id,
                }) => {
                    assert_eq!(id, machine);
                    break address;
                }
                Some(Notice::Finished(result)) => panic!("listener ended: {result:?}"),
                _ => {}
            }
        };

        // 3. The paired helper gets in with no password and sees the screen.
        let mut paired = unattended::connect_to(
            Ok(address.clone()),
            "Godwin".into(),
            None,
            helper_key.clone(),
            local(),
        );
        let held = loop {
            match listener.notices.recv().await {
                Some(Notice::Connected {
                    name,
                    control,
                    session,
                    ..
                }) => {
                    assert_eq!(name, "Godwin");
                    assert!(control, "paired with control");
                    break session;
                }
                Some(Notice::Refused { reason, .. }) => panic!("paired helper refused: {reason}"),
                _ => {}
            }
        };
        loop {
            if paired.frames.has_changed().unwrap_or(false)
                && let Some(frame) = paired.frames.borrow_and_update().as_ref()
            {
                // Region PNG preserves these pixels exactly; legacy JPEG
                // can round the colour, but both must remain opaque.
                assert!(
                    frame
                        .rgba
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .all(|p| p[..3].iter().all(|c| c.abs_diff(200) <= 4) && p[3] == 255),
                    "{:?}",
                    frame.rgba
                );
                assert_eq!(frame.width, 1440);
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // A paired connection negotiates live quality through the existing grant.
        loop {
            match paired.events.recv().await {
                Some(Event::Connected { screen_quality, .. }) => {
                    assert!(screen_quality);
                    break;
                }
                Some(Event::Finished(result)) => panic!("paired helper disconnected: {result:?}"),
                None => panic!("paired helper stopped before connecting"),
                _ => {}
            }
        }
        paired.set_screen_quality(ScreenQuality::Low);
        paired
            .frames
            .wait_for(|frame| frame.as_ref().is_some_and(|frame| frame.width == 1280))
            .await
            .expect("paired helper lost the screen");
        paired.set_screen_quality(ScreenQuality::High);
        paired
            .frames
            .wait_for(|frame| frame.as_ref().is_some_and(|frame| frame.width == 1440))
            .await
            .expect("paired helper lost the screen");
        drop(held);
        paired.stop();

        // 4. A stranger with no password is asked about, and turned away
        //    with a reason when the person declines.
        let stranger = unattended::load_or_create_key(&dir.join("stranger.key")).unwrap();
        let declined = tokio::spawn(outcome(unattended::connect_to(
            Ok(address.clone()),
            "Stranger".into(),
            None,
            stranger.clone(),
            local(),
        )));
        loop {
            match listener.notices.recv().await {
                Some(Notice::Ask { name, answer, .. }) => {
                    assert_eq!(name, "Stranger");
                    // A trusted helper must not wait for the outstanding prompt.
                    let mut returning = unattended::connect_to(
                        Ok(address.clone()),
                        "Godwin".into(),
                        None,
                        helper_key.clone(),
                        local(),
                    );
                    assert_eq!(
                        timeout(Duration::from_secs(8), connection_outcome(&mut returning))
                            .await
                            .unwrap(),
                        Ok(true),
                    );
                    let Some(Notice::Connected {
                        session: returning_host,
                        ..
                    }) = listener.notices.recv().await
                    else {
                        panic!("paired helper did not connect while an approval was pending");
                    };
                    drop(returning);
                    drop(returning_host);
                    let _ = answer.send(unattended::Asked {
                        approval: Approval::Deny,
                        tools: false,
                        grants: None,
                        pair: false,
                    });
                    break;
                }
                Some(Notice::Connected { .. }) => panic!("a stranger got in unasked"),
                _ => {}
            }
        }
        let declined = declined.await.unwrap();
        assert!(
            declined.as_ref().is_err_and(|e| e.contains("declined")),
            "{declined:?}"
        );

        // 4b. Approved and paired, a newcomer gets in, and next time comes
        //     straight in without being asked.
        let newcomer = unattended::load_or_create_key(&dir.join("newcomer.key")).unwrap();
        let approved = tokio::spawn(outcome(unattended::connect_to_with_tools(
            Ok(address.clone()),
            "Newcomer".into(),
            None,
            newcomer.clone(),
            local(),
        )));
        let held = loop {
            match listener.notices.recv().await {
                Some(Notice::Ask { tools, answer, .. }) => {
                    assert!(tools, "the newcomer declared tools");
                    let _ = answer.send(unattended::Asked {
                        approval: Approval::Control,
                        tools: true,
                        grants: None,
                        pair: true,
                    });
                }
                Some(Notice::Connected {
                    name,
                    control,
                    session,
                    ..
                }) => {
                    assert_eq!(name, "Newcomer");
                    assert!(control);
                    assert!(session.tools_allowed());
                    break session;
                }
                // The stranger's refusal from step 4 may still be queued.
                Some(Notice::Refused { name, reason, .. }) if name == "Newcomer" => {
                    panic!("approved newcomer refused: {reason}")
                }
                _ => {}
            }
        };
        assert_eq!(approved.await.unwrap(), Ok(true));
        drop(held);
        let saved = Access::load(&access_path).unwrap();
        let id = newcomer.public().to_string();
        let entry = saved.helpers.iter().find(|h| h.id == id).expect("paired");
        assert!(entry.control && entry.tools);
        let back = tokio::spawn(outcome(unattended::connect_to_with_tools(
            Ok(address.clone()),
            "Newcomer".into(),
            None,
            newcomer.clone(),
            local(),
        )));
        let held = loop {
            match listener.notices.recv().await {
                Some(Notice::Ask { .. }) => panic!("a paired helper was asked again"),
                Some(Notice::Connected { session, .. }) => break session,
                _ => {}
            }
        };
        assert_eq!(back.await.unwrap(), Ok(true));
        drop(held);

        // 5. With a password set, the right one gets in and wrong ones lock it.
        let mut access = Access::load(&access_path).unwrap();
        assert!(access.set_password(Some("short")).is_err(), "too short");
        access.set_password(Some("correct horse battery")).unwrap();
        access.save(&access_path).unwrap();
        let let_in = unattended::connect_to(
            Ok(address.clone()),
            "Stranger".into(),
            Some("correct horse battery".into()),
            stranger.clone(),
            local(),
        );
        let held = loop {
            if let Some(Notice::Connected { session, .. }) = listener.notices.recv().await {
                break session;
            }
        };
        assert!(outcome(let_in).await.is_ok());
        drop(held);
        // A guesser's own budget runs out first: three wrong passwords pause
        // that peer, while a different peer still gets to try. Distributed
        // failures add delay rather than a flat global lockout.
        for _ in 0..3 {
            let wrong = outcome(unattended::connect_to(
                Ok(address.clone()),
                "Guesser".into(),
                Some("wrong password!!".into()),
                stranger.clone(),
                local(),
            ))
            .await;
            assert!(
                wrong.as_ref().is_err_and(|e| e.contains("Wrong password")),
                "{wrong:?}"
            );
        }
        let locked = outcome(unattended::connect_to(
            Ok(address.clone()),
            "Guesser".into(),
            Some("correct horse battery".into()),
            stranger.clone(),
            local(),
        ))
        .await;
        assert!(
            locked.as_ref().is_err_and(|e| e.contains("paused")),
            "{locked:?}"
        );
        // A different key, not just a different display name: the throttle
        // counts the key the handshake proves, so a guesser cannot share a
        // neighbour's budget by renaming itself.
        let neighbour = unattended::load_or_create_key(&dir.join("neighbour.key")).unwrap();
        let someone_else = outcome(unattended::connect_to(
            Ok(address.clone()),
            "AnotherPeer".into(),
            Some("wrong password!!".into()),
            neighbour,
            local(),
        ))
        .await;
        assert!(
            someone_else
                .as_ref()
                .is_err_and(|e| e.contains("Wrong password")),
            "one peer's lockout must not pause everyone: {someone_else:?}"
        );

        // 6. Switched off, even the paired helper is refused, at once.
        let mut access = Access::load(&access_path).unwrap();
        access.enabled = false;
        access.save(&access_path).unwrap();
        let off = outcome(unattended::connect_to(
            Ok(address.clone()),
            "Godwin".into(),
            None,
            helper_key,
            local(),
        ))
        .await;
        assert!(
            off.as_ref().is_err_and(|e| e.contains("switched off")),
            "{off:?}"
        );

        listener.stop();
        let _ = std::fs::remove_dir_all(dir);
    })
    .await
    .expect("unattended flow timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn at_the_sign_in_screen_strangers_are_refused_and_tools_stay_off() {
    timeout(Duration::from_secs(60), async {
        let dir = scratch("login");
        let machine_key = unattended::load_or_create_key(&dir.join("machine.key")).unwrap();
        let friend = unattended::load_or_create_key(&dir.join("friend.key")).unwrap();
        let stranger = unattended::load_or_create_key(&dir.join("stranger.key")).unwrap();
        let access_path = dir.join("access.json");
        let mut access = Access::default();
        access.enabled = true;
        access
            .trust(&friend.public().to_string(), "Friend", true)
            .unwrap();
        access.allow_tools(&friend.public().to_string(), true);
        access.save(&access_path).unwrap();

        let mut listener =
            unattended::listen_at_login(local(), machine_key, access_path, || Ok(Box::new(Fake)));
        let address = loop {
            match listener.notices.recv().await {
                Some(Notice::Ready { address, .. }) => break address,
                Some(Notice::Finished(result)) => panic!("listener ended: {result:?}"),
                _ => {}
            }
        };

        // Paired, with tools allowed in access.json: in, but without tools.
        let paired = tokio::spawn(outcome(unattended::connect_to_with_tools(
            Ok(address.clone()),
            "Friend".into(),
            None,
            friend,
            local(),
        )));
        let held = loop {
            match listener.notices.recv().await {
                Some(Notice::Connected { session, .. }) => {
                    assert!(!session.tools_allowed(), "tools run as nobody's account");
                    break session;
                }
                Some(Notice::Ask { .. }) => panic!("a paired helper was asked"),
                _ => {}
            }
        };
        assert_eq!(paired.await.unwrap(), Ok(true));
        drop(held);

        // Not paired, no password: nobody is there to ask, so it is refused.
        let refused = tokio::spawn(outcome(unattended::connect_to(
            Ok(address),
            "Stranger".into(),
            None,
            stranger,
            local(),
        )));
        loop {
            match listener.notices.recv().await {
                Some(Notice::Ask { .. }) => panic!("asked with nobody signed in"),
                Some(Notice::Refused { name, .. }) if name == "Stranger" => break,
                _ => {}
            }
        }
        let refused = refused.await.unwrap();
        assert!(
            refused
                .as_ref()
                .is_err_and(|e| e.contains("Nobody has signed in")),
            "{refused:?}"
        );
    })
    .await
    .expect("timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_paired_helpers_are_in_at_the_same_time() {
    timeout(Duration::from_secs(60), async {
        let dir = scratch("two");
        let machine_key = unattended::load_or_create_key(&dir.join("machine.key")).unwrap();
        let first = unattended::load_or_create_key(&dir.join("first.key")).unwrap();
        let second = unattended::load_or_create_key(&dir.join("second.key")).unwrap();
        let access_path = dir.join("access.json");
        let mut access = Access::default();
        access.enabled = true;
        access
            .trust(&first.public().to_string(), "First", true)
            .unwrap();
        access
            .trust(&second.public().to_string(), "Second", false)
            .unwrap();
        access.save(&access_path).unwrap();

        let mut listener =
            unattended::listen(local(), machine_key, access_path, || Ok(Box::new(Fake)));
        let address = loop {
            match listener.notices.recv().await {
                Some(Notice::Ready { address, .. }) => break address,
                Some(Notice::Finished(result)) => panic!("listener ended: {result:?}"),
                _ => {}
            }
        };
        let mut held = Vec::new();
        let one = unattended::connect_to(Ok(address.clone()), "First".into(), None, first, local());
        loop {
            if let Some(Notice::Connected { session, .. }) = listener.notices.recv().await {
                held.push(session);
                break;
            }
        }
        // The first is still in when the second knocks.
        let two = unattended::connect_to(Ok(address), "Second".into(), None, second, local());
        loop {
            if let Some(Notice::Connected { session, .. }) = listener.notices.recv().await {
                held.push(session);
                break;
            }
        }
        let (one, two) = tokio::join!(outcome(one), outcome(two));
        assert_eq!(one, Ok(true), "the first has control");
        assert_eq!(two, Ok(false), "the second may only watch");
        assert_eq!(held.len(), 2);
    })
    .await
    .expect("timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ten_paired_helpers_share_one_host_and_a_closed_session_frees_a_seat() {
    timeout(Duration::from_secs(60), async {
        let dir = scratch("ten");
        let machine_key = unattended::load_or_create_key(&dir.join("machine.key")).unwrap();
        let access_path = dir.join("access.json");
        let mut access = Access::default();
        access.enabled = true;
        let helpers: Vec<_> = (0..=10)
            .map(|i| {
                let name = format!("Helper {i}");
                let key =
                    unattended::load_or_create_key(&dir.join(format!("helper-{i}.key"))).unwrap();
                access
                    .trust(&key.public().to_string(), &name, i % 2 == 0)
                    .unwrap();
                (name, key)
            })
            .collect();
        access.save(&access_path).unwrap();

        let mut listener =
            unattended::listen(local(), machine_key, access_path, || Ok(Box::new(Fake)));
        let address = loop {
            match listener.notices.recv().await {
                Some(Notice::Ready { address, .. }) => break address,
                Some(Notice::Finished(result)) => panic!("listener ended: {result:?}"),
                _ => {}
            }
        };
        let mut sessions = Vec::new();
        for (i, (name, key)) in helpers.iter().take(10).enumerate() {
            let mut viewer = unattended::connect_to(
                Ok(address.clone()),
                name.clone(),
                None,
                key.clone(),
                local(),
            );
            assert_eq!(connection_outcome(&mut viewer).await, Ok(i % 2 == 0));
            let Some(Notice::Connected { session, .. }) = listener.notices.recv().await else {
                panic!("the host did not receive an independent session for {name}");
            };
            sessions.push((viewer, session));
        }

        let (name, key) = &helpers[10];
        let extra = unattended::connect_to(
            Ok(address.clone()),
            name.clone(),
            None,
            key.clone(),
            local(),
        );
        assert!(
            outcome(extra)
                .await
                .is_err_and(|error| error.contains("10 helpers connected"))
        );
        assert!(matches!(
            listener.notices.recv().await,
            Some(Notice::Refused { .. })
        ));

        let (viewer, mut host) = sessions.swap_remove(0);
        drop(viewer);
        loop {
            match host.events.recv().await {
                Some(Event::Finished(_)) => break,
                None => panic!("the host did not report a closed session"),
                _ => {}
            }
        }
        let new_viewer =
            unattended::connect_to(Ok(address), name.clone(), None, key.clone(), local());
        assert_eq!(outcome(new_viewer).await, Ok(true));
        assert_eq!(sessions.len(), 9);
    })
    .await
    .expect("timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_request_releases_an_unanswered_approval() {
    timeout(Duration::from_secs(15), async {
        let dir = scratch("cancelled-approval");
        let machine = unattended::load_or_create_key(&dir.join("machine.key")).unwrap();
        let first = unattended::load_or_create_key(&dir.join("first.key")).unwrap();
        let second = unattended::load_or_create_key(&dir.join("second.key")).unwrap();
        let access_path = dir.join("access.json");
        let mut access = Access::default();
        access.enabled = true;
        access.save(&access_path).unwrap();

        let mut listener = unattended::listen(local(), machine, access_path, || Ok(Box::new(Fake)));
        let Some(Notice::Ready { address, .. }) = listener.notices.recv().await else {
            panic!("listener did not start");
        };
        let viewer =
            unattended::connect_to(Ok(address.clone()), "First".into(), None, first, local());
        let Some(Notice::Ask { mut answer, .. }) = listener.notices.recv().await else {
            panic!("first helper did not request approval");
        };
        let queued = unattended::connect_to(Ok(address), "Second".into(), None, second, local());
        viewer.stop();
        answer.closed().await;
        let Some(Notice::Ask { name, .. }) = listener.notices.recv().await else {
            panic!("next helper did not get a prompt after cancellation");
        };
        assert_eq!(name, "Second");
        queued.stop();
    })
    .await
    .expect("the cancelled request held the approval slot");
}

/// The holder hears when a helper leaves, so nothing keeps saying it is in.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn whoever_holds_the_session_hears_the_helper_left() {
    timeout(Duration::from_secs(60), async {
        let dir = scratch("left");
        let machine_key = unattended::load_or_create_key(&dir.join("machine.key")).unwrap();
        let helper = unattended::load_or_create_key(&dir.join("helper.key")).unwrap();
        let access_path = dir.join("access.json");
        let mut access = Access::default();
        access.enabled = true;
        access
            .trust(&helper.public().to_string(), "Helper", false)
            .unwrap();
        access.save(&access_path).unwrap();

        let mut listener =
            unattended::listen(local(), machine_key, access_path, || Ok(Box::new(Fake)));
        let address = loop {
            match listener.notices.recv().await {
                Some(Notice::Ready { address, .. }) => break address,
                Some(Notice::Finished(result)) => panic!("listener ended: {result:?}"),
                _ => {}
            }
        };
        let visit = unattended::connect_to(Ok(address), "Helper".into(), None, helper, local());
        let mut held = loop {
            if let Some(Notice::Connected { session, .. }) = listener.notices.recv().await {
                break session;
            }
        };
        assert_eq!(outcome(visit).await, Ok(false));
        loop {
            match held.events.recv().await {
                Some(Event::Finished(_)) => break,
                Some(_) => {}
                None => panic!("the session went quiet without saying it ended"),
            }
        }
    })
    .await
    .expect("timed out");
}
