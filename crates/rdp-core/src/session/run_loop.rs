//! The connected state pump (PRDRDP/12 §4.4, PRDRDP/06 §2.2).
//!
//! A `tokio::select!` over the framer, the command channel, a one second
//! stats tick and cancellation, with the same two orderings
//! `crates/vnc-core/src/session/run_loop.rs:685` makes and for the same
//! reasons: `biased` so a teardown cannot be starved by a busy server, and
//! the socket polled before the command channel so a burst of input cannot
//! stall the picture.
//!
//! One structural difference from the RFB loop, and it is the only one that
//! is not a copy. **Nothing in this loop touches the socket's write half.**
//! The stream is split before the loop starts, the write half is moved into
//! [`crate::transport::writer`], and the loop holds only an
//! `mpsc::Sender<Outbound>`. [`RunLoop::send`] is a channel send, not a
//! socket write. That is what makes the "no write inside a `select!` arm"
//! rule structural rather than a convention: the operation that is not
//! cancellation safe, a partial `write_all`, does not appear in this loop at
//! all (PRDRDP/00 R10).
//!
//! # Cancellation safety, await by await
//!
//! | Await | Where | Safe because |
//! |---|---|---|
//! | `cancel.cancelled()` | select arm | `CancellationToken::cancelled` holds no state |
//! | `self.framer.read()` | select arm | ours; see [`crate::transport::framer`], whose only await is `read_buf` into a buffer the framer owns |
//! | `commands.recv()` | select arm | `mpsc::Receiver::recv` never consumes a message from a dropped future |
//! | `stats_tick.tick()` | select arm | `Interval::tick` with `MissedTickBehavior::Skip`: a dropped tick is simply not observed |
//! | `self.send(..)` | branch body | `mpsc::Sender::send` either delivered the message or did not, never half of one |
//! | `emit(events, ..)` | branch body | the same, and it can block for a long time, which is intended backpressure |
//!
//! Decoding is on this task and does not await, which is what makes the duty
//! cycle figure decode time and nothing else (PRDRDP/04 §10.2).

use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use rdp_pdu::mcs::DomainMcsPdu;
use rdp_pdu::rdp::{decode_io_pdu, IoPdu, IoPduContext, ShareDataPdu, SharePdu, SlowPathClass};
use rdp_pdu::update::fastpath::{FastPathReassembler, FastPathUpdate, FastPathUpdatePdu};
use rdp_pdu::update::slowpath::{GraphicsUpdate, PointerPdu};
use rdp_pdu::{x224, Decode, Reader};
use remote_core::{
    pump::{stats_interval, LivenessProbe, StatsWindow},
    ClientCommand, DecodedRect, ProtocolEvent, RdpEvent, SessionEvent,
};
use tokio::io::AsyncRead;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::channels::{ChannelCtx, Outbox, StaticChannels};
use crate::connection::activate::{self, Activated};
use crate::connection::ChannelMap;
use crate::error::{ConnectStage, RdpError, Result};
use crate::options::ResolvedOptions;
use crate::session::cookie::ReconnectCookie;
use crate::session::graphics::Graphics;
use crate::session::input::{self, Input};
use crate::session::redirect::Redirection;
use crate::session::signal::{DisconnectSignal, SessionSignal};
use crate::transport::framer::{Framed, FramedKind, Framer};
use crate::transport::writer::Outbound;

// The dead-peer budget now lives in `remote_core::pump::PROBE_TIMEOUT`; the
// measurement behind it: the probe is a message the far side's own loop must
// answer, so silence past the budget is a wedged loop, not a quiet desktop.
// TCP keepalive cannot substitute: a loop wedged while its kernel still ACKs
// keepalives is a live socket forever.

/// Re-send an unanswered probe after this, so one lost answer does not
/// decide the session.
///
/// Only the ANSWER clock moves on a re-send. The dead-peer anchor
/// (`LivenessProbe::deadline_anchor`) is the first unanswered probe of the streak
/// and deliberately does not, or a peer that never answers would be probed
/// for ever (`crates/vnc-core/src/session/run_loop.rs:104`). Five seconds,
/// as there.
const PROBE_STALE: Duration = remote_core::pump::PROBE_STALE;

// The strike rule now lives in `remote_core::pump::LivenessProbe`; this is
// the measurement behind it. A server may round a one pixel redraw up to a
// repaint of much more than the region named, and then the probe costs more
// than the detection it buys — the exact measurement that made the RFB
// one-pixel probe switch itself off. Two in a row, as there: once for a
// window that opened at the wrong moment, once to be sure. Once off,
// detection falls back to what it was before this probe existed — the
// transport's keepalive schedule, which bounds a dead socket and nothing
// else.

/// Bytes of answer that read a one pixel probe's response as a repaint of
/// far more than the region it named (see `remote_core::pump`).
///
/// 64 KiB is several tiles of 32bpp at any sane depth: an answer to a
/// one-pixel question that arrived this big was not one.
const PROBE_ANSWER_MAX_BYTES: u64 = 64 * 1024;

/// How a connection ended when it did not fail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunOutcome {
    /// The user asked to disconnect (`ClientCommand::Disconnect`).
    UserDisconnect,
    /// The server ended it, and said whether a user asked for that.
    ServerDisconnect {
        /// True for `rn-user-requested`, which is a logoff and not a failure.
        user_requested: bool,
    },
}

/// The pump's outcome, named for what the supervisor does with it.
///
/// `remote_core::reconnect::RunOutcome` is the supervisor's vocabulary and
/// this is the protocol's, and both would otherwise be `RunOutcome` in one
/// file (`crate::session::mod`).
pub type Attempt = RunOutcome;

/// What one pass of the select loop decided to do.
enum Step {
    Pdu(Result<Framed>),
    Command(Option<ClientCommand>),
    Tick,
    Cancelled,
}

/// The connected state pump.
pub struct RunLoop<R> {
    framer: Framer<R>,
    outbound: mpsc::Sender<Outbound>,
    channels: ChannelMap,
    /// The static virtual channels and everything under them: drdynvc, the
    /// graphics pipeline and the clipboard (`crate::channels`).
    ///
    /// The pump knows two things about this field. Data that is not on the
    /// I/O channel goes into it, and a clipboard command goes into it. Adding
    /// a channel does not change this file, which is the whole point of the
    /// registry.
    vc: StaticChannels,
    /// Events the shell had not drained at the last dispatch.
    ///
    /// Read off the event channel once per pass rather than per PDU, and
    /// handed to the channel handlers so the EGFX frame acknowledgement can
    /// report a real `queueDepth` (MS-RDPEGFX 2.2.2.13). See
    /// [`crate::channels::egfx::Egfx::frame_acknowledge`].
    event_backlog: u32,
    /// The options, kept because a Deactivate All can restart the capability
    /// exchange from inside this loop and the Confirm Active is built from
    /// them (MS-RDPBCGR 1.3.1.3, PRDRDP/06 §6.1).
    opts: ResolvedOptions,
    /// What the capability exchange settled, replaced on a reactivation.
    activated: Activated,
    /// The bitmap and pointer decoders, and the palette and cursor cache they
    /// carry between updates.
    graphics: Graphics,
    /// The keyboard and pointer state the input path needs between commands.
    input: Input,
    /// Fast path fragment reassembly (MS-RDPBCGR 2.2.9.1.2.1). The only piece
    /// of cross PDU state `rdp-pdu` owns, driven from here.
    reassembler: FastPathReassembler,
    /// The last `ERRINFO` the server latched, so the disconnect reports why
    /// rather than reporting a bare close (MS-RDPBCGR 2.2.5.1.1).
    error_info: Option<RdpError>,
    /// An auto reconnect cookie that arrived during this connection
    /// (MS-RDPBCGR 2.2.4.2). Handed to the supervisor when the pump ends, so
    /// it survives into the next attempt and no further.
    cookie: Option<ReconnectCookie>,
    /// The stored cookie must not be offered again: the server rejected it
    /// (2.2.4.1) or the user hung up (PRDRDP/06 §5.5.4).
    cookie_discarded: bool,
    /// A Server Redirection this session was told to follow
    /// (MS-RDPBCGR 2.2.13.1).
    redirect: Option<Redirection>,
    /// A Disconnect arrived while the loop was busy: unwind without reading
    /// further.
    ///
    /// The same shape the VNC loop uses, and for the same reason. A Disconnect
    /// that arrives while the event channel is full is served inside
    /// [`Self::emit_serving_input`], which is not the place the loop reads
    /// its outcome from. Dropping the outcome there would end the session as
    /// a TRANSIENT failure, and the supervisor would dial the machine again
    /// and undo the user's own disconnect.
    pending_outcome: Option<RunOutcome>,
    received: Arc<AtomicU64>,
    sent: Arc<AtomicU64>,
    stats_window: StatsWindow,
    /// Frames and rectangles handed to the renderer since the last tick.
    frames_since_tick: u32,
    rects_decoded: u64,
    /// Monotonic graphics-update count used as the liveness probe baseline.
    /// The framer's byte counter is NOT proof of life: control PDUs and
    /// heartbeats arrive on the same socket while the graphics pipeline is
    /// wedged, and clearing the dead-peer anchor on those left a frozen
    /// session with a live socket forever.
    graphics_evidence: u64,
    /// Byte size of the frames counted above, so an oversized repaint can be
    /// recognised after the probe closed without trusting control traffic.
    graphics_bytes: u64,
    /// Frame count at the last tick, for detecting a quiet graphics streak
    /// independently of control traffic on the socket.
    last_evidence: u64,
    /// The liveness probe's answer clock, dead streak anchor, strikes and
    /// disabling rule live in `remote_core::pump::LivenessProbe`. RDP keeps
    /// only its own instrument: the graphics frame counter and byte count
    /// when the probe went out.
    probe_baseline: Option<u64>,
    probe_baseline_bytes: u64,
    liveness: LivenessProbe,
    /// The event vector a dispatch filled, returned here by `act` once the
    /// shell has received its events. Dispatches take it with `mem::take`, so
    /// a steady session grows it once instead of once per PDU.
    event_scratch: Vec<SessionEvent>,
}

impl<R: AsyncRead + Unpin> RunLoop<R> {
    /// Wire up one connection's pump.
    ///
    /// Eight arguments and not a struct, because every one of them is produced
    /// exactly once by [`crate::session::connect::run_once`] and a builder
    /// would be a second place for one to go missing.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        framer: Framer<R>,
        outbound: mpsc::Sender<Outbound>,
        channels: ChannelMap,
        opts: ResolvedOptions,
        activated: Activated,
        view_only: bool,
        received: Arc<AtomicU64>,
        sent: Arc<AtomicU64>,
    ) -> Self {
        Self {
            vc: {
                let mut channels = StaticChannels::new(&channels);
                channels
                    .set_audio_enabled(matches!(opts.audio, remote_core::AudioMode::PlayLocally));
                channels
            },
            event_backlog: 0,
            framer,
            outbound,
            channels,
            graphics: Graphics::new(activated.desktop),
            input: Input::new(activated.desktop, activated.server_input_flags, view_only),
            reassembler: FastPathReassembler::new(),
            error_info: None,
            cookie: None,
            cookie_discarded: false,
            redirect: None,
            pending_outcome: None,
            opts,
            activated,
            received,
            sent,
            stats_window: StatsWindow::default(),
            frames_since_tick: 0,
            rects_decoded: 0,
            graphics_evidence: 0,
            graphics_bytes: 0,
            last_evidence: 0,
            probe_baseline: None,
            probe_baseline_bytes: 0,
            liveness: LivenessProbe::default(),
            event_scratch: Vec::new(),
        }
    }

    /// The auto reconnect cookie this connection was given, if any.
    ///
    /// Read once, by [`crate::session::connect`], after the pump has ended.
    /// The cookie is a bearer credential and this is the only way out of the
    /// pump for one; nothing here can emit it, log it or persist it.
    pub fn take_cookie(&mut self) -> Option<ReconnectCookie> {
        self.cookie.take()
    }

    /// True when whatever cookie the supervisor was holding must be thrown
    /// away: the server rejected it, or the user disconnected deliberately.
    #[must_use]
    pub const fn cookie_discarded(&self) -> bool {
        self.cookie_discarded
    }

    /// The redirection this session was told to follow, if any.
    pub fn take_redirect(&mut self) -> Option<Redirection> {
        self.redirect.take()
    }

    /// Queue bytes for the writer task. Never writes to the socket.
    ///
    /// Uses `send().await` because dropping a protocol frame desynchronises
    /// the stream. A full queue parks this loop, which is the backpressure we
    /// want. A closed channel means the writer task is gone, which means the
    /// connection is finished, so it surfaces as
    /// [`RdpError::ConnectionClosed`].
    ///
    /// `&mut self` rather than `&self`, and the reason is worth a line
    /// because it looks like an oversight. An `async fn` taking `&self` holds
    /// a `&Self` across its await, which makes the whole session future
    /// require `Self: Sync`, and `RunLoop` holds a `ReadHalf<BoxedStream>`
    /// over `dyn Stream`, which is `Send` and not `Sync`
    /// (`crates/vnc-transport/src/lib.rs:28`). `&mut Self` needs only `Send`.
    async fn send(&mut self, out: Outbound) -> Result<()> {
        self.outbound
            .send(out)
            .await
            .map_err(|_| RdpError::ConnectionClosed)
    }

    /// Run until the session ends.
    ///
    /// `pending` is whatever the connection sequence read ahead of itself: a
    /// server is allowed to start drawing before the Font Map arrives, and
    /// those updates belong here rather than in the bin.
    ///
    /// # Errors
    ///
    /// [`RdpError::Cancelled`] on a teardown, and whatever the framer or a
    /// dispatch reported.
    pub async fn run(
        &mut self,
        pending: Vec<Framed>,
        events: &mpsc::Sender<SessionEvent>,
        commands: &mut mpsc::Receiver<ClientCommand>,
        cancel: &CancellationToken,
    ) -> Result<RunOutcome> {
        for framed in pending {
            let signal = self.dispatch(&framed)?;
            self.act(signal, events, commands).await?;
        }

        // A desktop taller than the connection request could carry was asked
        // for at the clamped size; this asks for the rest. The display control
        // channel is not open yet, and does not need to be: the request is
        // held and sent when the channel reports its capabilities.
        if self.opts.desktop_wanted != self.opts.desktop {
            let (width, height) = self.opts.desktop_wanted;
            let ctx = self.channel_ctx();
            let mut out = Outbox::new();
            self.vc.resize(
                u32::from(width),
                u32::from(height),
                self.opts.scale_factor,
                ctx,
                &mut out,
            )?;
            self.flush_channel(out).await?;
        }

        let mut stats_tick = stats_interval();

        loop {
            // A Disconnect that arrived while the loop was busy serving
            // input is honoured before anything else. It is the user hanging
            // up, and the alternative is a session that ends as a transient
            // failure and is dialled again.
            if let Some(outcome) = self.pending_outcome.take() {
                return Ok(outcome);
            }
            // Sampled once per pass rather than per PDU: it is the only
            // observable measure of how far behind the renderer is, and it is
            // what the graphics channel reports back as `queueDepth`.
            self.event_backlog = backlog(events);

            let step = tokio::select! {
                biased;
                () = cancel.cancelled() => Step::Cancelled,
                // Cancel keeps priority; the other three are FAIR among
                // themselves. A flat biased select let a busy server that
                // always had a PDU ready starve both commands (including
                // Disconnect) and the tick that drives the liveness probe,
                // making the session unresponsive exactly when it was busiest.
                // The same fix lives in the VNC run loop.
                step = async {
                    tokio::select! {
                        framed = self.framer.read() => Step::Pdu(framed),
                        cmd = commands.recv() => Step::Command(cmd),
                        _ = stats_tick.tick() => Step::Tick,
                    }
                } => step,
            };

            match step {
                Step::Cancelled => {
                    self.teardown().await;
                    return Err(RdpError::Cancelled);
                }
                Step::Pdu(Err(e)) => return Err(self.explain(e)),
                Step::Pdu(Ok(framed)) => {
                    // Parsing and decoding are synchronous and CPU bound: they
                    // happen on this thread and do not await, which is what
                    // makes the duty cycle figure decode time and nothing
                    // else.
                    let signal = match self.dispatch(&framed) {
                        Ok(signal) => signal,
                        Err(e) => return Err(self.explain(e)),
                    };
                    if let Some(outcome) = self.act(signal, events, commands).await? {
                        return Ok(outcome);
                    }
                }
                // The handle was dropped: nobody can control this session any
                // more. Treat it as cancellation, which is what the RFB loop
                // does at the same point.
                Step::Command(None) => {
                    self.teardown().await;
                    return Err(RdpError::Cancelled);
                }
                Step::Command(Some(cmd)) => {
                    if let Some(outcome) = self.handle_command(cmd, events).await? {
                        return Ok(outcome);
                    }
                }
                Step::Tick => self.tick(events).await?,
            }
        }
    }

    /// Deliver one dispatch's events, then put the vector back in the pool.
    ///
    /// The events themselves are owned by the shell; only the allocation is
    /// reused. An error on one event stops the rest, exactly as the old
    /// `?`-in-the-loop did, and the vector still goes back before returning.
    async fn emit_events(
        &mut self,
        mut produced: Vec<SessionEvent>,
        events: &mpsc::Sender<SessionEvent>,
        commands: &mut mpsc::Receiver<ClientCommand>,
    ) -> Result<()> {
        let mut result = Ok(());
        for event in produced.drain(..) {
            self.count_frame(&event);
            if let Err(e) = self.emit_serving_input(events, event, commands).await {
                result = Err(e);
                break;
            }
        }
        self.event_scratch = produced;
        result
    }

    /// Carry out one signal. Returns `Some` when the session ended.
    async fn act(
        &mut self,
        signal: SessionSignal,
        events: &mpsc::Sender<SessionEvent>,
        commands: &mut mpsc::Receiver<ClientCommand>,
    ) -> Result<Option<RunOutcome>> {
        match signal {
            SessionSignal::Handled { reply } => {
                if let Some(bytes) = reply {
                    self.send(Outbound::Frame(bytes)).await?;
                }
            }
            SessionSignal::Output {
                events: produced,
                reply,
            } => {
                // The reply goes first: a Confirm Active the server is waiting
                // for must not sit behind a slow webview draining the event
                // channel.
                if let Some(bytes) = reply {
                    self.send(Outbound::Frame(bytes)).await?;
                }
                self.emit_events(produced, events, commands).await?;
            }
            SessionSignal::Channel {
                events: produced,
                frames,
            } => {
                // Same ordering rule as `Output`: what the server is waiting
                // for goes out before a slow webview gets a say. A cliprdr
                // format list response that sits behind the renderer hangs
                // copy and paste on the server for every application
                // (MS-RDPECLIP 3.1.5.2.4).
                for bytes in frames {
                    self.send(Outbound::Frame(bytes)).await?;
                }
                self.emit_events(produced, events, commands).await?;
            }
            SessionSignal::Ignored(why) => {
                tracing::trace!(why, "ignored pdu");
            }
            SessionSignal::Terminate(signal) => {
                tracing::info!(?signal, "the server ended the session");
                // A redirection is not a failure and has somewhere to be: the
                // supervisor is about to dial the target, and reporting a
                // latched error code instead would stop the session in front
                // of the user (MS-RDPBCGR 3.2.5.3.1).
                if let Some(redirect) = self.redirect.as_ref() {
                    // The routing token and the redirection password are
                    // NEVER in the event: the shell shows this as a note, and
                    // the driver performs the redirect itself
                    // (`remote_core::RdpEvent::Redirected`).
                    let target = redirect.describe();
                    let session_id = redirect.session_id;
                    remote_core::emit(
                        events,
                        SessionEvent::Protocol(ProtocolEvent::Rdp(RdpEvent::Redirected {
                            target,
                            session_id,
                        })),
                    )
                    .await?;
                    // The far end is still there and waiting for us to hang
                    // up, so the close is ordered rather than a dropped
                    // socket (PRDRDP/06 §6.4).
                    self.teardown().await;
                    return Ok(Some(RunOutcome::ServerDisconnect {
                        user_requested: false,
                    }));
                }
                // A latched `ERRINFO` is why the session ended, and it says
                // more than "the server ended it" (MS-RDPBCGR 2.2.5.1.1).
                if let Some(e) = self.error_info.take() {
                    return Err(e);
                }
                return Ok(Some(RunOutcome::ServerDisconnect {
                    user_requested: signal.is_user_requested(),
                }));
            }
        }
        Ok(None)
    }

    /// Replace a bare close with the reason the server already gave.
    ///
    /// MS-RDPBCGR 1.3.1.4.2 makes every closing PDU optional, so a server that
    /// sent a Set Error Info PDU and then hung up has told us why and we would
    /// otherwise report "connection closed by peer".
    fn explain(&mut self, e: RdpError) -> RdpError {
        match e {
            RdpError::ConnectionClosed | RdpError::Io(_) => self.error_info.take().unwrap_or(e),
            other => other,
        }
    }

    /// Parse one framed PDU and say what the lifecycle has to do about it.
    ///
    /// Pure with respect to I/O: it never writes, which is what lets it be
    /// called from a match arm and unit tested against a byte slice with no
    /// socket and no runtime.
    ///
    /// # Errors
    ///
    /// [`RdpError::Pdu`] when the frame did not parse, and
    /// [`RdpError::Protocol`] for a channel we never joined, which means the
    /// server is confused about the session and is not something to carry on
    /// through.
    pub fn dispatch(&mut self, framed: &Framed) -> Result<SessionSignal> {
        match framed.kind {
            FramedKind::Tpkt => self.dispatch_tpkt(&framed.frame),
            FramedKind::FastPath => self.dispatch_fastpath(&framed.frame),
        }
    }

    /// One Server Fast-Path Update PDU (MS-RDPBCGR 2.2.9.1.2).
    ///
    /// Most of a live session's bytes arrive here. One PDU carries a sequence
    /// of records, each with its own update code and its own fragmentation
    /// state, so the records are walked in place and pushed through the
    /// reassembler one at a time.
    fn dispatch_fastpath(&mut self, frame: &Bytes) -> Result<SessionSignal> {
        let pdu = FastPathUpdatePdu::decode(&mut Reader::new(frame))?;
        let mut rects: Vec<DecodedRect> = Vec::new();
        let mut events: Vec<SessionEvent> = std::mem::take(&mut self.event_scratch);

        for item in pdu.updates() {
            let update = item?;
            // Phase 1 advertises no bulk compression at all (PRDRDP/04 §4.13),
            // so this bit must never arrive. A server that compresses without
            // being asked produces garbage pixels rather than an obvious
            // failure, which is why this is an error and not a pass through.
            update.header.ensure_uncompressed()?;

            // Two disjoint field borrows: the reassembler hands out a view of
            // its own buffer and the decoders write through the other. Taking
            // them separately is what lets a `FASTPATH_FRAGMENT_LAST` be
            // decoded without copying the reassembled bytes first.
            let reassembler = &mut self.reassembler;
            let graphics = &mut self.graphics;
            let Some(complete) = reassembler.push(update.header, update.data.as_slice())? else {
                continue;
            };
            let fp = FastPathUpdate::decode_body(complete.update_code, complete.data).inspect_err(
                |e| {
                    tracing::error!(
                        error = %e,
                        update_code = complete.update_code,
                        body = %crate::connection::mcs::hex_dump(complete.data),
                        "a fast path update did not parse"
                    );
                },
            )?;
            match fp {
                FastPathUpdate::Graphics(update) => {
                    route_graphics(graphics, &update, &mut rects)?;
                }
                FastPathUpdate::Pointer(update) => {
                    if let Some(event) = graphics.pointer(&update)? {
                        // A cursor is not a frame: flushing the rectangles
                        // collected so far keeps the order the server chose,
                        // which is what makes a shape change land on the frame
                        // it belongs to.
                        flush(&mut rects, &mut events);
                        events.push(event);
                    }
                }
                FastPathUpdate::SurfaceCommands(_) => {
                    // We do not advertise the Surface Commands capability set
                    // (`crate::connection::activate::client_capabilities`
                    // removes it), so a server that sends one is drawing into
                    // a surface we never agreed to have.
                    return Err(RdpError::Protocol(
                        "the server sent a surface command after this client removed the \
                         Surface Commands capability set (MS-RDPBCGR 2.2.9.2, PRDRDP/04 §2.8)"
                            .to_owned(),
                    ));
                }
            }
        }
        flush(&mut rects, &mut events);
        Ok(SessionSignal::Output {
            events,
            reply: None,
        })
    }

    fn dispatch_tpkt(&mut self, frame: &Bytes) -> Result<SessionSignal> {
        let mut r = Reader::new(frame);
        let mut body = x224::read_data_tpdu(&mut r)?;
        let pdu = DomainMcsPdu::decode(&mut body)?;
        match pdu {
            DomainMcsPdu::DisconnectProviderUltimatum { reason } => Ok(SessionSignal::Terminate(
                DisconnectSignal::from_reason(reason),
            )),
            DomainMcsPdu::SendDataIndication {
                channel_id,
                payload,
                ..
            } => {
                // A channel id we never joined means the server is confused
                // about the session. An unknown PDU type on a channel we did
                // join is normal and is ignored; the two are told apart here
                // because only the first is a reason to stop.
                if !self.channels.knows(channel_id) {
                    return Err(RdpError::Protocol(format!(
                        "data arrived on channel {channel_id}, which we never joined \
                         (MS-RDPBCGR 2.2.1.13.3.1)"
                    )));
                }
                if channel_id != self.channels.io_channel_id {
                    if self.vc.handles(channel_id) {
                        let ctx = self.channel_ctx();
                        let mut out = Outbox::new();
                        match self
                            .vc
                            .deliver(channel_id, payload.as_slice(), ctx, &mut out)
                        {
                            Ok(()) => {}
                            Err(e) => {
                                if !self.vc.disable_clipboard(channel_id) {
                                    return Err(e);
                                }
                                tracing::warn!(
                                    channel_id,
                                    error = %e,
                                    "clipboard channel failed and was disabled"
                                );
                                return Ok(SessionSignal::Ignored(
                                    "malformed virtual channel PDU; channel isolated",
                                ));
                            }
                        }
                        return Ok(SessionSignal::Channel {
                            events: out.events,
                            frames: out.frames,
                        });
                    }
                    // What is left is the message channel, which carries
                    // connect time auto detect and the heartbeat. Neither is
                    // acted on, and both are length prefixed, so skipping
                    // cannot desync (MS-RDPBCGR 2.2.1.4.5, PRDRDP/05 §5.1).
                    tracing::trace!(
                        channel_id,
                        len = payload.len(),
                        "a pdu on a joined channel with no handler"
                    );
                    return Ok(SessionSignal::Ignored(
                        "a pdu on the message channel, which this build does not act on",
                    ));
                }
                self.dispatch_io(payload.as_slice())
            }
            // The client sends these; a server that echoes one back is
            // confused, and answering it would be worse than ignoring it.
            other => Ok(SessionSignal::Ignored(match other {
                DomainMcsPdu::ErectDomainRequest { .. } => "erect domain request from a server",
                DomainMcsPdu::AttachUserRequest => "attach user request from a server",
                DomainMcsPdu::AttachUserConfirm { .. } => "late attach user confirm",
                DomainMcsPdu::ChannelJoinRequest { .. } => "channel join request from a server",
                DomainMcsPdu::ChannelJoinConfirm { .. } => "late channel join confirm",
                DomainMcsPdu::SendDataRequest { .. } => "send data request from a server",
                DomainMcsPdu::SendDataIndication { .. }
                | DomainMcsPdu::DisconnectProviderUltimatum { .. } => unreachable!("handled above"),
            })),
        }
    }

    /// One slow path PDU off the I/O channel.
    ///
    /// The class is [`SlowPathClass::Other`] and never anything else: after
    /// the Font Map the I/O channel carries Share Control PDUs and nothing
    /// with a security header, which is the second half of the rule
    /// [`crate::connection::activate`] documents.
    fn dispatch_io(&mut self, payload: &[u8]) -> Result<SessionSignal> {
        let mut r = Reader::new(payload);
        let IoPdu::Share(share) = decode_io_pdu(
            &mut r,
            IoPduContext::external_security(),
            SlowPathClass::Other,
        )?
        else {
            return Ok(SessionSignal::Ignored("a non share pdu on the I/O channel"));
        };

        let mut events: Vec<SessionEvent> = std::mem::take(&mut self.event_scratch);
        let mut reply = None;
        match share.as_ref() {
            SharePdu::FlowControl => {
                return Ok(SessionSignal::Ignored("a flow control pdu"));
            }
            // MS-RDPBCGR 1.3.1.3 lets a server restart the capability exchange
            // at any time, typically after a resolution change on its side.
            // The connect path and this loop answer it with the same bytes,
            // which is why `activation_reply` is where it is (PRDRDP/06 §6.1).
            SharePdu::DemandActive { pdu_source, pdu } => {
                let settled = activate::activated_from(pdu, *pdu_source, self.activated.desktop);
                tracing::info!(
                    share_id = settled.share_id,
                    width = settled.desktop.0,
                    height = settled.desktop.1,
                    "the server restarted the capability exchange"
                );
                reply = Some(activate::activation_reply(
                    &self.opts,
                    &self.channels,
                    &settled,
                )?);
                if settled.desktop != self.activated.desktop {
                    events.push(SessionEvent::DesktopResize {
                        width: settled.desktop.0,
                        height: settled.desktop.1,
                    });
                }
                self.graphics.reset(settled.desktop);
                self.input.set_desktop(settled.desktop);
                self.activated = settled;
            }
            SharePdu::DeactivateAll { .. } => {
                // The share is being torn down. A partial fragment sequence
                // belongs to the old share and must not be glued onto the new
                // one (MS-RDPBCGR 2.2.3.1), and the same is true one layer
                // out on every virtual channel (PRDRDP/05 §5.1 rule 6).
                self.reassembler.reset();
                self.vc.reset();
                tracing::info!("the server deactivated the share");
            }
            SharePdu::Data { pdu, .. } => {
                self.share_data(pdu, &mut events)?;
            }
            SharePdu::ServerRedirection { body, .. } => {
                return self.server_redirection(body.as_slice());
            }
            // The client sends this one; a server that echoes it back is
            // confused about which end it is.
            SharePdu::ConfirmActive { .. } => {
                return Ok(SessionSignal::Ignored(
                    "a confirm active from the server, which this build does not act on",
                ));
            }
        }
        Ok(SessionSignal::Output { events, reply })
    }

    /// One Share Data PDU (MS-RDPBCGR 2.2.8.1.1.1.2).
    fn share_data(&mut self, pdu: &ShareDataPdu<'_>, events: &mut Vec<SessionEvent>) -> Result<()> {
        use rdp_pdu::rdp::share::pdu_type2;

        match pdu {
            ShareDataPdu::SetErrorInfo(info) => {
                // Latched rather than raised: the server sends this and then
                // the ultimatum, and the code is what the disconnect should
                // report (MS-RDPBCGR 2.2.5.1.1).
                if let Err(e) = activate::error_info(pdu) {
                    events.push(SessionEvent::Protocol(ProtocolEvent::Rdp(
                        RdpEvent::ErrorInfo {
                            code: info.error_info.to_u32(),
                            symbol: info.error_info.symbol().to_owned(),
                            message: info.error_info.describe().to_owned(),
                        },
                    )));
                    tracing::warn!(error = %e, "the server latched an error code");
                    self.error_info = Some(e);
                }
            }
            ShareDataPdu::SaveSessionInfo(info) => {
                if let Some((domain, username)) = info.logon_identity() {
                    events.push(SessionEvent::Protocol(ProtocolEvent::Rdp(
                        RdpEvent::LogonInfo {
                            domain: domain.to_owned(),
                            username: username.to_owned(),
                            session_id: session_id(info),
                        },
                    )));
                }
                if let rdp_pdu::rdp::SaveSessionInfoPdu::Extended(extended) = info.as_ref() {
                    self.save_session_info_extended(extended, events);
                }
            }
            ShareDataPdu::Compressed(_) => {
                // Phase 1 advertises no bulk compression (PRDRDP/04 §4.13), so
                // a compressed body is a server compressing without being
                // asked, which produces garbage rather than an obvious
                // failure.
                return Err(RdpError::Protocol(
                    "the server compressed a share data pdu without being asked \
                     (MS-RDPBCGR 2.2.8.1.1.1.2)"
                        .to_owned(),
                ));
            }
            ShareDataPdu::Other { pdu_type2, body } => match *pdu_type2 {
                pdu_type2::UPDATE => {
                    let update = GraphicsUpdate::decode(&mut Reader::new(body.as_slice()))?;
                    let mut rects = Vec::new();
                    route_graphics(&mut self.graphics, &update, &mut rects)?;
                    flush(&mut rects, events);
                }
                pdu_type2::ARC_STATUS => self.auto_reconnect_status(body.as_slice()),
                pdu_type2::POINTER => {
                    let pointer = PointerPdu::decode(&mut Reader::new(body.as_slice()))?;
                    if let Some(event) = self.graphics.pointer(&pointer.update)? {
                        events.push(event);
                    }
                }
                other => {
                    tracing::trace!(pdu_type2 = other, "a share data pdu this build ignores");
                }
            },
            other => {
                tracing::trace!(
                    pdu_type2 = other.pdu_type2(),
                    "a share data pdu with nothing to do"
                );
            }
        }
        Ok(())
    }

    /// `TS_LOGON_INFO_EXTENDED` (MS-RDPBCGR 2.2.10.1.1.4).
    ///
    /// Two fields, and the first is the auto reconnect cookie. It can arrive
    /// at any point in a connected session and not only at logon, because the
    /// server rotates it hourly and sends the replacement unprompted
    /// (MS-RDPBCGR 5.5, PRDRDP/06 §5.5.5). Which is why this is in the pump
    /// and not in the connection sequence.
    fn save_session_info_extended(
        &mut self,
        extended: &rdp_pdu::rdp::control::LogonInfoExtended,
        events: &mut Vec<SessionEvent>,
    ) {
        if let Some(packet) = extended.auto_reconnect_cookie {
            // Replace rather than keep: an old cookie is worse than none,
            // because it costs a round trip and produces a rejection.
            let cookie = ReconnectCookie::from_server(&packet, std::time::Instant::now());
            tracing::info!(
                logon_id = cookie.logon_id(),
                "an auto reconnect cookie arrived"
            );
            self.cookie = Some(cookie);
            self.cookie_discarded = false;
            // No payload: the cookie is a bearer secret and the UI's only
            // legitimate interest is "a fast reconnect is now possible"
            // (`remote_core::RdpEvent::AutoReconnectArmed`).
            events.push(SessionEvent::Protocol(ProtocolEvent::Rdp(
                RdpEvent::AutoReconnectArmed,
            )));
        }
        if let Some(errors) = extended.logon_errors {
            // MS-RDPBCGR 2.2.10.1.1.4.1. The driver supplies the sentence, so
            // the UI never has to own a code table (PRDRDP/02 §9.4).
            let message = format!(
                "{} ({})",
                errors.notification_type.describe(),
                errors.notification_data.describe()
            );
            tracing::info!(
                notification = errors.notification_type.symbol(),
                data = errors.notification_data.symbol(),
                "the server reported a logon notification"
            );
            events.push(SessionEvent::Protocol(ProtocolEvent::Rdp(
                RdpEvent::LogonError {
                    notification_type: errors.notification_type.to_u32(),
                    notification_data: errors.notification_data.to_u32(),
                    message,
                },
            )));
        }
    }

    /// The Server Auto-Reconnect Status PDU (MS-RDPBCGR 2.2.4.1).
    ///
    /// The server checked the verifier we sent and it did not match, so it
    /// has already fallen back to a normal logon. MS-RDPBCGR 3.2.5.6.1: the
    /// client discards the cookie and carries on. **This is not a connection
    /// failure**, and treating it as one would turn a cosmetic rejection into
    /// a dead session.
    fn auto_reconnect_status(&mut self, body: &[u8]) {
        // Four bytes the specification requires to be zero. Read for the log
        // line and not acted on, because there is no second value defined.
        let status = Reader::new(body)
            .u32("SERVER_AUTO_RECONNECT_STATUS_PDU")
            .ok();
        tracing::info!(
            ?status,
            "the server rejected the auto reconnect cookie: discarding it and logging on normally"
        );
        self.cookie = None;
        self.cookie_discarded = true;
    }

    /// One Standard Server Redirection PDU (MS-RDPBCGR 2.2.13.2).
    ///
    /// The packet names a machine, a session and, usually, a credential to
    /// reach them with. Acting on it means ending this connection and dialling
    /// the target, which is what the supervisor does with
    /// [`RunLoop::take_redirect`]; the decision to follow it at all is
    /// [`Redirection::from_packet`]'s.
    ///
    /// `docs/RDP_SPEC_NOTES.md` §1.5 records that the packet's field order
    /// and its start offset are both inferred rather than known. Both failure
    /// modes land here as an `RdpError::Pdu` naming the field, or as a target
    /// this client refuses, and neither one is a connection to somewhere
    /// nobody named.
    fn server_redirection(&mut self, body: &[u8]) -> Result<SessionSignal> {
        use rdp_pdu::rdp::ServerRedirectionPacket;

        let packet = ServerRedirectionPacket::read_standard(&mut Reader::new(body))?;
        let Some(redirect) = Redirection::from_packet(&packet) else {
            // `LB_NOREDIRECT`, or a target we will not dial. Either way the
            // session carries on where it is, which is what the specification
            // says `LB_NOREDIRECT` means.
            return Ok(SessionSignal::Ignored(
                "a server redirection this client will not follow",
            ));
        };
        tracing::info!(?redirect, "the server redirected this session");
        self.redirect = Some(redirect);
        // The session is over on this socket: `act` emits the event, hangs
        // up in order, and the supervisor dials the target
        // (MS-RDPBCGR 3.2.5.3.1).
        Ok(SessionSignal::Terminate(DisconnectSignal::Redirected))
    }

    /// Act on one command from the shell.
    ///
    /// Returns `Some` when the command ends the session.
    ///
    /// `events` is here for one arm: a refused agent intent has to be answered
    /// and the answer is a `SessionEvent` (PRDAgentPlug/00 R28). Nothing else
    /// in this match emits, which is why it was not a parameter before.
    /// Send one event without letting a slow event consumer stall input.
    ///
    /// The events channel holds 256 and `emit` awaits room in it, so with the
    /// renderer behind (which is what a video playing on the remote screen
    /// does to it) that await parks the ENTIRE session: no pointer event, no
    /// keystroke, nothing reaches the socket until the consumer catches up.
    /// On this path the person clicks and nothing happens, which is worse
    /// than a slow picture.
    ///
    /// The RFB loop has had this fixed for a long time (see
    /// `crates/vnc-core/src/session/run_loop.rs`, `emit_serving_input`) and
    /// the fix was never brought across.
    ///
    /// `reserve` rather than `send` inside the `select!`, and this is the
    /// whole reason the shape is worth the lines: a `send` future dropped
    /// because the other branch won has consumed the event, so the frame
    /// would simply vanish. `reserve` only takes a slot; the event is still
    /// ours until a permit exists, and then handing it over cannot fail.
    async fn emit_serving_input(
        &mut self,
        events: &mpsc::Sender<SessionEvent>,
        event: SessionEvent,
        commands: &mut mpsc::Receiver<ClientCommand>,
    ) -> Result<()> {
        // A closed command channel returns None from `recv` immediately and
        // forever, which would turn this into a spin loop, so that branch is
        // disabled once it happens. The session is being torn down anyway;
        // the event still has to reach the shell.
        let mut commands_open = true;
        loop {
            tokio::select! {
                biased;
                permit = events.reserve() => {
                    // The sink is gone: the shell went away, which unwinds
                    // the session exactly as a cancellation does.
                    let permit = permit.map_err(|_| RdpError::Cancelled)?;
                    permit.send(event);
                    return Ok(());
                }
                cmd = commands.recv(), if commands_open => {
                    let Some(cmd) = cmd else {
                        commands_open = false;
                        continue;
                    };
                    // Every command is served here, and the input ones are
                    // the point of it: while the event channel is full, a
                    // keystroke still reaches the socket.
                    if let Some(outcome) = self.handle_command(cmd, events).await? {
                        // The session ended. The event is dropped on purpose:
                        // the socket is about to close and a frame nobody will
                        // render is worth nothing.
                        //
                        // The outcome is NOT dropped with it. A Disconnect
                        // that arrives here is the user hanging up, and a
                        // session that ends without saying so is a TRANSIENT
                        // failure: the supervisor would dial the machine
                        // again and undo the disconnect the user just asked
                        // for. The loop reads the outcome on its next pass.
                        self.pending_outcome = Some(outcome);
                        return Ok(());
                    }
                }
            }
        }
    }

    async fn handle_command(
        &mut self,
        cmd: ClientCommand,
        events: &mpsc::Sender<SessionEvent>,
    ) -> Result<Option<RunOutcome>> {
        match cmd {
            ClientCommand::Disconnect => {
                // A cookie that survives a deliberate sign out and lets the
                // next launch silently resume somebody's session is a security
                // smell, even though the protocol would permit it
                // (PRDRDP/06 §5.5.4).
                self.cookie = None;
                self.cookie_discarded = true;
                self.teardown().await;
                Ok(Some(RunOutcome::UserDisconnect))
            }
            ClientCommand::Pointer { x, y, button_mask } => {
                let events = self.input.pointer(x, y, button_mask);
                self.send_input(events).await?;
                Ok(None)
            }
            ClientCommand::Key {
                keysym,
                keycode,
                down,
            } => {
                let events = self.input.key(keysym, keycode, down);
                self.send_input(events).await?;
                Ok(None)
            }
            ClientCommand::ReleaseAllKeys => {
                let events = self.input.release_all();
                self.send_input(events).await?;
                Ok(None)
            }
            ClientCommand::SetViewOnly(on) => {
                if on {
                    // Turning view only on with keys held would leave them
                    // held on the server with no way to release them.
                    let release = self.input.release_all();
                    self.send_input(release).await?;
                }
                self.input.set_view_only(on);
                Ok(None)
            }
            ClientCommand::Refresh => {
                if !self.activated.server_refresh_rect_support {
                    // Recovery must not silently become an unsupported PDU.
                    // Reconnecting rebuilds the desktop from a fresh priming
                    // exchange, which is the only guaranteed full resync here.
                    return Err(RdpError::ConnectionClosed);
                }
                let bytes = self.encode_refresh()?;
                self.send(Outbound::Frame(bytes)).await?;
                Ok(None)
            }
            ClientCommand::ClipboardText(text) => {
                let ctx = self.channel_ctx();
                let mut out = Outbox::new();
                self.vc.clipboard_text(&text, ctx, &mut out)?;
                self.flush_channel(out).await?;
                Ok(None)
            }
            // The format bits are ignored: this build offers and asks for
            // text and nothing else, which is what the RFB path supports too
            // (`crates/vnc-core/src/clipboard/mod.rs`).
            ClientCommand::ClipboardRequest { .. } => {
                let ctx = self.channel_ctx();
                let mut out = Outbox::new();
                self.vc.clipboard_request(ctx, &mut out)?;
                self.flush_channel(out).await?;
                Ok(None)
            }
            // MS-RDPEDISP: the window changed size, so ask the server to
            // rebuild its desktop at the new one. The request is not stored
            // here; `RdpSessionSettings::requested_size` holds it so a
            // reconnect comes back at the size the user was using
            // (PRDRDP/05 §5.4).
            ClientCommand::RequestResize { width, height } => {
                let ctx = self.channel_ctx();
                let mut out = Outbox::new();
                self.vc.resize(
                    u32::from(width),
                    u32::from(height),
                    self.opts.scale_factor,
                    ctx,
                    &mut out,
                )?;
                self.flush_channel(out).await?;
                Ok(None)
            }
            ClientCommand::Agent(intent) => {
                // `PRDAgentPlug/00 R28`, and the answer is RFB's for a
                // different reason. RDP does have virtual channels, so the
                // refusal is not a property of the protocol the way it is for
                // RFB. It is a property of what is on the far side: every
                // channel this build opens is a defined MS-RDP* one
                // (cliprdr, display control, graphics, audio) with no room for
                // an arbitrary intent, and a channel that would run a command
                // on the server needs an agent installed THERE. A client
                // cannot invent one.
                //
                // Written above the catch all below on purpose. That arm logs
                // and returns, which for a quality preset is right and for an
                // intent is the silent drop `00 R28` exists to stop.
                remote_core::emit(
                    events,
                    SessionEvent::AgentRefused(
                        intent
                            .refuse("no RDP virtual channel in this build carries an agent intent"),
                    ),
                )
                .await?;
                Ok(None)
            }
            // Quality arrives with the channels that carry it
            // (PRDRDP/05 §5.4). Dropping a command silently would be one the
            // shell believes it sent, so it says so once.
            other => {
                tracing::debug!(?other, "command has no wire path yet");
                Ok(None)
            }
        }
    }

    /// What a channel handler needs to answer one PDU.
    fn channel_ctx(&self) -> ChannelCtx {
        ChannelCtx {
            user_channel_id: self.channels.user_channel_id,
            desktop: self.activated.desktop,
            event_backlog: self.event_backlog,
        }
    }

    /// Queue everything a channel handler produced from a command.
    ///
    /// Only the frames: a command cannot produce an event, because nothing on
    /// the outbound side of a channel has news for the shell.
    async fn flush_channel(&mut self, out: Outbox) -> Result<()> {
        debug_assert!(out.events.is_empty(), "an outbound channel call emitted");
        for bytes in out.frames {
            self.send(Outbound::Frame(bytes)).await?;
        }
        Ok(())
    }

    /// Queue a batch of fast path input events, chunked so one PDU never
    /// carries more than the count field can hold (MS-RDPBCGR 2.2.8.1.2).
    async fn send_input(
        &mut self,
        events: Vec<rdp_pdu::input::fastpath::FastPathInputEvent>,
    ) -> Result<()> {
        if events.is_empty() {
            return Ok(());
        }
        for chunk in events.chunks(input::MAX_EVENTS) {
            let bytes = input::encode(chunk)?;
            self.send(Outbound::Frame(bytes)).await?;
        }
        Ok(())
    }

    /// A Refresh Rect PDU over the whole desktop (MS-RDPBCGR 2.2.11.2).
    ///
    /// The RFB path's `Refresh` is a non incremental framebuffer update
    /// request, and this is the same idea: ask the server to resend everything
    /// it thinks is already on screen.
    fn encode_refresh(&self) -> Result<Bytes> {
        use rdp_pdu::rdp::control::Rectangle16;
        let (w, h) = self.activated.desktop;
        // `TS_RECTANGLE16` is inclusive on the right and bottom edges, like
        // `TS_BITMAP_DATA` and unlike a surface command (MS-RDPBCGR
        // 2.2.11.2.1).
        self.encode_refresh_area(Rectangle16 {
            left: 0,
            top: 0,
            right: w.saturating_sub(1),
            bottom: h.saturating_sub(1),
        })
    }

    /// One Refresh Rect PDU over `area` alone (MS-RDPBCGR 2.2.11.2).
    ///
    /// Split out of [`Self::encode_refresh`] because the liveness probe asks
    /// for ONE PIXEL with it (see [`Self::probe_tick`]) and the manual
    /// Refresh asks for the whole desktop; the addressing is one function
    /// either way, so a Refresh Rect and a Client Info PDU still cannot
    /// disagree about it (`crate::connection::activate::send_data_request`).
    fn encode_refresh_area(&self, area: rdp_pdu::rdp::control::Rectangle16) -> Result<Bytes> {
        use rdp_pdu::io::{Encode, Writer};
        use rdp_pdu::rdp::control::RefreshRectPdu;

        let pdu = SharePdu::data(
            self.channels.user_channel_id,
            self.activated.share_id,
            ShareDataPdu::RefreshRect(RefreshRectPdu { areas: vec![area] }),
        );
        let mut body = Vec::with_capacity(pdu.size());
        pdu.encode_checked(&mut Writer::new(&mut body))?;
        activate::send_data_request(
            self.channels.user_channel_id,
            self.channels.io_channel_id,
            &body,
        )
    }

    /// The application level liveness probe, once per stats tick.
    ///
    /// RDP gives a client no heartbeat to ask with: the Heartbeat PDU
    /// (MS-RDPBCGR 2.2.16.1) is server-to-client only, and this build decodes
    /// and ignores it (`crate::connection::activate`). The protocol-native
    /// question a client CAN ask is the Refresh Rect PDU (MS-RDPBCGR
    /// 2.2.11.2), whose answer the specification does not leave to the
    /// server's discretion: "Once this PDU has been processed, the server MUST
    /// send updated graphics data for the region specified by the PDU"
    /// (MS-RDPBCGR 3.3.5.11.1). That is the same bargain the RFB loop's probe
    /// relies on — an unanswered `FramebufferUpdateRequest` closes nothing
    /// there because RFB requires an answer to every one
    /// (`crates/vnc-core/src/session/run_loop.rs:2761`) — so the same shape
    /// applies here: ask about one pixel when the stream goes quiet, read any
    /// later bytes as the answer, and call a peer that stays silent past
    /// `remote_core::pump::PROBE_TIMEOUT` wedged rather than waiting for a keepalive that a
    /// wedged loop with a live socket never triggers.
    ///
    /// One pixel rather than the desktop the manual Refresh asks for, so the
    /// redraw a conforming server sends back is one pixel too. Only sent when
    /// the server advertised `refreshRectSupport`
    /// (`Activated::server_refresh_rect_support`).
    async fn probe_tick(&mut self, evidence: u64, frame_bytes: u64) -> Result<()> {
        use rdp_pdu::rdp::control::Rectangle16;

        /// The region a probe names: one pixel, in the inclusive coordinates
        /// `TS_RECTANGLE16` uses (MS-RDPBCGR 2.2.11.2.1).
        const AREA: Rectangle16 = Rectangle16 {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };

        if let (Some(sent_at), Some(baseline)) = (self.liveness.answer_clock(), self.probe_baseline)
        {
            if evidence > baseline {
                // Only a FRAME answers the probe, the way the RFB loop reads
                // the next update header. A heartbeat or any other control PDU
                // on the same socket is not proof the graphics loop is alive.
                let answered = frame_bytes.saturating_sub(self.probe_baseline_bytes);
                self.probe_baseline = None;
                self.probe_baseline_bytes = 0;
                let already_disabled = self.liveness.disabled();
                self.liveness.answered(answered > PROBE_ANSWER_MAX_BYTES);
                if !already_disabled && self.liveness.disabled() {
                    tracing::debug!(
                        "the server repaints far more than a one pixel refresh asked for; \
                         the liveness probe is off for this session"
                    );
                }
                return Ok(());
            }
            if self.liveness.is_dead(Instant::now()) {
                // A wedged peer: the socket keeps ACKing (the framer would
                // report an error if it did not) but nothing above it ever
                // answers. Transient, so the supervisor dials the machine
                // again rather than parking the window on a frozen picture.
                return Err(RdpError::Timeout {
                    stage: ConnectStage::Connected,
                });
            }
            if sent_at.elapsed() > PROBE_STALE {
                // One unanswered probe may simply have lost its answer: ask
                // again, without moving the dead-peer anchor.
                let bytes = self.encode_refresh_area(AREA)?;
                self.send(Outbound::Frame(bytes)).await?;
                self.liveness.note_resent(Instant::now());
                self.probe_baseline = Some(evidence);
                self.probe_baseline_bytes = frame_bytes;
            }
            return Ok(());
        }
        // No probe outstanding. A whole tick with no byte at all is the
        // quiet streak that makes one worth asking; a stream carrying
        // anything is a server that is demonstrably answering for itself.
        if !self.liveness.disabled()
            && self.activated.server_refresh_rect_support
            && evidence == self.last_evidence
        {
            let bytes = self.encode_refresh_area(AREA)?;
            self.send(Outbound::Frame(bytes)).await?;
            let now = Instant::now();
            self.liveness.note_sent(now);
            self.probe_baseline = Some(evidence);
            self.probe_baseline_bytes = frame_bytes;
        }
        Ok(())
    }

    /// Count a frame on its way to the renderer.
    ///
    /// Every graphics path ends up emitting its `FramebufferUpdate` through
    /// the two loops in `act`, so counting here catches the legacy bitmap
    /// updates, the surface bits and the graphics pipeline alike, and cannot
    /// miss one the way a counter next to any single decoder would.
    fn count_frame(&mut self, event: &SessionEvent) {
        if let SessionEvent::FramebufferUpdate { rects, .. } = event {
            self.frames_since_tick += 1;
            self.rects_decoded += rects.len() as u64;
            self.graphics_evidence += 1;
            self.graphics_bytes += rects
                .iter()
                .map(|r| match &r.payload {
                    remote_core::RectPayload::Rgba(b) => b.len() as u64,
                    remote_core::RectPayload::Jpeg(b) => b.len() as u64,
                    remote_core::RectPayload::H264 { data, .. } => data.len() as u64,
                    remote_core::RectPayload::CopyRect { .. } => 0,
                })
                .sum::<u64>();
        }
    }

    /// Emit one [`remote_core::SessionStats`], and flush anything the second
    /// timer this loop deliberately does not have would have flushed.
    async fn tick(&mut self, events: &mpsc::Sender<SessionEvent>) -> Result<()> {
        use std::sync::atomic::Ordering;

        // The trailing edge of a resize burst (MS-RDPEDISP, PRDRDP/05 §5.4).
        // This is why the display control debounce needs no `select!` arm of
        // its own.
        let ctx = self.channel_ctx();
        let mut out = Outbox::new();
        self.vc.flush_pending_resize(ctx, &mut out)?;
        self.flush_channel(out).await?;

        // Dead-peer detection, before the stats this tick also reports: a
        // verdict that waits behind a readout is a verdict with a lie in it.
        let received = self.received.load(Ordering::Relaxed);
        let evidence = self.graphics_evidence;
        let bytes = self.graphics_bytes;
        self.probe_tick(evidence, bytes).await?;

        let sent = self.sent.load(Ordering::Relaxed);
        let rates =
            self.stats_window
                .sample(Instant::now(), received, sent, self.frames_since_tick);
        let stats = remote_core::SessionStats {
            bytes_received: received,
            bytes_sent: sent,
            throughput_bps: rates.received_bps,
            throughput_up_bps: rates.sent_bps,
            fps: rates.fps,
            rects_decoded: self.rects_decoded,
            ..Default::default()
        };
        self.last_evidence = evidence;
        self.frames_since_tick = 0;
        remote_core::emit(events, SessionEvent::Stats(stats)).await?;
        Ok(())
    }

    /// Queue the ordered teardown and let the writer task carry it out.
    ///
    /// Queued rather than written: the writer task drains what is already in
    /// the channel, then the ultimatum, then closes the TLS layer, which is
    /// what keeps the teardown ordered when this task is going away
    /// (PRDRDP/06 §6.4). Every step is best effort, because a teardown on a
    /// socket that is already gone is not an error worth reporting.
    async fn teardown(&mut self) {
        if tokio::time::timeout(Duration::from_secs(1), self.queue_teardown())
            .await
            .is_err()
        {
            tracing::debug!("rdp teardown queue timed out");
        }
    }

    async fn queue_teardown(&mut self) {
        // Release held keys and buttons before the ultimatum even when the
        // session was cancelled by closing its window or dropping its handle.
        let release = self.input.release_all();
        if let Err(error) = self.send_input(release).await {
            tracing::debug!(%error, "could not release held input during teardown");
        }

        // MS-RDPBCGR 2.2.2.3. `rn-user-requested` is what a client sends when
        // it hangs up (T.125 §7).
        match self.encode_disconnect_ultimatum() {
            Ok(bytes) => {
                let _ = self.send(Outbound::Frame(bytes)).await;
            }
            Err(e) => tracing::debug!(error = %e, "could not encode the disconnect ultimatum"),
        }
        let _ = self.send(Outbound::Shutdown).await;
    }

    /// The MCS Disconnect Provider Ultimatum a client sends when it hangs up
    /// (MS-RDPBCGR 2.2.2.3, T.125 §7).
    fn encode_disconnect_ultimatum(&self) -> Result<Bytes> {
        use rdp_pdu::io::{Encode, Writer};
        let pdu = DomainMcsPdu::DisconnectProviderUltimatum {
            reason: rdp_pdu::mcs::disconnect_reason::USER_REQUESTED,
        };
        let mut out = Vec::with_capacity(pdu.size() + 7);
        x224::write_data_tpdu_with(&mut Writer::new(&mut out), pdu.size(), |w| pdu.encode(w))?;
        Ok(Bytes::from(out))
    }
}

/// Events the shell has not taken off the channel yet.
///
/// `max_capacity` is the channel's size and `capacity` is how many slots are
/// free, so the difference is what is queued. tokio makes both cheap: they
/// are a load off the semaphore, not a lock (PRDRDP/04 §3.6).
///
/// This is the client's display backlog as well as anything can measure it,
/// and it is what the EGFX frame acknowledgement reports as `queueDepth`
/// (MS-RDPEGFX 2.2.2.13).
fn backlog(events: &mpsc::Sender<SessionEvent>) -> u32 {
    let queued = events.max_capacity().saturating_sub(events.capacity());
    u32::try_from(queued).unwrap_or(u32::MAX)
}

/// Turn the rectangles collected so far into one `FramebufferUpdate`.
///
/// The renderer presents once per event, so several bitmap records read out of
/// one fast path PDU become one event rather than one each (PRDRDP/04 §10.4).
fn flush(rects: &mut Vec<DecodedRect>, events: &mut Vec<SessionEvent>) {
    if rects.is_empty() {
        return;
    }
    events.push(crate::session::graphics::framebuffer_update(
        std::mem::take(rects),
    ));
}

/// One graphics update into rectangles, or into the palette.
fn route_graphics(
    graphics: &mut Graphics,
    update: &GraphicsUpdate<'_>,
    rects: &mut Vec<DecodedRect>,
) -> Result<()> {
    match update {
        GraphicsUpdate::Bitmap(bitmap) => {
            let _damage = graphics.bitmap_update(bitmap, rects)?;
            Ok(())
        }
        GraphicsUpdate::Palette(palette) => {
            graphics.set_palette(palette);
            Ok(())
        }
        // A server sends one after a Deactivate All cycle and it means
        // nothing to a client that keeps no drawing state.
        GraphicsUpdate::Synchronize => Ok(()),
        // PRDRDP/04 §8.4: a server that sends drawing orders after being told
        // `orderSupport` is all zero is broken, and painting nothing while the
        // user watches a frozen screen is worse than saying so.
        GraphicsUpdate::Orders(_) => Err(RdpError::Protocol(
            "the server sent GDI drawing orders, which this client told it were not supported \
             (MS-RDPBCGR 2.2.7.1.3, PRDRDP/04 §8.4)"
                .to_owned(),
        )),
    }
}

/// The Terminal Services session id a Save Session Info PDU reported, or zero.
fn session_id(info: &rdp_pdu::rdp::SaveSessionInfoPdu) -> u32 {
    use rdp_pdu::rdp::SaveSessionInfoPdu as S;
    match info {
        S::Logon(info) => info.session_id,
        S::LogonLong(info) => info.session_id,
        _ => 0,
    }
}

#[cfg(test)]
mod tests;
