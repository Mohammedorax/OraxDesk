use anyhow::{Result, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use iroh::{
    EndpointAddr,
    endpoint::{RecvStream, SendStream},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::time::{SystemTime, UNIX_EPOCH};

pub const ALPN: &[u8] = b"boundary/support-experimental/1";
pub const MAX_FRAME: usize = 16 * 1024 * 1024;
pub const MAX_CONTROL: usize = 8192;
pub const MAX_SIDE: u32 = 4096;
pub const MAX_PIXELS: u64 = 4096 * 2160;
pub const INVITE_SECONDS: u64 = 600;

#[derive(Clone, Serialize, Deserialize)]
pub struct Invitation {
    pub version: u8,
    pub address: EndpointAddr,
    pub secret: [u8; 32],
    pub expires: u64,
}
impl Invitation {
    pub fn encode(&self) -> Result<String> {
        Ok(format!(
            "boundary1:{}",
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(self)?)
        ))
    }
    pub fn decode(text: &str) -> Result<Self> {
        ensure!(text.len() <= MAX_CONTROL * 2, "Invitation is too large");
        let text = text.trim().strip_prefix("boundary1:").ok_or_else(|| {
            anyhow::anyhow!("Paste a Boundary invitation beginning with boundary1:")
        })?;
        let result: Self = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(text)?)?;
        ensure!(result.version == 1, "Unsupported invitation version");
        // The expiry is deliberately NOT checked against this computer's
        // clock. The host owns the invitation's lifetime and enforces it with
        // a monotonic deadline, so a helper whose clock is hours (or days)
        // ahead or behind can still use a live invitation. This is what makes
        // "Invalid invitation expiry" impossible to produce by clock skew.
        Ok(result)
    }
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Key {
    Enter,
    Tab,
    Escape,
    Backspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Shift,
    Control,
    Alt,
    Meta,
    Space,
    Letter(char),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Button {
    Left,
    Middle,
    Right,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Input {
    Move { x: f32, y: f32 },
    Button { button: Button, down: bool },
    Key { key: Key, down: bool },
    Text(String),
    Scroll { lines: i32 },
    Release,
}
impl Input {
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Move { x, y } => ensure!(
                x.is_finite()
                    && y.is_finite()
                    && (0.0..=1.0).contains(x)
                    && (0.0..=1.0).contains(y),
                "Invalid pointer coordinates"
            ),
            Self::Text(s) => ensure!(s.len() <= 1024, "Text is too long"),
            Self::Scroll { lines } => {
                ensure!((-20..=20).contains(lines), "Invalid scroll distance")
            }
            Self::Key {
                key: Key::Letter(c),
                ..
            } => ensure!(c.is_ascii_alphanumeric(), "Invalid shortcut key"),
            _ => {}
        }
        Ok(())
    }
}
/// Independent privileges, granted and revoked by the host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Grants {
    pub tools: bool,
    pub files: bool,
    pub clipboard: bool,
    pub audio: bool,
}
impl Grants {
    pub fn legacy(allowed: bool) -> Self {
        Self {
            tools: allowed,
            files: allowed,
            ..Self::default()
        }
    }

    pub(crate) fn legacy_allowed(self) -> bool {
        self.tools && self.files
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScreenQuality {
    Auto,
    High,
    Medium,
    Low,
    BlackAndWhite,
}

#[derive(Serialize, Deserialize)]
pub enum Message {
    Hello {
        version: u8,
        secret: [u8; 32],
        name: String,
        /// The helper can send commands and file requests (`crate::tools`).
        /// An older helper leaves it out, and is never offered them.
        #[serde(default)]
        tools: bool,
        /// The helper decodes JPEG screens, which are a tenth the size of
        /// PNG. An older helper leaves it out and is sent PNG.
        #[serde(default)]
        jpeg: bool,
        #[serde(default)]
        separate_grants: bool,
        #[serde(default)]
        pipeline_v1: bool,
        #[serde(default)]
        delta_v1: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        avc_v1: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        progressive_v1: Option<bool>,
    },
    Granted {
        control: bool,
        /// Present only for a helper that declared `tools`, and only from a
        /// host that serves them: whether they are allowed right now.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tools: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        grants: Option<Grants>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        screen_quality: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refresh_v1: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        upload_resume: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file_integrity: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pipeline_v1: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        delta_v1: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        avc_v1: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        progressive_v1: Option<bool>,
    },
    Denied,
    Pending,
    Control(bool),
    ScreenQuality(ScreenQuality),
    RequestFullPicture,
    /// The person changed whether commands and files are allowed. Sent only
    /// to a helper that declared `tools`, since an older one ends the session
    /// on a message it does not know.
    Tools(bool),
    Grants(Grants),
    Clipboard(String),
    Input(Input),
    Ping,
    ScreenAck {
        serial: u64,
        recover: bool,
    },
    /// A helper asking an unattended machine to let it in. The helper's
    /// identity is the key it connected with, which the encrypted handshake
    /// has already proved, so a paired helper sends no password at all.
    Knock {
        version: u8,
        name: String,
        password: Option<String>,
        #[serde(default)]
        tools: bool,
        /// The helper decodes JPEG screens, which are a tenth the size of
        /// PNG. An older helper leaves it out and is sent PNG.
        #[serde(default)]
        jpeg: bool,
        #[serde(default)]
        separate_grants: bool,
        #[serde(default)]
        pipeline_v1: bool,
        #[serde(default)]
        delta_v1: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        avc_v1: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        progressive_v1: Option<bool>,
    },
    /// Sent during an attended session when the person being helped chooses
    /// to let this helper connect any time. `machine` is the ID the helper
    /// connects to later, which is not the ID of this attended session.
    Paired {
        machine: String,
        name: String,
    },
    /// An unattended machine turning a helper away, and why.
    Refused(String),
}
pub(crate) fn clipboard_message(text: String) -> Option<Message> {
    if text.len() > MAX_CONTROL {
        return None;
    }
    let message = Message::Clipboard(text);
    let encoded = serde_json::to_vec(&message).ok()?;
    (encoded.len() <= MAX_CONTROL).then_some(message)
}

pub async fn write<T: Serialize>(stream: &mut SendStream, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    ensure!(bytes.len() <= MAX_CONTROL, "Control message is too large");
    stream
        .write_all(&(bytes.len() as u32).to_be_bytes())
        .await?;
    stream.write_all(&bytes).await?;
    Ok(())
}
pub async fn read<T: DeserializeOwned>(stream: &mut RecvStream) -> Result<T> {
    let mut length = [0; 4];
    stream.read_exact(&mut length).await?;
    let length = u32::from_be_bytes(length) as usize;
    ensure!(
        length > 0 && length <= MAX_CONTROL,
        "Invalid control message length"
    );
    let mut bytes = vec![0; length];
    stream.read_exact(&mut bytes).await?;
    Ok(serde_json::from_slice(&bytes)?)
}
/// The helper's name, whether it can send commands and file requests, and
/// whether it takes JPEG screens.
pub fn validate_hello(
    message: Message,
    invite: &Invitation,
) -> Result<(
    String,
    bool,
    bool,
    bool,
    bool,
    Option<bool>,
    Option<bool>,
    bool,
)> {
    use subtle::ConstantTimeEq;
    if let Message::Hello {
        version,
        secret,
        name,
        tools,
        jpeg,
        separate_grants,
        pipeline_v1,
        delta_v1,
        avc_v1,
        progressive_v1,
    } = message
    {
        ensure!(
            version == 1 && bool::from(secret.ct_eq(&invite.secret)),
            "Invalid invitation"
        );
        // `invite.expires` is informational. The listener's own monotonic
        // deadline is the authority, and it is unaffected by a clock change
        // between creating and accepting an invitation.
        ensure!(
            !name.trim().is_empty() && name.len() <= 80 && !name.chars().any(char::is_control),
            "Invalid helper name"
        );
        Ok((
            name,
            tools,
            jpeg,
            pipeline_v1,
            delta_v1,
            avc_v1,
            progressive_v1,
            separate_grants,
        ))
    } else {
        bail!("Expected session handshake")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_quality_uses_an_optional_capability_in_the_existing_grant() {
        #[derive(Deserialize)]
        enum LegacyMessage {
            Granted { control: bool },
        }
        let old: Message = serde_json::from_str(r#"{"Granted":{"control":true}}"#).unwrap();
        assert!(matches!(
            old,
            Message::Granted {
                screen_quality: None,
                refresh_v1: None,
                pipeline_v1: None,
                delta_v1: None,
                avc_v1: None,
                ..
            }
        ));
        let current = Message::Granted {
            control: true,
            tools: None,
            grants: None,
            screen_quality: Some(true),
            refresh_v1: Some(true),
            upload_resume: Some(true),
            file_integrity: Some(true),
            pipeline_v1: Some(true),
            delta_v1: Some(true),
            avc_v1: Some(true),
            progressive_v1: Some(true),
        };
        let legacy: LegacyMessage =
            serde_json::from_value(serde_json::to_value(current).unwrap()).unwrap();
        assert!(matches!(legacy, LegacyMessage::Granted { control: true }));
    }
    #[test]
    fn video_requires_both_peers_and_fallback() {
        for offer in [None, Some(false), Some(true)] {
            for accept in [None, Some(false), Some(true)] {
                for delta in [false, true] {
                    assert_eq!(
                        crate::AvcV1::negotiate(offer, accept, delta).is_some(),
                        offer == Some(true) && accept == Some(true) && delta
                    );
                }
            }
        }
    }
    #[test]
    fn legacy_offers_do_not_enable_pipeline() {
        let knock: Message =
            serde_json::from_str(r#"{"Knock":{"version":2,"name":"peer","password":null}}"#)
                .unwrap();
        assert!(matches!(
            knock,
            Message::Knock {
                pipeline_v1: false,
                delta_v1: false,
                avc_v1: None,
                ..
            }
        ));
        let hello: Message = serde_json::from_value(
            serde_json::json!({"Hello":{"version":1,"name":"peer","secret":vec![0u8;32]}}),
        )
        .unwrap();
        assert!(matches!(
            hello,
            Message::Hello {
                progressive_v1: None,
                pipeline_v1: false,
                delta_v1: false,
                avc_v1: None,
                ..
            }
        ));
    }
    #[test]
    fn rejects_unsafe_input() {
        for input in [
            Input::Move {
                x: f32::NAN,
                y: 0.0,
            },
            Input::Move { x: 1.1, y: 0.0 },
            Input::Text("x".repeat(1025)),
            Input::Scroll { lines: i32::MIN },
            Input::Key {
                key: Key::Letter('\n'),
                down: true,
            },
        ] {
            assert!(input.validate().is_err());
        }
    }
    #[test]
    fn rejects_bad_tickets() {
        assert!(Invitation::decode("hello").is_err());
        assert!(Invitation::decode(&"x".repeat(20000)).is_err());
        assert!(Invitation::decode("boundary1:AAAA").is_err());
    }

    #[test]
    fn an_invitation_is_not_rejected_by_a_wall_clock() {
        // The helper must accept the invitation envelope even when its own
        // clock is wrong; the host's monotonic session deadline rejects a
        // stale invitation, not this computer's date.
        let expires = 0u64; // a value no sane clock would call live
        let key = iroh::SecretKey::generate();
        let invitation = Invitation {
            version: 1,
            address: EndpointAddr {
                id: key.public(),
                addrs: Default::default(),
            },
            secret: [0u8; 32],
            expires,
        };
        let encoded = invitation.encode().expect("encode");
        let decoded = Invitation::decode(&encoded).expect("a wrong clock must not reject it");
        assert_eq!(decoded.expires, expires);
    }
}
