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
async fn upload_resumes_with_the_same_helper_after_reconnect() -> anyhow::Result<()> {
    use boundary_session::tools::{Reply, Request};
    const ID: &str = "2a171c6c-6d65-4b63-b62f-dced1d174fab";
    timeout(Duration::from_secs(20), async {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("received.bin");
        let access_path = dir.path().join("access.json");
        let key = unattended::SecretKey::generate();
        let other_key = unattended::SecretKey::generate();
        let mut access = Access::default();
        access.enabled = true;
        for peer in [&key, &other_key] {
            let id = peer.public().to_string();
            access.trust(&id, "Helper", false)?;
            assert!(access.allow_tools(&id, true));
        }
        access.save(&access_path)?;
        let mut listener = unattended::listen(
            local(),
            unattended::SecretKey::generate(),
            access_path,
            || Ok(Box::new(Fake)),
        );
        let address = loop {
            if let Some(Notice::Ready { address, .. }) = listener.notices.recv().await {
                break address;
            }
        };
        let connect = |key| {
            unattended::connect_to_with_tools(
                Ok(address.clone()),
                "Helper".into(),
                None,
                key,
                local(),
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
            size: 6,
            version: version.into(),
        };
        let budget = Duration::from_secs(3);
        let mut first = connect(key.clone());
        let first_client = connected(&mut first).await?;
        assert!(first_client.supports_upload_resume());
        assert!(matches!(
            first_client.call(&begin("v1"), &[], budget).await?.0,
            Reply::UploadOffset(0)
        ));
        let write = |offset| Request::WriteUploadResume {
            id: ID.into(),
            offset,
        };
        assert!(matches!(
            first_client.call(&write(0), b"abc", budget).await?.0,
            Reply::UploadOffset(3)
        ));
        assert!(!target.exists());
        first.stop();
        drop(first);
        drop(first_client);

        let mut other = connect(other_key);
        let other_client = connected(&mut other).await?;
        assert!(matches!(
            other_client.call(&write(3), b"BAD", budget).await?.0,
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
            Reply::UploadOffset(3)
        ));
        assert!(matches!(
            client.call(&write(3), b"def", budget).await?.0,
            Reply::UploadOffset(6)
        ));
        let finish = Request::FinishUploadResume { id: ID.into() };
        for _ in 0..2 {
            assert!(matches!(
                client.call(&finish, &[], budget).await?.0,
                Reply::Path(_)
            ));
        }
        assert_eq!(std::fs::read(target)?, b"abcdef");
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

struct Fake;
impl Desktop for Fake {
    fn capture(&mut self) -> anyhow::Result<Frame> {
        Ok(Frame {
            width: 1440,
            height: 8,
            // PNG preserves alpha, so supply an opaque desktop for both codecs.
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
                // Allow JPEG rounding, but require opaque output for either codec.
                assert!(
                    frame
                        .rgba
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .all(|p| p[..3].iter().all(|c| c.abs_diff(200) <= 4) && p[3] == 255),
                    "expected opaque grey desktop"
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
        // The fake desktop stays still. A refresh must deliver another picture
        // across the session even though neither pixels nor quality changed.
        drop(paired.frames.borrow_and_update());
        paired.request_full_picture();
        timeout(Duration::from_secs(4), paired.frames.changed())
            .await
            .expect("host did not refresh a static desktop")
            .expect("paired helper lost the screen during refresh");
        assert_eq!(
            paired.frames.borrow_and_update().as_ref().unwrap().width,
            1440
        );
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
