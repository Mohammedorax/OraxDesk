use super::*;

/// Every tool, and the shell capability its own code needs.
///
/// Written out by hand because the mapping is a judgement about what each
/// call does on the far side of the socket, and the two assertions below
/// are what keep the table and the manifest from drifting apart.
fn tool_capabilities() -> &'static [(&'static str, &'static [&'static str])] {
    &[
        ("dvv_hosts", &["hosts.read"]),
        ("dvv_limbs", &["view"]),
        ("dvv_open", &["open"]),
        ("dvv_close", &["close"]),
        ("dvv_reconnect", &["view", "open"]),
        ("dvv_status", &["view"]),
        ("dvv_control", &["control"]),
        ("dvv_click", &["control"]),
        ("dvv_type", &["control"]),
        ("dvv_key", &["control"]),
        ("dvv_screen", &["view", "capture"]),
        ("dvv_wait", &["view"]),
        ("dvv_clipboard", &["clipboard.read", "clipboard.write"]),
        ("dvv_run", &["exec"]),
        ("dvv_job", &["exec"]),
        // Refused from the plane's own bookkeeping before the socket, so
        // it costs no shell capability even though it is in the manifest.
        ("dvv_term_read", &[]),
        ("dvv_term_send", &["terminal.write"]),
        ("dvv_files", &["files.read", "files.write"]),
        // Nothing to report, and it does not reach the shell to say so.
        ("dvv_transfer", &[]),
        ("dvv_group_open", &["open"]),
        ("dvv_group_list", &["view"]),
        ("dvv_group_grow", &["open"]),
        ("dvv_group_shrink", &["close"]),
        ("dvv_group_close", &["close"]),
        ("dvv_group_run", &["view", "capture", "control", "exec"]),
        ("dvv_signals", &["view"]),
    ]
}

/// P2-12's other half. The bundled client names its capabilities now, and
/// the list is exactly what its tools use: a missing entry would turn a
/// working tool into `MISSING_CAPABILITY` at runtime, and an extra one
/// would be authority no tool spends.
#[test]
fn the_hello_asks_for_exactly_what_the_tools_use() {
    let table = tool_capabilities();
    let mut named: Vec<&str> = table.iter().map(|(tool, _)| *tool).collect();
    named.sort_unstable();
    let mut manifest = crate::mcp::manifest::names();
    manifest.sort();
    assert_eq!(
        named, manifest,
        "the capability table and the tool manifest must name the same tools"
    );

    let mut used: Vec<&str> = table
        .iter()
        .flat_map(|(_, capabilities)| capabilities.iter().copied())
        .collect();
    used.sort_unstable();
    used.dedup();
    let mut asked = ASKED_CAPABILITIES.to_vec();
    asked.sort_unstable();
    assert_eq!(
        asked, used,
        "the hello asks for exactly the capabilities the tools use"
    );

    // A typo would narrow to the floor silently on the far side, which is
    // precisely the failure this list exists to prevent.
    for name in ASKED_CAPABILITIES {
        assert!(
            Capability::parse(name).is_some(),
            "{name} is not a capability this build knows"
        );
    }
}

/// The ledger's whole contract, without a socket: a refused press trips
/// it, later presses are counted as held back, a settle hands back the
/// first refusal and the count, and the next action starts clean.
#[test]
fn a_refused_press_is_counted_with_everything_held_back_after_it() {
    let (sender, _receiver) = tokio::sync::mpsc::channel::<ClientCommand>(8);
    let ledger = RelayLedger::watching(&sender);
    let refusal = ToolError::new(codes::SCREEN_CHANGED, "the screen changed");

    for press in 0..5 {
        ledger.took();
        if ledger.tripped() {
            ledger.press_held_back();
        } else if press == 2 {
            ledger.refused(&refusal, true);
        }
        ledger.finished();
    }

    let settled = ledger
        .settle(std::time::Duration::from_secs(1))
        .expect("a refusal was recorded");
    assert_eq!(settled.code, codes::SCREEN_CHANGED);
    assert_eq!(
        settled.presses_refused, 3,
        "the refused press and the two after it"
    );
    assert!(!ledger.tripped(), "the next action starts clean");
    assert_eq!(ledger.settle(std::time::Duration::from_secs(1)), None);
}

/// The shell's own tag reaches the agent as itself. SCREEN_CHANGED read
/// as BAD_REQUEST told an agent its arguments were wrong, and BACKPRESSURE
/// read as BAD_REQUEST was never waited out.
#[test]
fn a_tag_the_shell_names_is_passed_through() {
    let error =
        |tag: &str| serde_json::json!({ "code": -32000, "message": "m", "data": { "code": tag } });
    assert_eq!(
        from_rpc_error(&error("SCREEN_CHANGED")).code,
        codes::SCREEN_CHANGED
    );
    assert_eq!(from_rpc_error(&error("BACKPRESSURE")).code, "BACKPRESSURE");
    assert_eq!(
        from_rpc_error(&error("NOT_ATTACHED")).code,
        codes::LIMB_GONE
    );
    assert_eq!(
        from_rpc_error(&error("NO_SUCH_MACHINE")).code,
        codes::BAD_REQUEST
    );
    assert_eq!(
        from_rpc_error(&serde_json::json!({ "code": -32601, "message": "m" })).code,
        codes::NOT_IMPLEMENTED
    );
}

/// A settle does not report until what is queued has been carried.
#[test]
fn a_settle_waits_for_the_queue_to_drain() {
    let (sender, mut receiver) = tokio::sync::mpsc::channel::<ClientCommand>(8);
    let ledger = RelayLedger::watching(&sender);
    sender
        .try_send(ClientCommand::ReleaseAllKeys)
        .expect("room in the channel");

    let carrier = Arc::clone(&ledger);
    let relay = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(50));
        receiver.try_recv().expect("the queued command");
        carrier.took();
        carrier.refused(&ToolError::new("BACKPRESSURE", "full"), false);
        carrier.finished();
    });
    let settled = ledger.settle(std::time::Duration::from_secs(5));
    relay.join().expect("the relay thread");
    assert_eq!(
        settled.map(|refused| refused.code),
        Some("BACKPRESSURE".to_string()),
        "a settle that returned before the queue drained would have missed this"
    );
}

/// A source that records what it was told to detach.
///
/// The shell call itself needs a live socket, so what is tested here is the
/// half `Plane::close` owns: that it asks, with the id that was attached,
/// before the mapping it needs is forgotten.
struct RecordingSource {
    inner: crate::fake::FakeSource,
    detached: Mutex<Vec<String>>,
    /// Whether the limb-to-session mapping was still there when `detach`
    /// was called: the shell call needs it, and `forget_answerable` removes
    /// it.
    mapped_when_detached: Mutex<Vec<bool>>,
}

impl SessionSource for RecordingSource {
    fn hosts(&self) -> Result<Vec<HostRecord>, ToolError> {
        self.inner.hosts()
    }

    fn open(&self, request: &OpenRequest) -> Result<Attach, ToolError> {
        self.inner.open(request)
    }

    fn detach(&self, limb: &LimbId) -> Result<(), ToolError> {
        let mapped = lock(limb_sessions()).contains_key(limb.as_str());
        lock(&self.mapped_when_detached).push(mapped);
        lock(&self.detached).push(limb.to_string());
        Ok(())
    }

    fn describe(&self) -> &'static str {
        "a recording fake"
    }
}

/// `dvv_close` has to tell the shell, or the pane keeps the badge and the
/// person keeps the quality preset the mirror moved.
#[test]
fn closing_a_limb_asks_the_source_to_detach_it() {
    let recording = Arc::new(RecordingSource {
        inner: crate::fake::FakeSource::two_machines(),
        detached: Mutex::new(Vec::new()),
        mapped_when_detached: Mutex::new(Vec::new()),
    });
    let plane = Plane::local(recording.clone()).expect("a local plane");
    let host = plane.hosts().expect("the fake machines").remove(0);
    let opened = plane
        .open(&OpenRequest {
            host_id: Some(host.host_id),
            perceive: false,
            ..OpenRequest::default()
        })
        .expect("the fake machine opens");
    // `ShellSource::open` records this in `build_attach` before it returns.
    // The fake does not, so record the same mapping here: the point of the
    // assertion below is that `close` calls the source while it still
    // exists, exactly as the real source needs.
    lock(limb_sessions()).insert(opened.limb_id.clone(), "fake-session".to_string());

    plane.close(&opened.limb_id).expect("close");
    assert_eq!(
        lock(&recording.detached).as_slice(),
        std::slice::from_ref(&opened.limb_id),
        "the close has to name the limb it released"
    );
    assert_eq!(
        lock(&recording.mapped_when_detached).as_slice(),
        &[true],
        "detach must run before the mapping the shell call needs is forgotten"
    );
}

/// The lease is what decides `held`, not the caller.
///
/// This is the cross platform half of the socket test: it pins the body's
/// two load bearing fields to the lease phase a hold and a release produce,
/// so the case that used to say `held:true` for a limb nobody was driving
/// cannot come back through the report builder.
#[test]
fn a_lease_report_takes_held_from_the_lease() {
    let held = lease_report(
        "s1",
        true,
        agent_lease::LeasePhase::Held,
        Some("dvv"),
        vec!["type".to_string()],
    );
    assert_eq!(held["held"], true);
    assert_eq!(held["phase"], "held");
    assert_eq!(held["holderLabel"], "dvv");

    let released = lease_report(
        "s1",
        false,
        agent_lease::LeasePhase::Unheld,
        None,
        Vec::new(),
    );
    assert_eq!(released["held"], false, "a released lease is not driving");
    assert_eq!(released["phase"], "unheld");
}

/// The wire demultiplexer, over a real Windows pipe.
///
/// The unix socket test (`tests/exec_over_socket.rs`) is `cfg(unix)` and
/// this machine cannot run it, and `common/mod.rs` has no server on
/// purpose. So this module stands one pipe up itself: the link under test
/// is the real [`Link`], with its real I/O thread and real framing, and the
/// far side is a fixed responder that decides nothing.
///
/// ## Why a pipe and not a duplex
///
/// [`Link`] holds a `Stream`, which on Windows is a tokio named pipe client
/// and on unix a tokio `UnixStream`; there is no common in-memory type to
/// substitute without changing the production type just for the test. A
/// named pipe is the actual transport, so the test and the product agree
/// about the thing being tested. The demultiplexing above the transport is
/// the same code on both platforms, which is why one platform's proof is
/// worth something for the other.
#[cfg(windows)]
mod pipelined {
    use super::*;
    use serde_json::{json, Value};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::windows::named_pipe::NamedPipeServer;

    /// A link and the server end of one real pipe instance.
    ///
    /// `spawn_link` does not return until `hello` has been answered, so it
    /// runs on its own thread and this one plays the shell for the
    /// greeting. That is the same order the product uses, not a shortcut.
    async fn pipe_link(name: String) -> (Arc<Link>, NamedPipeServer) {
        let mut server = local_pipe::create(&name, true).expect("the test pipe is created");
        let (ready, greeting) = std::sync::mpsc::channel();
        let client_name = name.clone();
        std::thread::spawn(move || {
            let link = spawn_link(move || {
                tokio::net::windows::named_pipe::ClientOptions::new()
                    .open(&client_name)
                    .map_err(transport)
            });
            let _ = ready.send(link);
        });
        tokio::time::timeout(Duration::from_secs(2), server.connect())
            .await
            .expect("the client connected")
            .expect("the pipe accepted");
        let hello = read_request(&mut server).await;
        assert_eq!(hello["method"], json!("hello"), "the first frame is hello");
        let body = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": hello["id"].clone(),
            "result": { "protocol": DVVP, "attachmentId": "att_test" },
        }))
        .expect("the greeting encodes");
        let mut framed = vec![MSG_JSONRPC, 0, 0, 0];
        framed.extend_from_slice(&(body.len() as u32).to_le_bytes());
        framed.extend_from_slice(&body);
        server
            .write_all(&framed)
            .await
            .expect("the client is there");
        server.flush().await.expect("flushed");
        let link = greeting
            .recv_timeout(Duration::from_secs(2))
            .expect("the link reported its greeting")
            .expect("the greeting was accepted");
        (link, server)
    }

    async fn read_request(server: &mut NamedPipeServer) -> Value {
        let mut header = [0u8; 8];
        server.read_exact(&mut header).await.expect("a request");
        assert_eq!(header[0], MSG_JSONRPC, "this client sends one lane");
        let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
        let mut payload = vec![0u8; len];
        server
            .read_exact(&mut payload)
            .await
            .expect("a whole request");
        serde_json::from_slice(&payload).expect("a request is JSON")
    }

    async fn write_answer(server: &mut NamedPipeServer, request: &Value, method: &str) {
        let body = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": request["id"].clone(),
            "result": { "method": method, "requestId": request["id"].clone() },
        }))
        .expect("an answer encodes");
        let mut framed = vec![MSG_JSONRPC, 0, 0, 0];
        framed.extend_from_slice(&(body.len() as u32).to_le_bytes());
        framed.extend_from_slice(&body);
        server
            .write_all(&framed)
            .await
            .expect("the client is there");
        server.flush().await.expect("flushed");
    }

    /// A status call answers while an exec is outstanding.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_status_call_answers_while_an_exec_is_outstanding() {
        let name = format!(r"\\.\pipe\dvv-pipeline-both-{}", std::process::id());
        let (link, mut server) = pipe_link(name).await;
        let release = Arc::new(tokio::sync::Notify::new());
        let stand_in = tokio::spawn({
            let release = release.clone();
            async move {
                // The two calls race, so the frames are identified by the
                // method rather than by the order they happen to arrive.
                let (mut exec, mut status) = (None, None);
                while exec.is_none() || status.is_none() {
                    let request = read_request(&mut server).await;
                    match request["method"].as_str() {
                        Some("limb.exec") => exec = Some(request),
                        Some("limb.status") => status = Some(request),
                        other => panic!("the test asked for {other:?}"),
                    }
                }
                let status = status.expect("the status arrived");
                write_answer(&mut server, &status, "limb.status").await;
                // Hold the exec until the test has seen the status land.
                release.notified().await;
                let exec = exec.expect("the exec arrived");
                write_answer(&mut server, &exec, "limb.exec").await;
            }
        });

        let exec_link = Arc::clone(&link);
        let (exec_done, exec_replies) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = exec_done.send(exec_link.request("limb.exec", json!({})));
        });
        let status_link = Arc::clone(&link);
        let (status_done, status_replies) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = status_done.send(status_link.request("limb.status", json!({})));
        });

        // The claim: the status is answered while the exec is still
        // outstanding, not after the exec's driver gets round to it.
        let status = status_replies
            .recv_timeout(Duration::from_millis(500))
            .expect("a status answered inside 500 ms while an exec was outstanding")
            .expect("the status call succeeded");
        assert_eq!(status["method"], json!("limb.status"));
        assert!(
            exec_replies.try_recv().is_err(),
            "the exec has not been answered yet"
        );

        release.notify_one();
        let exec = exec_replies
            .recv_timeout(Duration::from_secs(2))
            .expect("the exec answered once its driver did")
            .expect("the exec call succeeded");
        assert_eq!(exec["method"], json!("limb.exec"));
        // Each call was woken by the reply carrying ITS id. The ids the far
        // side echoed differ, which is what correlation by id means.
        assert_ne!(status["requestId"], exec["requestId"]);
        stand_in.await.expect("the stand in finished");
    }

    /// Killing the plane mid-exec fails the call instead of hanging it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_dead_plane_fails_an_outstanding_exec_instead_of_hanging() {
        let name = format!(r"\\.\pipe\dvv-pipeline-dead-{}", std::process::id());
        let (link, mut server) = pipe_link(name).await;
        let drop_server = tokio::spawn(async move {
            // Read the exec and drop the only server handle without
            // answering it: the client's blocked read must see the pipe
            // end and turn into an error, not wait for the command's own
            // deadline.
            let request = read_request(&mut server).await;
            assert_eq!(request["method"], json!("limb.exec"));
        });
        let (done, replies) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(link.request("limb.exec", json!({})));
        });
        let error = replies
            .recv_timeout(Duration::from_secs(2))
            .expect("the call failed promptly instead of hanging")
            .expect_err("a dead plane is a failure and not a result");
        assert_eq!(error.code, codes::LIMB_GONE);
        drop_server.await.expect("the stand in dropped the pipe");
    }
}
