use serde_json::Value;
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{AppHandle, Emitter};
use tokio::sync::oneshot;

/// The presentation belongs to a session but can change webviews.
pub(crate) struct SessionView {
    pub(crate) label: String,
    pub(crate) frame_channel_dead: bool,
    pub(crate) channel: Channel<InvokeResponseBody>,
    pub(crate) handoff: Option<oneshot::Sender<()>>,
    terminal_handoff: Option<TerminalHandoff>,
    // Only replay persistent presentation state. Clipboard text, prompts and
    // notifications are deliberately not replayed into a newly mounted viewer.
    snapshot: [Option<Value>; SNAPSHOT_TYPES.len()],
    cursor: Option<Vec<u8>>,
    boundary_pending: Option<(
        Vec<remote_core::DecodedRect>,
        remote_core::Rect,
        Option<u64>,
    )>,
    boundary_in_flight: Option<u32>,
    boundary_serial: u32,
    boundary_reference: Option<remote_core::DecodedRect>,
    boundary_submitted: Option<remote_core::DecodedRect>,
}

const TERMINAL_CHECKPOINT_LIMIT: usize = 2 * 1024 * 1024;

struct TerminalHandoff {
    id: String,
    ready: Option<oneshot::Sender<()>>,
    snapshot: Option<Vec<u8>>,
    pending_output: Vec<u8>,
    overflowed: bool,
}

const SNAPSHOT_TYPES: [&str; 8] = [
    "state-changed",
    "desktop-resize",
    "desktop-name",
    "screen-layout",
    "boundary-control",
    "cursor-position",
    "audio-format",
    "stats",
];

impl SessionView {
    pub(crate) fn new(label: String, channel: Channel<InvokeResponseBody>) -> Self {
        Self {
            label,
            channel,
            frame_channel_dead: false,
            handoff: None,
            terminal_handoff: None,
            snapshot: Default::default(),
            cursor: None,
            boundary_pending: None,
            boundary_in_flight: None,
            boundary_serial: uuid::Uuid::new_v4().as_u128() as u32,
            boundary_reference: None,
            boundary_submitted: None,
        }
    }

    pub(crate) fn submit_boundary(
        &mut self,
        rects: Vec<remote_core::DecodedRect>,
        damage: remote_core::Rect,
        captured_ms: Option<u64>,
    ) -> tauri::Result<()> {
        if self.frame_channel_dead {
            return Ok(());
        }
        // Every Boundary update is a complete reconstructed screen.
        // Keep only the newest while one screen is crossing the webview channel.
        self.boundary_pending = Some((rects, damage, captured_ms));
        self.flush_boundary()
    }

    fn flush_boundary(&mut self) -> tauri::Result<()> {
        if self.boundary_in_flight.is_some() {
            return Ok(());
        }
        let Some((mut rects, mut damage, captured_ms)) = self.boundary_pending.take() else {
            return Ok(());
        };
        let submitted = match rects.as_slice() {
            [rect]
                if rect.rect.x == 0
                    && rect.rect.y == 0
                    && matches!(rect.payload, remote_core::RectPayload::Rgba(_)) =>
            {
                Some(rect.clone())
            }
            _ => None,
        };
        let mut is_patch = false;
        let patch = self
            .boundary_reference
            .as_ref()
            .zip(submitted.as_ref())
            .and_then(|(previous, current)| {
                if previous.rect != current.rect {
                    return None;
                }
                match (&previous.payload, &current.payload) {
                    (remote_core::RectPayload::Rgba(old), remote_core::RectPayload::Rgba(new)) => {
                        boundary_session::changed_region(
                            u32::from(current.rect.width),
                            u32::from(current.rect.height),
                            old,
                            new,
                        )
                    }
                    _ => None,
                }
            });
        if let Some((x, y, frame)) = patch {
            damage =
                remote_core::Rect::new(x as u16, y as u16, frame.width as u16, frame.height as u16);
            rects = vec![remote_core::DecodedRect {
                rect: damage,
                payload: remote_core::RectPayload::Rgba(frame.rgba.into()),
            }];
            is_patch = true;
        }
        // Flat desktop images cross IPC as lossless PNG instead of multi-megabyte RGBA.
        // Sampling avoids paying PNG compression for video and photographic frames.
        let png = match rects.as_slice() {
            [remote_core::DecodedRect {
                rect,
                payload: remote_core::RectPayload::Rgba(bytes),
            }] if is_patch || bytes.len() >= 128 * 1024 => {
                let pixels = bytes.as_chunks::<4>().0;
                let flat = (is_patch && bytes.len() <= 64 * 1024)
                    || pixels
                        .windows(2)
                        .step_by((pixels.len() / 256).max(1))
                        .filter(|pair| pair[0] == pair[1])
                        .count()
                        >= 215;
                if flat {
                    boundary_session::Frame {
                        width: u32::from(rect.width),
                        height: u32::from(rect.height),
                        rgba: bytes.to_vec(),
                        captured_ms: None,
                    }
                    .encode()
                    .ok()
                    .filter(|encoded| encoded.len() <= 512 * 1024)
                } else {
                    None
                }
            }
            _ => None,
        };
        let png = png.map(|bytes| {
            let rect = rects[0].rect;
            rects.clear();
            (rect, bytes)
        });
        self.boundary_serial = self.boundary_serial.wrapping_add(1);
        let token = self.boundary_serial;
        let mut metadata = Some((token, captured_ms));
        let mut send = |mut bytes: Vec<u8>| {
            if let Some((token, time)) = metadata.take() {
                bytes[1] |= 2;
                if let Some(time) = time {
                    bytes[1] |= 1;
                    bytes.extend_from_slice(&time.to_le_bytes());
                }
                bytes.extend_from_slice(&token.to_le_bytes());
            }
            self.channel.send(InvokeResponseBody::Raw(bytes))
        };
        let result = if let Some((rect, bytes)) = png {
            crate::framing::send_png_frame(&rect, &damage, &bytes, &mut send)
        } else {
            crate::framing::send_frame(rects, &damage, &mut send)
        };
        match result {
            Ok(_) => {
                self.boundary_submitted = submitted;
                self.boundary_in_flight = Some(token);
                Ok(())
            }
            Err(error) => {
                self.frame_channel_dead = true;
                Err(error)
            }
        }
    }

    pub(crate) fn boundary_presented(&mut self, token: u32) -> tauri::Result<()> {
        if self.boundary_in_flight != Some(token) {
            return Ok(());
        }
        self.boundary_in_flight = None;
        self.boundary_reference = self.boundary_submitted.take();
        self.flush_boundary()
    }

    fn reset_boundary(&mut self) {
        self.boundary_pending = None;
        self.boundary_in_flight = None;
        self.boundary_reference = None;
        self.boundary_submitted = None;
    }

    pub(crate) fn emit(&mut self, app: &AppHandle, payload: Value) {
        if self.remember(&payload) {
            self.cursor = None;
            self.terminal_handoff = None;
        }
        let _ = app.emit_to(&self.label, "session://event", payload);
    }

    fn remember(&mut self, payload: &Value) -> bool {
        let kind = payload["type"].as_str();
        let connection_reset = kind == Some("state-changed")
            && matches!(
                payload["state"]["state"].as_str(),
                Some("connecting" | "reconnecting" | "disconnected")
            );
        if connection_reset || kind == Some("desktop-resize") {
            self.reset_boundary();
        }
        if connection_reset {
            self.snapshot.fill(None);
        }
        if let Some(index) = SNAPSHOT_TYPES
            .iter()
            .position(|candidate| Some(*candidate) == kind)
        {
            self.snapshot[index] = Some(payload.clone());
        }
        connection_reset
    }

    pub(crate) fn send_cursor(&mut self, bytes: Vec<u8>) -> tauri::Result<()> {
        self.cursor = Some(bytes.clone());
        self.channel.send(InvokeResponseBody::Raw(bytes))
    }

    pub(crate) fn begin_terminal_checkpoint(&mut self) -> tauri::Result<oneshot::Receiver<()>> {
        let id = uuid::Uuid::new_v4().to_string();
        let (signal, ready) = oneshot::channel();
        self.channel
            .send(InvokeResponseBody::Raw(crate::framing::encode_pty(
                crate::framing::PTY_STREAM_CHECKPOINT,
                id.as_bytes(),
            )))?;
        self.terminal_handoff = Some(TerminalHandoff {
            id,
            ready: Some(signal),
            snapshot: None,
            pending_output: Vec::new(),
            overflowed: false,
        });
        Ok(ready)
    }

    pub(crate) fn checkpoint_terminal(
        &mut self,
        id: &str,
        cols: u16,
        rows: u16,
        content: String,
    ) -> Result<(), String> {
        let transfer = self
            .terminal_handoff
            .as_mut()
            .filter(|transfer| transfer.id == id)
            .ok_or("terminal checkpoint expired")?;
        let signal = transfer
            .ready
            .take()
            .ok_or("terminal checkpoint already received")?;
        if cols == 0
            || cols > 1000
            || rows == 0
            || rows > 1000
            || content.len() > TERMINAL_CHECKPOINT_LIMIT
        {
            return Err("terminal checkpoint exceeds its bounds".into());
        }
        let mut payload = Vec::with_capacity(4 + content.len());
        payload.extend_from_slice(&cols.to_le_bytes());
        payload.extend_from_slice(&rows.to_le_bytes());
        payload.extend_from_slice(content.as_bytes());
        transfer.snapshot = Some(payload);
        let _ = signal.send(());
        Ok(())
    }

    pub(crate) fn send_pty(&mut self, stream: u8, bytes: &[u8]) -> tauri::Result<()> {
        if let Some(transfer) = &mut self.terminal_handoff {
            if bytes.len() > TERMINAL_CHECKPOINT_LIMIT - transfer.pending_output.len() {
                transfer.overflowed = true;
            } else if !transfer.overflowed {
                transfer.pending_output.extend_from_slice(bytes);
            }
        }
        self.channel
            .send(InvokeResponseBody::Raw(crate::framing::encode_pty(
                stream, bytes,
            )))
    }

    pub(crate) fn restore_terminal(
        &mut self,
        target: &Channel<InvokeResponseBody>,
    ) -> Result<(), String> {
        let transfer = self
            .terminal_handoff
            .take()
            .filter(|transfer| !transfer.overflowed)
            .ok_or("terminal output exceeded the handoff buffer")?;
        let mut payload = transfer
            .snapshot
            .ok_or("terminal checkpoint was not received")?;
        payload.extend_from_slice(&transfer.pending_output);
        target
            .send(InvokeResponseBody::Raw(crate::framing::encode_pty(
                crate::framing::PTY_STREAM_RESTORE,
                &payload,
            )))
            .map_err(|error| error.to_string())
    }

    pub(crate) fn cancel_handoff(&mut self) {
        self.terminal_handoff = None;
        self.handoff = None;
    }

    pub(crate) fn adopt(
        &mut self,
        app: &AppHandle,
        label: String,
        channel: Channel<InvokeResponseBody>,
    ) {
        self.reset_boundary();
        self.label = label;
        self.channel = channel;
        self.frame_channel_dead = false;
        for payload in self.snapshot.iter().flatten() {
            let _ = app.emit_to(&self.label, "session://event", payload);
        }
        if let Some(cursor) = &self.cursor {
            let _ = self.channel.send(InvokeResponseBody::Raw(cursor.clone()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::SessionView;
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    use tauri::ipc::{Channel, InvokeResponseBody};

    #[test]
    fn detailed_changed_regions_use_rgba_without_forced_png() {
        use remote_core::{DecodedRect, Rect, RectPayload};
        let packets = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
        let received = packets.clone();
        let mut view = SessionView::new(
            "main".into(),
            Channel::new(move |body| {
                if let InvokeResponseBody::Raw(packet) = body {
                    received.lock().unwrap().push(packet);
                }
                Ok(())
            }),
        );
        let rect = Rect::new(0, 0, 640, 480);
        let mut pixels = vec![255u8; 640 * 480 * 4];
        view.submit_boundary(
            vec![DecodedRect {
                rect,
                payload: RectPayload::Rgba(pixels.clone().into()),
            }],
            rect,
            None,
        )
        .unwrap();
        view.boundary_presented(view.boundary_in_flight.unwrap())
            .unwrap();
        for y in 10..138 {
            for x in 10..266 {
                let offset = (y * 640 + x) * 4;
                pixels[offset..offset + 4].copy_from_slice(&[
                    (x % 251) as u8,
                    (y % 251) as u8,
                    ((x + y) % 251) as u8,
                    255,
                ]);
            }
        }
        let first = packets.lock().unwrap().len();
        view.submit_boundary(
            vec![DecodedRect {
                rect,
                payload: RectPayload::Rgba(pixels.into()),
            }],
            rect,
            None,
        )
        .unwrap();
        let packets = packets.lock().unwrap();
        let header = &packets[first];
        assert_eq!(header[20], crate::framing::FMT_RGBA);
        assert_eq!(u16::from_le_bytes(header[16..18].try_into().unwrap()), 256);
        assert_eq!(u16::from_le_bytes(header[18..20].try_into().unwrap()), 128);
    }

    #[test]
    fn skipped_updates_are_compared_against_the_last_drawn_screen() {
        use remote_core::{DecodedRect, Rect, RectPayload};
        let packets = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
        let received = packets.clone();
        let mut view = SessionView::new(
            "main".into(),
            Channel::new(move |body| {
                if let InvokeResponseBody::Raw(packet) = body {
                    received.lock().unwrap().push(packet);
                }
                Ok(())
            }),
        );
        let rect = Rect::new(0, 0, 64, 64);
        let frame = |position: usize, color: u8| {
            let mut rgba = vec![255u8; 64 * 64 * 4];
            let start = (position * 64 + position) * 4;
            rgba[start..start + 4].copy_from_slice(&[color, 0, 0, 255]);
            DecodedRect {
                rect,
                payload: RectPayload::Rgba(rgba.into()),
            }
        };
        let base = frame(0, 255);
        view.submit_boundary(vec![base], rect, None).unwrap();
        view.boundary_presented(view.boundary_in_flight.unwrap())
            .unwrap();
        let first = frame(10, 10);
        let mut screen = match &first.payload {
            RectPayload::Rgba(data) => data.to_vec(),
            _ => unreachable!(),
        };
        view.submit_boundary(vec![first], rect, None).unwrap();
        let token = view.boundary_in_flight.unwrap();
        view.submit_boundary(vec![frame(20, 20)], rect, None)
            .unwrap();
        let last = frame(30, 30);
        view.submit_boundary(vec![last.clone()], rect, None)
            .unwrap();
        view.boundary_presented(token).unwrap();
        let packet = packets.lock().unwrap().last().unwrap().clone();
        let x = u16::from_le_bytes(packet[12..14].try_into().unwrap()) as usize;
        let y = u16::from_le_bytes(packet[14..16].try_into().unwrap()) as usize;
        let len = u32::from_le_bytes(packet[22..26].try_into().unwrap()) as usize;
        assert_eq!((x, y), (10, 10));
        let patch = boundary_session::Frame::decode(&packet[26..26 + len]).unwrap();
        for (row, data) in patch
            .rgba
            .chunks_exact(patch.width as usize * 4)
            .enumerate()
        {
            let start = ((y + row) * 64 + x) * 4;
            screen[start..start + data.len()].copy_from_slice(data);
        }
        let RectPayload::Rgba(expected) = last.payload else {
            unreachable!()
        };
        assert_eq!(screen.as_slice(), expected.as_ref());
        view.remember(&json!({"type":"desktop-resize","width":64,"height":64}));
        view.submit_boundary(vec![frame(40, 40)], rect, None)
            .unwrap();
        assert_eq!(view.boundary_submitted.as_ref().unwrap().rect, rect);
        let packet = packets.lock().unwrap().last().unwrap().clone();
        assert_eq!(u16::from_le_bytes(packet[16..18].try_into().unwrap()), 64);
    }

    #[test]
    fn flat_screen_crosses_ipc_losslessly_in_a_small_packet() {
        use remote_core::{DecodedRect, Rect, RectPayload};
        let packets = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
        let received = packets.clone();
        let mut view = SessionView::new(
            "main".into(),
            Channel::new(move |body| {
                if let InvokeResponseBody::Raw(packet) = body {
                    received.lock().unwrap().push(packet);
                }
                Ok(())
            }),
        );
        let rect = Rect::new(0, 0, 1280, 720);
        let rgba = vec![255u8; 1280 * 720 * 4];
        view.submit_boundary(
            vec![DecodedRect {
                rect,
                payload: RectPayload::Rgba(rgba.clone().into()),
            }],
            rect,
            Some(123),
        )
        .unwrap();
        let packets = packets.lock().unwrap();
        assert_eq!(packets.len(), 1);
        let packet = &packets[0];
        assert_eq!(packet[20], crate::framing::FMT_PNG);
        assert!(packet.len() < rgba.len() / 10);
        let len = u32::from_le_bytes(packet[22..26].try_into().unwrap()) as usize;
        assert_eq!(
            boundary_session::Frame::decode(&packet[26..26 + len])
                .unwrap()
                .rgba,
            rgba
        );
        assert_eq!(
            u64::from_le_bytes(packet[26 + len..34 + len].try_into().unwrap()),
            123
        );
    }

    #[test]
    fn slow_viewer_keeps_only_the_latest_complete_screen() {
        use remote_core::{DecodedRect, Rect, RectPayload};
        let packets = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
        let received = packets.clone();
        let mut view = SessionView::new(
            "main".into(),
            Channel::new(move |body| {
                if let InvokeResponseBody::Raw(packet) = body {
                    received.lock().unwrap().push(packet);
                }
                Ok(())
            }),
        );
        let rect = Rect::new(0, 0, 1, 1);
        for color in 0..100u8 {
            view.submit_boundary(
                vec![DecodedRect {
                    rect,
                    payload: RectPayload::Rgba(vec![color, 0, 0, 255].into()),
                }],
                rect,
                Some(color.into()),
            )
            .unwrap();
        }
        assert_eq!(packets.lock().unwrap().len(), 1);
        let first = view.boundary_in_flight.unwrap();
        view.boundary_presented(first.wrapping_add(1)).unwrap();
        assert_eq!(packets.lock().unwrap().len(), 1);
        view.boundary_presented(first).unwrap();
        assert_eq!(packets.lock().unwrap().len(), 2);
        assert_eq!(packets.lock().unwrap()[1][26], 99);
        view.boundary_presented(first).unwrap();
        assert!(view.boundary_in_flight.is_some());
        view.remember(&json!({"type":"desktop-resize","width":2,"height":2}));
        assert!(view.boundary_in_flight.is_none());
        assert!(view.boundary_pending.is_none());
    }

    #[test]
    fn handoff_remembers_current_presentation_without_replaying_transient_data() {
        let mut view = SessionView::new("main".into(), Channel::new(|_| Ok(())));
        let connected = json!({"type":"state-changed","state":{"state":"connected"}});
        let old = json!({"type":"boundary-control","control":true});
        let current = json!({"type":"boundary-control","control":false});
        for event in [
            &connected,
            &old,
            &current,
            &json!({"type":"clipboard-text","text":"old"}),
        ] {
            view.remember(event);
        }
        assert_eq!(
            view.snapshot.iter().flatten().collect::<Vec<_>>(),
            vec![&connected, &current],
        );
        let reconnecting = json!({"type":"state-changed","state":{"state":"reconnecting"}});
        assert!(view.remember(&reconnecting));
        assert_eq!(
            view.snapshot.iter().flatten().collect::<Vec<_>>(),
            vec![&reconnecting],
        );
    }

    #[test]
    fn terminal_restore_orders_the_checkpoint_ahead_of_pending_output() {
        let mut view = SessionView::new("main".into(), Channel::new(|_| Ok(())));
        let mut checkpoint = view.begin_terminal_checkpoint().unwrap();
        let id = view.terminal_handoff.as_ref().unwrap().id.clone();
        view.send_pty(0, b" during").unwrap();
        assert!(view
            .checkpoint_terminal("stale", 80, 24, "wrong".into())
            .is_err());
        view.checkpoint_terminal(&id, 80, 24, "before".into())
            .unwrap();
        checkpoint.try_recv().unwrap();
        view.send_pty(0, b" after").unwrap();

        let bytes = Arc::new(Mutex::new(Vec::new()));
        let received = bytes.clone();
        let target = Channel::new(move |body| {
            if let InvokeResponseBody::Raw(packet) = body {
                *received.lock().unwrap() = packet;
            }
            Ok(())
        });
        view.restore_terminal(&target).unwrap();
        let bytes = bytes.lock().unwrap();
        assert_eq!(bytes[0..2], [3, 3]);
        assert_eq!(&bytes[8..12], &[80, 0, 24, 0]);
        assert_eq!(&bytes[12..], b"before during after");
    }

    #[test]
    fn overflowing_the_terminal_handoff_aborts_the_restore() {
        let mut view = SessionView::new("main".into(), Channel::new(|_| Ok(())));
        let _checkpoint = view.begin_terminal_checkpoint().unwrap();
        let id = view.terminal_handoff.as_ref().unwrap().id.clone();
        view.checkpoint_terminal(&id, 80, 24, "before".into())
            .unwrap();
        view.send_pty(0, &vec![b'x'; super::TERMINAL_CHECKPOINT_LIMIT + 1])
            .unwrap();
        assert!(view.restore_terminal(&Channel::new(|_| Ok(()))).is_err());
    }
}
