use serde_json::Value;
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{AppHandle, Emitter};
use tokio::sync::oneshot;

/// The presentation belongs to a session but can change webviews.
pub(crate) struct SessionView {
    pub(crate) label: String,
    pub(crate) frame_channel_dead: bool,
    pub(crate) boundary_frames: crate::framing::BoundaryFrames,
    pub(crate) channel: Channel<InvokeResponseBody>,
    pub(crate) handoff: Option<oneshot::Sender<()>>,
    terminal_handoff: Option<TerminalHandoff>,
    // Only replay persistent presentation state. Clipboard text, prompts and
    // notifications are deliberately not replayed into a newly mounted viewer.
    snapshot: [Option<Value>; SNAPSHOT_TYPES.len()],
    cursor: Option<remote_core::events::CursorShape>,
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
            boundary_frames: Default::default(),
            handoff: None,
            terminal_handoff: None,
            snapshot: Default::default(),
            cursor: None,
        }
    }

    fn mark_picture(channel: &Channel<InvokeResponseBody>, payload: &Value) -> tauri::Result<()> {
        if let Some(epoch) = payload["pictureEpoch"].as_u64() {
            let mut marker = vec![6];
            marker.extend_from_slice(&(epoch as u32).to_le_bytes());
            channel.send(InvokeResponseBody::Raw(marker))?;
        }
        Ok(())
    }

    pub(crate) fn emit(&mut self, app: &AppHandle, payload: Value) {
        if payload.get("pictureEpoch").is_some() {
            self.boundary_frames.reset();
            if Self::mark_picture(&self.channel, &payload).is_err() {
                self.frame_channel_dead = true;
            }
        }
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
            self.boundary_frames.reset();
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

    pub(crate) fn send_cursor(
        &mut self,
        shape: remote_core::events::CursorShape,
    ) -> tauri::Result<()> {
        let bytes = crate::framing::encode_cursor(&shape);
        self.cursor = Some(shape);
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
        self.label = label;
        self.boundary_frames.reset();
        self.channel = channel;
        self.frame_channel_dead = false;
        for payload in self.snapshot.iter().flatten() {
            if Self::mark_picture(&self.channel, payload).is_err() {
                self.frame_channel_dead = true;
            }
            let _ = app.emit_to(&self.label, "session://event", payload);
        }
        if let Some(cursor) = &self.cursor {
            let bytes = crate::framing::encode_cursor(cursor);
            let _ = self.channel.send(InvokeResponseBody::Raw(bytes));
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
