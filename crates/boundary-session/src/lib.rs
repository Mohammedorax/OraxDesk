#![forbid(unsafe_code)]

mod audio;
mod dns;
pub mod perf;
mod session;
pub mod tools;
pub mod unattended;
mod wire;
use anyhow::{Result, ensure};
pub use audio::Audio;

/// Codec agreement only. This never grants access to a display.
#[derive(Clone, Copy, Debug)]
pub struct AvcV1(());
impl AvcV1 {
    /// Both peers must explicitly opt in and retain an ordered software fallback.
    pub fn negotiate(
        offer: Option<bool>,
        accept: Option<bool>,
        delta_pipeline: bool,
    ) -> Option<Self> {
        (offer == Some(true) && accept == Some(true) && delta_pipeline).then_some(Self(()))
    }
}
use image::{ImageDecoder, ImageEncoder};
pub type AudioSender = tokio::sync::mpsc::Sender<Audio>;
pub use session::{
    Approval, Connectivity, DirectoryOptions, Event, HostOptions, Route, Session, host,
    validate_relay_url, viewer, viewer_as, viewer_with_tools,
};

#[derive(Clone, Copy, Debug)]
pub(crate) enum ConnectionFailure {
    ReceiverUnavailable,
    RouteTimedOut,
    Unreachable,
    TimedOut,
    ApprovalTimedOut,
    Declined,
    InputStalled,
}

impl ConnectionFailure {
    fn symbol(self) -> &'static str {
        match self {
            Self::ReceiverUnavailable => "boundary-receiver-off",
            Self::RouteTimedOut => "boundary-route-timeout",
            Self::Unreachable => "boundary-unreachable",
            Self::TimedOut => "timed-out",
            Self::ApprovalTimedOut => "boundary-approval-timeout",
            Self::Declined => "boundary-declined",
            Self::InputStalled => "boundary-input-stalled",
        }
    }
}

impl std::fmt::Display for ConnectionFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::ReceiverUnavailable => "The computer has not published an address. Enable unattended access or use an invitation",
            Self::RouteTimedOut => "No secure route answered before the connection deadline",
            Self::Unreachable => "Cannot reach the computer",
            Self::TimedOut => "Connection timed out",
            Self::ApprovalTimedOut => "Approval timed out",
            Self::Declined => "The person at that computer declined this connection",
            Self::InputStalled => "Input connection stalled",
        })
    }
}

impl std::error::Error for ConnectionFailure {}

pub fn failure_symbol(error: &anyhow::Error) -> Option<&'static str> {
    if let Some(failure) = error.downcast_ref::<ConnectionFailure>() {
        return Some(failure.symbol());
    }
    use iroh::endpoint::ConnectionError;
    match error.downcast_ref::<ConnectionError>()? {
        ConnectionError::TimedOut => Some("timed-out"),
        ConnectionError::ConnectionClosed(_)
        | ConnectionError::ApplicationClosed(_)
        | ConnectionError::Reset => Some("peer-reset"),
        _ => None,
    }
}
use std::io::Cursor;

/// JPEG quality for screens: small enough for a cellular uplink, sharp
/// enough to read text.
const JPEG_QUALITY: u8 = 70;
pub use wire::{Button, Grants, Input, Invitation, Key, ScreenQuality};

/// Capture-local rectangles in output coordinates. Moves are (source x,y,destination x,y,w,h).
#[derive(Default)]
pub struct Damage {
    pub moves: Vec<[u32; 6]>,
    pub dirty: Vec<[u32; 4]>,
}
/// Session-local encoder created after consent and negotiation.
pub trait VideoEncoder: Send {
    /// One expired picture can still be inside the driver. Do not replace
    /// its worker or send any predicted successor until a new IDR.
    fn draining(&self) -> bool {
        false
    }
    /// Return false while hardware is initializing. The current picture
    /// must still be sent through the negotiated image pipeline.
    fn ready(&mut self, _width: u32, _height: u32, _bps: u32) -> Result<bool> {
        Ok(true)
    }
    /// A worker may retain the immutable picture until its native submit
    /// returns, including when the calling side times out.
    fn encode_shared(
        &mut self,
        frame: std::sync::Arc<Frame>,
        bps: u32,
        key: bool,
    ) -> Result<(Vec<u8>, bool)> {
        self.encode(&frame, bps, key)
    }
    /// Synchronous, ordered, one access unit. Called outside the desktop input thread.
    fn encode(&mut self, frame: &Frame, bps: u32, key: bool) -> Result<(Vec<u8>, bool)>;
}

pub struct VideoUpdate {
    pub timing: perf::Stamp,
    pub width: u16,
    pub height: u16,
    pub key: bool,
    pub bytes: Vec<u8>,
    pub uploaded: tokio::sync::oneshot::Sender<bool>,
}

/// Implemented by a local platform backend, created only after consent.
pub trait Desktop {
    fn video_encoder(&self, _agreement: AvcV1) -> Option<Box<dyn VideoEncoder>> {
        None
    }
    fn take_damage(&mut self) -> Option<Damage> {
        None
    }
    fn capture(&mut self) -> Result<Frame>;
    /// Return None while a single requested frame is pending.
    fn poll_capture(&mut self, _refresh: bool) -> Result<Option<Frame>> {
        self.capture().map(Some)
    }
    fn input(&mut self, input: Input) -> Result<()>;
    fn release(&mut self);
    fn clipboard(&mut self) -> Option<String> {
        None
    }
    fn set_clipboard(&mut self, _text: String) -> bool {
        false
    }
    fn stop_clipboard(&mut self) {}
    fn start_audio(&mut self, _tx: AudioSender) -> Result<()> {
        anyhow::bail!("System audio capture is unavailable on this computer")
    }
    fn stop_audio(&mut self) {}
}
#[derive(Clone, Debug)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}
impl Frame {
    pub fn validate(&self) -> Result<()> {
        dimensions(self.width, self.height)?;
        ensure!(
            self.rgba.len() as u64 == self.width as u64 * self.height as u64 * 4,
            "Invalid frame buffer"
        );
        Ok(())
    }
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let mut bytes = Vec::new();
        image::codecs::png::PngEncoder::new_with_quality(
            &mut bytes,
            image::codecs::png::CompressionType::Fast,
            image::codecs::png::FilterType::Adaptive,
        )
        .write_image(
            &self.rgba,
            self.width,
            self.height,
            image::ExtendedColorType::Rgba8,
        )?;
        ensure!(
            bytes.len() <= wire::MAX_FRAME,
            "Encoded screen is too large"
        );
        Ok(bytes)
    }
    /// The screen as JPEG, for a helper that said it takes one. A whole
    /// screen is a tenth the size of the PNG, which is what keeps the picture
    /// moving on a slow uplink. Text stays readable at this quality.
    pub fn encode_jpeg(&self) -> Result<Vec<u8>> {
        self.encode_jpeg_with(JPEG_QUALITY, false, None)
    }

    fn encode_jpeg_with(
        &self,
        quality: u8,
        grayscale: bool,
        bounds: Option<(u32, u32)>,
    ) -> Result<Vec<u8>> {
        self.validate()?;
        let resized = bounds
            .filter(|&(width, height)| self.width > width || self.height > height)
            .map(|(width, height)| {
                let frame = image::RgbaImage::from_raw(self.width, self.height, self.rgba.clone())
                    .expect("validated frame dimensions");
                image::DynamicImage::ImageRgba8(frame)
                    .resize(width, height, image::imageops::FilterType::Triangle)
                    .into_rgba8()
            });
        let (pixels, width, height) = resized
            .as_ref()
            .map_or((self.rgba.as_slice(), self.width, self.height), |frame| {
                (frame.as_raw().as_slice(), frame.width(), frame.height())
            });
        let pixels = pixels.as_chunks::<4>().0.iter();
        let (pixels, color): (Vec<u8>, _) = if grayscale {
            (
                pixels
                    .map(|p| image::Pixel::to_luma(&image::Rgba(*p)).0[0])
                    .collect(),
                image::ExtendedColorType::L8,
            )
        } else {
            (
                pixels.flat_map(|p| [p[0], p[1], p[2]]).collect(),
                image::ExtendedColorType::Rgb8,
            )
        };
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, quality)
            .write_image(&pixels, width, height, color)?;
        ensure!(
            bytes.len() <= wire::MAX_FRAME,
            "Encoded screen is too large"
        );
        Ok(bytes)
    }
    /// A PNG or a JPEG screen, told apart by its first bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        Self::decode_sized(bytes, None)
    }
    fn decode_sized(bytes: &[u8], expected: Option<(u32, u32)>) -> Result<Self> {
        ensure!(bytes.len() <= wire::MAX_FRAME, "Screen packet is too large");
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(wire::MAX_SIDE);
        limits.max_image_height = Some(wire::MAX_SIDE);
        limits.max_alloc = Some(64 * 1024 * 1024);
        let image = if bytes.starts_with(&[0xff, 0xd8]) {
            let mut decoder = image::codecs::jpeg::JpegDecoder::new(Cursor::new(bytes))?;
            decoder.set_limits(limits)?;
            let (width, height) = decoder.dimensions();
            dimensions(width, height)?;
            ensure!(
                expected.is_none_or(|s| s == (width, height)),
                "Invalid region size"
            );
            image::DynamicImage::from_decoder(decoder)?
        } else {
            let decoder = image::codecs::png::PngDecoder::with_limits(Cursor::new(bytes), limits)?;
            let (width, height) = decoder.dimensions();
            dimensions(width, height)?;
            ensure!(
                expected.is_none_or(|s| s == (width, height)),
                "Invalid region size"
            );
            image::DynamicImage::from_decoder(decoder)?
        };
        let (width, height) = (image.width(), image.height());
        let rgba = image.into_rgba8().into_raw();
        Ok(Self {
            width,
            height,
            rgba,
        })
    }
}
fn dimensions(width: u32, height: u32) -> Result<()> {
    ensure!(
        width > 0
            && height > 0
            && width <= wire::MAX_SIDE
            && height <= wire::MAX_SIDE
            && width as u64 * height as u64 <= wire::MAX_PIXELS,
        "Screen dimensions exceed limits"
    );
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn frames_are_lossless_and_bounded() {
        let frame = Frame {
            width: 2,
            height: 1,
            rgba: vec![12, 34, 56, 255, 7, 8, 9, 255],
        };
        assert_eq!(
            Frame::decode(&frame.encode().unwrap()).unwrap().rgba,
            frame.rgba
        );
        assert!(
            Frame {
                width: u32::MAX,
                height: 1,
                rgba: vec![]
            }
            .encode()
            .is_err()
        );
        assert!(Frame::decode(b"untrusted bytes").is_err());
    }
}

#[cfg(test)]
mod screen_tests {
    use super::*;
    #[test]
    fn jpeg_screens_are_smaller_and_decode_like_png_ones() {
        // A busy screen: a gradient with text-like noise, not a flat colour.
        let (width, height) = (640u32, 360u32);
        let rgba: Vec<u8> = (0..width * height)
            .flat_map(|i| {
                let (x, y) = (i % width, i / width);
                let v = ((x * 7 + y * 13) ^ (x * y)) as u8;
                [v, v.wrapping_add(40), (x as u8).wrapping_mul(3), 255]
            })
            .collect();
        let frame = Frame {
            width,
            height,
            rgba,
        };
        let png = frame.encode().unwrap();
        let jpeg = frame.encode_jpeg().unwrap();
        assert!(
            jpeg.len() * 3 < png.len(),
            "jpeg {} png {}",
            jpeg.len(),
            png.len()
        );
        for bytes in [png, jpeg] {
            let back = Frame::decode(&bytes).unwrap();
            assert_eq!((back.width, back.height), (width, height));
            assert_eq!(back.rgba.len(), frame.rgba.len());
        }
    }
}
