use super::*;
use rdp_pdu::io::{Encode, Payload, Writer};
use rdp_pdu::update::fastpath::{encode_fastpath_update, update_code, FpUpdate, FpUpdateHeader};
use rdp_pdu::update::{BitmapData, BitmapUpdate, RectInclusive};
use remote_core::pump::PROBE_TIMEOUT;
use remote_core::{ConnectOptions, RectPayload};

fn channels() -> ChannelMap {
    ChannelMap {
        io_channel_id: 1003,
        user_channel_id: 1007,
        message_channel_id: Some(1005),
        statics: vec![("drdynvc", 1004), ("cliprdr", 1006)],
    }
}

fn options() -> ResolvedOptions {
    let c = ConnectOptions::rdp("host.example", 3389);
    let rdp = c.rdp_options().expect("rdp").clone();
    ResolvedOptions::resolve(&c, &rdp, &mut Vec::new()).expect("valid")
}

fn activated() -> Activated {
    Activated {
        share_id: 0x0010_3ea9,
        server_pdu_source: 0x03ea,
        desktop: (64, 64),
        server_input_flags: rdp_pdu::rdp::capabilities::input_flags::MOUSEX
            | rdp_pdu::rdp::capabilities::input_flags::MOUSE_HWHEEL,
        // TRUE, so the liveness probe is armed in tests that do not say
        // otherwise; the one that tests the gate flips it.
        server_refresh_rect_support: true,
    }
}

fn loop_with<R: AsyncRead + Unpin>(reader: R, tx: mpsc::Sender<Outbound>) -> RunLoop<R> {
    RunLoop::new(
        Framer::new(reader, Arc::new(AtomicU64::new(0))),
        tx,
        channels(),
        options(),
        activated(),
        false,
        Arc::new(AtomicU64::new(0)),
        Arc::new(AtomicU64::new(0)),
    )
}

fn loop_over(bytes: &'static [u8]) -> RunLoop<&'static [u8]> {
    let (tx, _rx) = mpsc::channel(crate::transport::writer::WRITER_QUEUE);
    loop_with(bytes, tx)
}

fn framed(pdu: &DomainMcsPdu<'_>) -> Framed {
    let mut out = Vec::new();
    x224::write_data_tpdu_with(&mut Writer::new(&mut out), pdu.size(), |w| pdu.encode(w))
        .expect("encodes");
    Framed {
        kind: FramedKind::Tpkt,
        frame: Bytes::from(out),
    }
}

/// Wrap an encoded share PDU the way a server does: an MCS Send Data
/// Indication on the I/O channel inside an X.224 Data TPDU.
fn from_server(share: &SharePdu<'_>) -> Framed {
    let mut body = Vec::new();
    share
        .encode_checked(&mut Writer::new(&mut body))
        .expect("encodes");
    framed(&DomainMcsPdu::SendDataIndication {
        initiator: 0x03ea,
        channel_id: 1003,
        payload: Payload::new(&body),
    })
}

/// Two rows of two pixels at 24 bits per pixel, bottom row first, which is
/// what a DIB body is. Red on top and blue underneath, so a flip is
/// visible.
static BITMAP_24: &[u8] = &[
    0xff, 0x00, 0x00, 0x00, 0xff, 0x00, 0x00, 0x00, // bottom: blue
    0x00, 0x00, 0xff, 0x00, 0x00, 0x00, 0xff, 0x00, // top: red
];

fn bitmap_update() -> BitmapUpdate<'static> {
    BitmapUpdate {
        rectangles: vec![BitmapData {
            dest: RectInclusive {
                left: 2,
                top: 4,
                right: 3,
                bottom: 5,
            },
            width: 2,
            height: 2,
            bits_per_pixel: 24,
            flags: 0,
            compression_header: None,
            data: Payload::new(BITMAP_24),
        }],
    }
}

/// The dispatcher is synchronous and takes bytes, so every arm is
/// testable with no socket and no runtime. That is the property the whole
/// "dispatch never writes" rule buys.
#[test]
fn a_disconnect_ultimatum_ends_the_session_and_says_who_asked() {
    let mut rl = loop_over(&[]);
    let signal = rl
        .dispatch(&framed(&DomainMcsPdu::DisconnectProviderUltimatum {
            reason: rdp_pdu::mcs::disconnect_reason::USER_REQUESTED,
        }))
        .expect("parses");
    match signal {
        SessionSignal::Terminate(s) => assert!(s.is_user_requested()),
        other => panic!("expected a terminate, got {other:?}"),
    }

    let signal = rl
        .dispatch(&framed(&DomainMcsPdu::DisconnectProviderUltimatum {
            reason: rdp_pdu::mcs::disconnect_reason::PROVIDER_INITIATED,
        }))
        .expect("parses");
    match signal {
        SessionSignal::Terminate(s) => assert!(!s.is_user_requested()),
        other => panic!("expected a terminate, got {other:?}"),
    }
}

/// Three rows, and the difference between them is the design.
///
/// A channel id we never joined means the server is confused about the
/// session and is not something to carry on through. A joined channel
/// with a handler reaches [`crate::channels`]. A malformed clipboard PDU
/// disables the clipboard, while a dynamic-channel failure remains fatal.
/// A joined channel with no handler,
/// which is the message channel and the user channel, is ignored with a
/// reason.
#[test]
fn an_unjoined_channel_ends_the_session_and_a_malformed_one_only_isolates_its_channel() {
    use rdp_pdu::io::Encode as _;
    use rdp_pdu::vc::static_vc::{channel_flags, ChannelPduHeader};

    let mut rl = loop_over(&[]);

    let stray = framed(&DomainMcsPdu::SendDataIndication {
        initiator: 1002,
        channel_id: 4321,
        payload: Payload::new(&[0u8; 8]),
    });
    let err = rl.dispatch(&stray).expect_err("never joined");
    assert!(err.to_string().contains("4321"), "{err}");

    // The message channel and the user channel have no handler, so they
    // are skipped with a reason. Both are length prefixed, so skipping
    // cannot desynchronise the stream.
    for id in [1005u16, 1007] {
        let known = framed(&DomainMcsPdu::SendDataIndication {
            initiator: 1002,
            channel_id: id,
            payload: Payload::new(&[0u8; 8]),
        });
        match rl.dispatch(&known).expect("a joined channel") {
            SessionSignal::Ignored(why) => assert!(why.contains("message channel")),
            other => panic!("expected an ignore for {id}, got {other:?}"),
        }
    }

    let mut orphan = Vec::new();
    ChannelPduHeader {
        length: 16,
        flags: channel_flags::LAST,
    }
    .encode(&mut Writer::new(&mut orphan))
    .expect("encodes");
    orphan.extend_from_slice(&[0u8; 16]);
    let mut malformed_clipboard = Vec::new();
    ChannelPduHeader {
        length: 10,
        flags: channel_flags::FIRST | channel_flags::LAST,
    }
    .encode(&mut Writer::new(&mut malformed_clipboard))
    .expect("encodes");
    malformed_clipboard.extend_from_slice(&[5, 0, 1, 0, 4, 0, 0, 0, 1, 2]);
    let clipboard = framed(&DomainMcsPdu::SendDataIndication {
        initiator: 1002,
        channel_id: 1006,
        payload: Payload::new(&malformed_clipboard),
    });
    match rl
        .dispatch(&clipboard)
        .expect("clipboard failure is isolated")
    {
        SessionSignal::Ignored(why) => assert!(why.contains("channel isolated")),
        other => panic!("expected an isolation, got {other:?}"),
    }

    assert!(!rl.vc.handles(1006));
    let graphics_channel = framed(&DomainMcsPdu::SendDataIndication {
        initiator: 1002,
        channel_id: 1004,
        payload: Payload::new(&orphan),
    });
    assert!(rl.dispatch(&graphics_channel).is_err());

    // The proof isolation is not a euphemism for a dead session: the
    // graphics path still draws the frame that arrives afterwards.
    let mut body = Vec::new();
    rdp_pdu::update::slowpath::GraphicsUpdate::Bitmap(bitmap_update())
        .encode(&mut Writer::new(&mut body))
        .expect("encodes");
    let share = SharePdu::data(
        0x03ea,
        0x0010_3ea9,
        ShareDataPdu::Other {
            pdu_type2: rdp_pdu::rdp::share::pdu_type2::UPDATE,
            body: Payload::new(&body),
        },
    );
    match rl
        .dispatch(&from_server(&share))
        .expect("the session is still alive")
    {
        SessionSignal::Output { events, .. } => assert_eq!(events.len(), 1),
        other => panic!("expected the frame to be decoded, got {other:?}"),
    }
}

/// A client to server PDU echoed back by a server is ignored with a
/// reason rather than answered, because answering it would confuse the
/// session further.
#[test]
fn a_client_to_server_pdu_from_a_server_is_ignored_with_a_reason() {
    let mut rl = loop_over(&[]);
    for pdu in [
        DomainMcsPdu::AttachUserRequest,
        DomainMcsPdu::ErectDomainRequest {
            sub_height: 0,
            sub_interval: 0,
        },
        DomainMcsPdu::ChannelJoinRequest {
            initiator: 1007,
            channel_id: 1003,
        },
    ] {
        match rl.dispatch(&framed(&pdu)).expect("parses") {
            SessionSignal::Ignored(why) => assert!(why.contains("server"), "{why}"),
            other => panic!("expected an ignore, got {other:?}"),
        }
    }
}

/// The whole fast path graphics route, from the framing down to the
/// pixels: a `TS_FP_UPDATE_PDU` carrying one bitmap record comes out as
/// one `FramebufferUpdate` whose rectangle is where the server put it and
/// whose first pixel is the top left one.
#[test]
fn a_fast_path_bitmap_update_becomes_a_framebuffer_update() {
    let mut body = Vec::new();
    // A fast path body carries its own two octet `updateType` before the
    // slow path body proper (MS-RDPBCGR 2.2.9.1.2.1.2), and
    // `GraphicsUpdate::encode_body` writes the body without it. A real
    // Windows host sends it; these fixtures have to as well or they are
    // testing bytes no server produces.
    Writer::new(&mut body).u16(rdp_pdu::update::slowpath::update_type::BITMAP);
    rdp_pdu::update::slowpath::GraphicsUpdate::Bitmap(bitmap_update())
        .encode_body(&mut Writer::new(&mut body))
        .expect("encodes");
    let mut wire = Vec::new();
    encode_fastpath_update(
        &mut Writer::new(&mut wire),
        &[FpUpdate {
            header: FpUpdateHeader::single(update_code::BITMAP),
            data: Payload::new(&body),
        }],
    )
    .expect("encodes");

    let mut rl = loop_over(&[]);
    let signal = rl
        .dispatch(&Framed {
            kind: FramedKind::FastPath,
            frame: Bytes::from(wire),
        })
        .expect("decodes");
    let SessionSignal::Output { events, reply } = signal else {
        panic!("expected decoded output");
    };
    assert!(reply.is_none());
    assert_eq!(events.len(), 1);
    match &events[0] {
        SessionEvent::FramebufferUpdate { rects, damage } => {
            assert_eq!(rects.len(), 1);
            assert_eq!(rects[0].rect, remote_core::Rect::new(2, 4, 2, 2));
            assert_eq!(*damage, remote_core::Rect::new(2, 4, 2, 2));
            let RectPayload::Rgba(pixels) = &rects[0].payload else {
                panic!("expected rgba");
            };
            assert_eq!(pixels.len(), 2 * 2 * 4);
            assert_eq!(&pixels[0..4], &[0xff, 0x00, 0x00, 0xff], "top left is red");
        }
        other => panic!("expected a framebuffer update, got {other:?}"),
    }
}

/// The same bytes arrive on the slow path inside a Share Data PDU, and
/// they have to produce the same picture: MS-RDPBCGR 2.2.9.1.1.3.1.2 and
/// 2.2.9.1.2 carry identical bodies, which is the whole reason one body
/// decoder serves both.
#[test]
fn the_slow_path_carries_the_same_bitmap_to_the_same_place() {
    let mut body = Vec::new();
    rdp_pdu::update::slowpath::GraphicsUpdate::Bitmap(bitmap_update())
        .encode(&mut Writer::new(&mut body))
        .expect("encodes");
    let share = SharePdu::data(
        0x03ea,
        0x0010_3ea9,
        ShareDataPdu::Other {
            pdu_type2: rdp_pdu::rdp::share::pdu_type2::UPDATE,
            body: Payload::new(&body),
        },
    );

    let mut rl = loop_over(&[]);
    let SessionSignal::Output { events, .. } = rl.dispatch(&from_server(&share)).expect("decodes")
    else {
        panic!("expected decoded output");
    };
    match &events[0] {
        SessionEvent::FramebufferUpdate { rects, .. } => {
            assert_eq!(rects[0].rect, remote_core::Rect::new(2, 4, 2, 2));
        }
        other => panic!("expected a framebuffer update, got {other:?}"),
    }
}

/// Phase 1 advertises no bulk compression, so a compressed fast path
/// update is a server compressing without being asked. That produces
/// garbage pixels rather than an obvious failure, which is why it is an
/// error and not a pass through (PRDRDP/04 §2.1).
#[test]
fn a_compressed_fast_path_update_is_refused() {
    let mut wire = Vec::new();
    encode_fastpath_update(
        &mut Writer::new(&mut wire),
        &[FpUpdate {
            header: FpUpdateHeader {
                update_code: update_code::BITMAP,
                fragmentation: rdp_pdu::update::fastpath::fragmentation::SINGLE,
                compression: rdp_pdu::update::fastpath::compression::USED,
                compression_flags: rdp_pdu::update::fastpath::compression_flags::PACKET_COMPRESSED,
            },
            data: Payload::new(&[0xaa; 8]),
        }],
    )
    .expect("encodes");

    let mut rl = loop_over(&[]);
    let err = rl
        .dispatch(&Framed {
            kind: FramedKind::FastPath,
            frame: Bytes::from(wire),
        })
        .expect_err("never asked for compression");
    assert!(err.to_string().contains("compressionFlags"), "{err}");
}

/// A server that restarts the capability exchange gets the same Confirm
/// Active and finalisation batch the connect path sends, from the same
/// function, and the new desktop size reaches the UI
/// (MS-RDPBCGR 1.3.1.3, PRDRDP/06 §6.1).
#[test]
fn a_second_demand_active_is_answered_from_the_connected_pump() {
    use rdp_pdu::rdp::capabilities::{BitmapCapabilitySet, CapabilitySet, CapabilitySets};
    use rdp_pdu::rdp::DemandActivePdu;

    let share = SharePdu::DemandActive {
        pdu_source: 0x03ea,
        pdu: Box::new(DemandActivePdu {
            share_id: 0x0010_3eaa,
            source_descriptor: b"RDP\0".to_vec(),
            capabilities: CapabilitySets {
                sets: vec![CapabilitySet::Bitmap(BitmapCapabilitySet::client(800, 600))],
            },
            session_id: None,
        }),
    };

    let mut rl = loop_over(&[]);
    let SessionSignal::Output { events, reply } =
        rl.dispatch(&from_server(&share)).expect("decodes")
    else {
        panic!("expected decoded output");
    };
    assert!(reply.is_some(), "the confirm active has to go back");
    assert!(events.iter().any(|e| matches!(
        e,
        SessionEvent::DesktopResize {
            width: 800,
            height: 600
        }
    )));
    assert_eq!(rl.activated.share_id, 0x0010_3eaa);
    assert_eq!(rl.graphics.desktop(), (800, 600));
}

/// A Set Error Info PDU is the server saying why the session is about to
/// end. It reaches the UI as protocol news, and it is latched so the
/// disconnect that follows says why rather than reporting a bare close
/// (MS-RDPBCGR 2.2.5.1.1).
#[test]
fn a_set_error_info_is_reported_and_then_explains_the_disconnect() {
    use rdp_pdu::codes::ErrInfo;
    use rdp_pdu::rdp::control::SetErrorInfoPdu;

    let share = SharePdu::data(
        0x03ea,
        0x0010_3ea9,
        ShareDataPdu::SetErrorInfo(SetErrorInfoPdu {
            error_info: ErrInfo::LogoffByUser,
        }),
    );
    let mut rl = loop_over(&[]);
    let SessionSignal::Output { events, .. } = rl.dispatch(&from_server(&share)).expect("parses")
    else {
        panic!("expected decoded output");
    };
    assert!(matches!(
        events[0],
        SessionEvent::Protocol(ProtocolEvent::Rdp(RdpEvent::ErrorInfo { .. }))
    ));

    // A close after the code has been latched reports the code.
    let explained = rl.explain(RdpError::ConnectionClosed);
    match explained {
        RdpError::ServerError { symbol, .. } => assert_eq!(symbol, "ERRINFO_LOGOFF_BY_USER"),
        other => panic!("expected the latched error, got {other:?}"),
    }
}

/// The teardown queues the ultimatum before the shutdown, so the writer
/// task sends it and only then closes the TLS layer.
#[tokio::test]
async fn the_teardown_queues_the_ultimatum_before_the_shutdown() {
    let (tx, mut rx) = mpsc::channel(crate::transport::writer::WRITER_QUEUE);
    let mut rl = loop_with(&[][..], tx);
    rl.teardown().await;

    match rx.recv().await.expect("an ultimatum") {
        Outbound::Frame(bytes) => {
            let mut r = Reader::new(&bytes);
            let mut body = x224::read_data_tpdu(&mut r).expect("data tpdu");
            assert_eq!(
                DomainMcsPdu::decode(&mut body).expect("parses"),
                DomainMcsPdu::DisconnectProviderUltimatum {
                    reason: rdp_pdu::mcs::disconnect_reason::USER_REQUESTED,
                }
            );
        }
        other => panic!("expected a frame, got {other:?}"),
    }
    assert!(matches!(rx.recv().await, Some(Outbound::Shutdown)));
}

#[tokio::test]
async fn teardown_finishes_when_the_writer_queue_is_full() {
    let (tx, _rx) = mpsc::channel(1);
    tx.send(Outbound::Frame(Bytes::from_static(b"blocked")))
        .await
        .expect("fill the queue");
    let mut rl = loop_with(&[][..], tx);

    tokio::time::timeout(Duration::from_secs(2), rl.teardown())
        .await
        .expect("teardown must not wait indefinitely for a stalled writer");
}

/// Input reaches the writer as a Fast-Path Input Event PDU and as nothing
/// else: no TPKT, no X.224 and no MCS wrapper (MS-RDPBCGR 2.2.8.1.2).
#[tokio::test]
async fn a_pointer_command_reaches_the_writer_as_a_fast_path_input_pdu() {
    use rdp_pdu::input::fastpath::{FastPathInputEvent, FastPathInputPdu};
    use rdp_pdu::input::pointer_flags;

    let (tx, mut rx) = mpsc::channel(crate::transport::writer::WRITER_QUEUE);
    let (events, _events_rx) = mpsc::channel(8);
    let mut rl = loop_with(&[][..], tx);
    rl.handle_command(
        ClientCommand::Pointer {
            x: 10,
            y: 20,
            button_mask: 0b001,
        },
        &events,
    )
    .await
    .expect("queued");

    let Some(Outbound::Frame(bytes)) = rx.recv().await else {
        panic!("expected one frame");
    };
    assert_ne!(bytes[0] & 0x03, 0x03, "not a TPKT");
    let pdu = FastPathInputPdu::decode(&mut Reader::new(&bytes)).expect("a fast path input pdu");
    assert_eq!(
        pdu.events,
        vec![
            FastPathInputEvent::Mouse {
                flags: pointer_flags::MOVE,
                x: 10,
                y: 20
            },
            FastPathInputEvent::Mouse {
                flags: pointer_flags::DOWN | pointer_flags::BUTTON1_LEFT,
                x: 10,
                y: 20
            },
        ]
    );
}

/// An agent intent this driver cannot serve is ANSWERED, and nothing goes
/// on the wire (PRDAgentPlug/00 R28).
///
/// The arm below this one in `handle_command` is a catch all that logs and
/// returns, which is right for a quality preset the shell fans out to every
/// session and is the silent drop `00 R28` exists to stop for an intent.
/// This test is what keeps the explicit arm above it: delete the arm and
/// the intent falls into the catch all, the events channel stays empty,
/// and this fails.
#[tokio::test]
async fn an_agent_intent_is_refused_out_loud_and_never_dropped() {
    use remote_core::intent::{AgentIntent, CommandSpec, IntentId, IntentKind, IntentName};

    let (tx, mut rx) = mpsc::channel(crate::transport::writer::WRITER_QUEUE);
    let (events, mut events_rx) = mpsc::channel(8);
    let mut rl = loop_with(&[][..], tx);

    let outcome = rl
        .handle_command(
            ClientCommand::Agent(AgentIntent {
                id: IntentId(9),
                grant: "att_test".into(),
                deadline: Some(Duration::from_secs(5)),
                fence: None,
                kind: IntentKind::Exec {
                    spec: CommandSpec {
                        command: "whoami".into(),
                        cwd: None,
                        env: Vec::new(),
                        timeout: Duration::from_secs(5),
                        stdin: None,
                        max_output_bytes: None,
                    },
                },
            }),
            &events,
        )
        .await
        .expect("handled");
    assert_eq!(outcome, None, "a refusal does not end the session");

    match events_rx.try_recv().expect("an answer, not a silence") {
        SessionEvent::AgentRefused(refusal) => {
            assert_eq!(refusal.id, IntentId(9));
            assert_eq!(refusal.name, IntentName::Exec);
            assert!(!refusal.reason.is_empty(), "a refusal says why");
        }
        other => panic!("expected a refusal, got {other:?}"),
    }

    // Refused means nothing was delivered. An agent that is told "no" and
    // has had something sent anyway cannot reason about the remote at all.
    assert!(
        rx.try_recv().is_err(),
        "a refused intent must put nothing on the wire"
    );
}

/// A disconnect releases every held key before the ultimatum. A key the
/// server believes is held repeats into the session forever
/// (PRDRDP/05 §2.11).
#[tokio::test]
async fn a_disconnect_releases_held_keys_before_it_hangs_up() {
    use rdp_pdu::input::fastpath::{keyboard_flags, FastPathInputEvent, FastPathInputPdu};

    let (tx, mut rx) = mpsc::channel(crate::transport::writer::WRITER_QUEUE);
    let (events, _events_rx) = mpsc::channel(8);
    let mut rl = loop_with(&[][..], tx);
    rl.handle_command(
        ClientCommand::Key {
            keysym: 0,
            keycode: Some(0x1e),
            down: true,
        },
        &events,
    )
    .await
    .expect("queued");
    let _press = rx.recv().await.expect("the press");

    let outcome = rl
        .handle_command(ClientCommand::Disconnect, &events)
        .await
        .expect("queued");
    assert_eq!(outcome, Some(RunOutcome::UserDisconnect));

    let Some(Outbound::Frame(bytes)) = rx.recv().await else {
        panic!("expected the release batch");
    };
    let pdu = FastPathInputPdu::decode(&mut Reader::new(&bytes)).expect("input pdu");
    assert_eq!(
        pdu.events,
        vec![FastPathInputEvent::Scancode {
            flags: keyboard_flags::RELEASE,
            code: 0x1e
        }]
    );
    // Then the ultimatum, then the shutdown.
    assert!(matches!(rx.recv().await, Some(Outbound::Frame(_))));
    assert!(matches!(rx.recv().await, Some(Outbound::Shutdown)));
}

/// Cancellation wins over a socket with data waiting, because `biased`
/// puts it first. A teardown that could be starved by a busy server is a
/// window that will not close.
#[tokio::test]
async fn cancellation_wins_over_a_busy_socket() {
    use rdp_pdu::input::fastpath::{keyboard_flags, FastPathInputEvent, FastPathInputPdu};

    // A frame is waiting, so the read arm would be ready immediately.
    let mut wire = vec![0x03u8, 0x00];
    wire.extend_from_slice(&11u16.to_be_bytes());
    wire.resize(11, 0);
    let leaked: &'static [u8] = Box::leak(wire.into_boxed_slice());

    let (tx, mut rx) = mpsc::channel(crate::transport::writer::WRITER_QUEUE);
    let mut rl = loop_with(leaked, tx);
    let (events, _erx) = mpsc::channel(16);
    rl.handle_command(
        ClientCommand::Key {
            keysym: 0,
            keycode: Some(0x1e),
            down: true,
        },
        &events,
    )
    .await
    .expect("queued");
    let _press = rx.recv().await.expect("the press");

    let cancel = CancellationToken::new();
    cancel.cancel();
    let (_ctx, mut commands) = mpsc::channel(16);
    let err = rl
        .run(Vec::new(), &events, &mut commands, &cancel)
        .await
        .expect_err("cancelled");
    assert!(matches!(err, RdpError::Cancelled));
    let Some(Outbound::Frame(bytes)) = rx.recv().await else {
        panic!("expected the release batch");
    };
    let pdu = FastPathInputPdu::decode(&mut Reader::new(&bytes)).expect("input pdu");
    assert_eq!(
        pdu.events,
        vec![FastPathInputEvent::Scancode {
            flags: keyboard_flags::RELEASE,
            code: 0x1e
        }]
    );
    assert!(matches!(rx.recv().await, Some(Outbound::Frame(_))));
    assert!(matches!(rx.recv().await, Some(Outbound::Shutdown)));
}

/// A dropped command channel means nobody can control this session any
/// more, which is the same situation as a cancellation.
#[tokio::test]
async fn a_dropped_handle_tears_the_session_down() {
    let (tx, _rx) = mpsc::channel(crate::transport::writer::WRITER_QUEUE);
    // An empty stream: the read arm is pending until EOF, and EOF on an
    // empty buffer is a clean close. The command channel closing first is
    // what this test is about, so it is closed before the loop starts.
    let mut rl = loop_with(tokio::io::empty(), tx);
    let (events, _erx) = mpsc::channel(16);
    let (ctx, mut commands) = mpsc::channel::<ClientCommand>(16);
    drop(ctx);
    // The framer sees EOF first on an empty stream, which is also a
    // correct end. Either way the loop returns rather than spinning.
    let out = rl
        .run(
            Vec::new(),
            &events,
            &mut commands,
            &CancellationToken::new(),
        )
        .await;
    assert!(out.is_err(), "the loop ends when nothing can drive it");
}

/// Updates that overtook the end of the connection sequence are drawn
/// rather than dropped: a server is allowed to start painting before the
/// Font Map arrives, and losing those pixels is a stale region nobody can
/// explain.
#[tokio::test]
async fn pending_updates_from_the_connection_sequence_are_drawn_first() {
    let mut body = Vec::new();
    // A fast path body carries its own two octet `updateType` before the
    // slow path body proper (MS-RDPBCGR 2.2.9.1.2.1.2), and
    // `GraphicsUpdate::encode_body` writes the body without it. A real
    // Windows host sends it; these fixtures have to as well or they are
    // testing bytes no server produces.
    Writer::new(&mut body).u16(rdp_pdu::update::slowpath::update_type::BITMAP);
    rdp_pdu::update::slowpath::GraphicsUpdate::Bitmap(bitmap_update())
        .encode_body(&mut Writer::new(&mut body))
        .expect("encodes");
    let mut wire = Vec::new();
    encode_fastpath_update(
        &mut Writer::new(&mut wire),
        &[FpUpdate {
            header: FpUpdateHeader::single(update_code::BITMAP),
            data: Payload::new(&body),
        }],
    )
    .expect("encodes");

    let (tx, _rx) = mpsc::channel(crate::transport::writer::WRITER_QUEUE);
    let mut rl = loop_with(tokio::io::empty(), tx);
    let (events, mut erx) = mpsc::channel(16);
    let (ctx, mut commands) = mpsc::channel::<ClientCommand>(16);
    drop(ctx);
    let _ = rl
        .run(
            vec![Framed {
                kind: FramedKind::FastPath,
                frame: Bytes::from(wire),
            }],
            &events,
            &mut commands,
            &CancellationToken::new(),
        )
        .await;
    drop(events);

    let first = erx.recv().await.expect("the parked update was drawn");
    assert!(matches!(first, SessionEvent::FramebufferUpdate { .. }));
}

/// The liveness probe's whole life: it waits for a quiet tick, it is a
/// one pixel Refresh Rect (MS-RDPBCGR 2.2.11.2), any bytes answer it, and
/// the next quiet streak arms a fresh one.
#[tokio::test]
async fn a_probe_goes_out_when_the_stream_goes_quiet_and_any_bytes_answer_it() {
    use rdp_pdu::rdp::control::Rectangle16;

    let (tx, mut rx) = mpsc::channel(crate::transport::writer::WRITER_QUEUE);
    let (events, _erx) = mpsc::channel(16);
    let mut rl = loop_with(&[][..], tx);

    // Nothing has been received since the last tick, so the probe goes
    // out — and it asks about exactly one pixel, so the redraw a
    // conforming server answers with is one pixel too (MS-RDPBCGR
    // 3.3.5.11.1).
    rl.tick(&events).await.expect("tick");
    let Outbound::Frame(frame) = rx.try_recv().expect("one probe queued") else {
        panic!("a probe is a frame");
    };
    let mut r = Reader::new(&frame);
    let mut body = x224::read_data_tpdu(&mut r).expect("data tpdu");
    let DomainMcsPdu::SendDataRequest { payload, .. } =
        DomainMcsPdu::decode(&mut body).expect("mcs")
    else {
        panic!("a probe is a send data request");
    };
    match SharePdu::decode(&mut Reader::new(&payload.to_bytes(&frame))).expect("share pdu") {
        SharePdu::Data {
            pdu: ShareDataPdu::RefreshRect(pdu),
            ..
        } => assert_eq!(
            pdu.areas,
            vec![Rectangle16 {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0
            }]
        ),
        other => panic!("expected a one pixel refresh rect, got {other:?}"),
    }

    // Only a graphics update answers the probe: control bytes and heartbeats
    // are explicitly NOT proof the graphics loop is alive.
    rl.graphics_evidence += 1;
    rl.graphics_bytes += 64;
    rl.tick(&events).await.expect("tick");
    assert!(rx.try_recv().is_err(), "the answer closed the probe");
    assert!(rl.probe_baseline.is_none() && rl.liveness.deadline_anchor().is_none());

    // A fresh quiet streak arms a fresh probe.
    rl.tick(&events).await.expect("tick");
    rx.try_recv()
        .expect("a new probe once the stream is quiet again");
}

/// A peer that never answers a probe the specification says it MUST
/// answer (MS-RDPBCGR 3.3.5.11.1) is a wedged loop, and ends the session
/// as a TRANSIENT failure so the supervisor dials the machine again —
/// the same verdict the RFB loop reaches for an unanswered
/// FramebufferUpdateRequest.
#[tokio::test]
async fn an_unanswered_probe_ends_the_session_as_a_transient_timeout() {
    let (tx, _rx) = mpsc::channel(crate::transport::writer::WRITER_QUEUE);
    let (events, _erx) = mpsc::channel(16);
    let mut rl = loop_with(&[][..], tx);
    let stale = Instant::now()
        .checked_sub(PROBE_TIMEOUT + Duration::from_secs(1))
        .unwrap_or_else(Instant::now);
    rl.liveness.note_sent(stale);
    rl.probe_baseline = Some(0);

    let err = rl
        .tick(&events)
        .await
        .expect_err("silence past the budget is a dead peer");
    assert!(
        matches!(
            err,
            RdpError::Timeout {
                stage: ConnectStage::Connected,
            }
        ),
        "{err:?}"
    );
    assert!(err.is_transient(), "the ladder must redial: {err}");
}

/// A re-send buys a fresh ANSWER clock and nothing else. The dead-peer
/// anchor is the first unanswered probe of the streak, so a peer that
/// never answers is still declared dead at the budget and cannot be
/// probed for ever (see `PROBE_STALE`).
#[tokio::test]
async fn a_re_send_does_not_move_the_dead_peer_anchor() {
    let (tx, mut rx) = mpsc::channel(crate::transport::writer::WRITER_QUEUE);
    let (events, _erx) = mpsc::channel(16);
    let mut rl = loop_with(&[][..], tx);

    // The last probe went out long enough ago to be re-sent, and the
    // streak is young: the tick asks again and the anchor stays put.
    let anchor = Instant::now()
        .checked_sub(Duration::from_secs(2))
        .unwrap_or_else(Instant::now);
    let stale_answer_clock = Instant::now()
        .checked_sub(PROBE_STALE + Duration::from_secs(1))
        .unwrap_or_else(Instant::now);
    rl.liveness.note_resent(stale_answer_clock);
    rl.liveness.arm_deadline(anchor);
    rl.probe_baseline = Some(0);
    rl.tick(&events).await.expect("tick");
    rx.try_recv().expect("the re-sent probe");
    let (Some(sent_at), Some(baseline)) = (rl.liveness.answer_clock(), rl.probe_baseline) else {
        panic!("the probe is still out");
    };
    assert!(sent_at.elapsed() < PROBE_STALE, "a fresh answer clock");
    assert_eq!(baseline, 0);
    assert_eq!(
        rl.liveness.deadline_anchor(),
        Some(anchor),
        "the anchor is not moved"
    );

    // Now the anchor itself is past the budget while a re-send just went
    // out: the verdict stands, because it was the streak and not the last
    // probe that ran out of time.
    let dead = Instant::now()
        .checked_sub(PROBE_TIMEOUT + Duration::from_secs(1))
        .unwrap_or_else(Instant::now);
    rl.liveness.arm_deadline(dead);
    let err = rl
        .tick(&events)
        .await
        .expect_err("a re-send cannot buy a silent peer another budget");
    assert!(matches!(err, RdpError::Timeout { .. }), "{err:?}");
}

/// A server that answers one pixel with a repaint of far more than that
/// makes every probe cost more than the detection it buys — the
/// measurement that switched the RFB probe off — so two such answers turn
/// it off for the session (see `remote_core::pump`).
#[tokio::test]
async fn a_server_that_repaints_the_world_gets_no_more_probes() {
    let (tx, mut rx) = mpsc::channel(crate::transport::writer::WRITER_QUEUE);
    let (events, _erx) = mpsc::channel(16);
    let mut rl = loop_with(&[][..], tx);

    rl.tick(&events).await.expect("tick");
    let _first = rx.try_recv().expect("the first probe");
    rl.graphics_evidence += 1;
    rl.graphics_bytes += PROBE_ANSWER_MAX_BYTES + 1;
    rl.tick(&events).await.expect("tick");
    assert!(!rl.liveness.disabled(), "one repaint is not a pattern yet");

    rl.tick(&events).await.expect("tick");
    let _second = rx.try_recv().expect("the second probe");
    rl.graphics_evidence += 1;
    rl.graphics_bytes += PROBE_ANSWER_MAX_BYTES + 1;
    rl.tick(&events).await.expect("tick");
    assert!(rl.liveness.disabled(), "two repaints in a row are enough");

    rl.tick(&events).await.expect("tick");
    assert!(
        rx.try_recv().is_err(),
        "no probe goes out once the server has proven each one a repaint"
    );
}

/// Two dispatches must grow the event vector only once: `act` hands the
/// allocation back after the shell has received its events.
#[tokio::test]
async fn dispatched_events_reuse_one_vector() {
    fn bitmap_wire() -> Vec<u8> {
        let mut body = Vec::new();
        Writer::new(&mut body).u16(rdp_pdu::update::slowpath::update_type::BITMAP);
        rdp_pdu::update::slowpath::GraphicsUpdate::Bitmap(bitmap_update())
            .encode_body(&mut Writer::new(&mut body))
            .expect("encodes");
        let mut wire = Vec::new();
        encode_fastpath_update(
            &mut Writer::new(&mut wire),
            &[FpUpdate {
                header: FpUpdateHeader::single(update_code::BITMAP),
                data: Payload::new(&body),
            }],
        )
        .expect("encodes");
        wire
    }

    let (tx, _rx) = mpsc::channel(crate::transport::writer::WRITER_QUEUE);
    let (events_tx, _events_rx) = mpsc::channel(16);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(16);
    let mut rl = loop_with(&[][..], tx);
    for _ in 0..2 {
        let signal = rl
            .dispatch(&Framed {
                kind: FramedKind::FastPath,
                frame: Bytes::from(bitmap_wire()),
            })
            .expect("decodes");
        let SessionSignal::Output { events, .. } = signal else {
            panic!("expected decoded output");
        };
        rl.emit_events(events, &events_tx, &mut cmd_rx)
            .await
            .expect("emits");
    }
    let capacity = rl.event_scratch.capacity();
    assert!(capacity >= 1);

    let signal = rl
        .dispatch(&Framed {
            kind: FramedKind::FastPath,
            frame: Bytes::from(bitmap_wire()),
        })
        .expect("decodes");
    let SessionSignal::Output { events, .. } = signal else {
        panic!("expected decoded output");
    };
    rl.emit_events(events, &events_tx, &mut cmd_rx)
        .await
        .expect("emits");
    assert_eq!(
        rl.event_scratch.capacity(),
        capacity,
        "the dispatch vector is reused"
    );
}

/// The Refresh Rect PDU is only sent to a server that advertised
/// `refreshRectSupport` (MS-RDPBCGR 2.2.7.1.1): an unsolicited PDU at a
/// server that never claimed to speak it is not a probe, it is a hazard.
#[tokio::test]
async fn a_server_that_advertised_no_refresh_rect_support_is_never_probed() {
    let (tx, mut rx) = mpsc::channel(crate::transport::writer::WRITER_QUEUE);
    let (events, _erx) = mpsc::channel(16);
    let mut rl = loop_with(&[][..], tx);
    rl.activated.server_refresh_rect_support = false;

    rl.tick(&events).await.expect("tick");
    assert!(rx.try_recv().is_err());
    assert!(rl.probe_baseline.is_none());
}

#[tokio::test]
async fn refresh_without_server_capability_reconnects_for_a_full_resync() {
    let (tx, mut rx) = mpsc::channel(crate::transport::writer::WRITER_QUEUE);
    let (events, _erx) = mpsc::channel(16);
    let mut rl = loop_with(&[][..], tx);
    rl.activated.server_refresh_rect_support = false;

    let err = rl
        .handle_command(ClientCommand::Refresh, &events)
        .await
        .expect_err("unsupported refresh must not emit a PDU");
    assert!(matches!(err, RdpError::ConnectionClosed));
    assert!(err.is_transient());
    assert!(rx.try_recv().is_err());
}
