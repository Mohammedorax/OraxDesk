#![forbid(unsafe_code)]

mod audio;
mod dns;
mod session;
pub mod tools;
pub mod unattended;
mod wire;
use anyhow::{Result, ensure};
pub use audio::Audio;
use image::{ImageDecoder, ImageEncoder};
pub type AudioSender = tokio::sync::mpsc::Sender<Audio>;
pub use session::{
    Approval, Connectivity, DirectoryOptions, Event, HostOptions, Route, Session, host,
    validate_relay_url, viewer, viewer_as, viewer_with_tools,
};

#[derive(Clone, Copy, Debug)]
pub(crate) enum ConnectionFailure {
    ReceiverUnavailable,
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
            Self::Unreachable => "Cannot reach the computer",
            Self::TimedOut => "Connection timed out",
            Self::ApprovalTimedOut => "Approval timed out",
            Self::Declined => "The person at that computer declined this connection",
            Self::InputStalled => "Input connection stalled",
        })
    }
}

impl std::error::Error for ConnectionFailure {}

/// Connectivity failures that may clear while restoring an established session.
pub fn is_transient_connect_failure(error: &anyhow::Error) -> bool {
    if let Some(failure) = error.downcast_ref::<ConnectionFailure>() {
        return matches!(
            failure,
            ConnectionFailure::ReceiverUnavailable
                | ConnectionFailure::Unreachable
                | ConnectionFailure::TimedOut
        );
    }
    use iroh::endpoint::ConnectionError;
    error.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<ConnectionError>(),
            Some(ConnectionError::TimedOut | ConnectionError::Reset)
        )
    })
}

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

/// Opens a separate capture source on the calling thread.
pub type CaptureFactory = Box<dyn FnOnce() -> Result<Box<dyn Desktop>> + Send>;

/// Implemented by a local platform backend, created only after consent.
pub trait Desktop {
    /// Open a screen source on its own thread when the backend supports it.
    fn capture_factory(&self) -> Result<Option<CaptureFactory>> {
        Ok(None)
    }
    fn capture(&mut self) -> Result<Frame>;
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
    pub captured_ms: Option<u64>,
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
            image::codecs::png::FilterType::Sub,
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
            image::DynamicImage::from_decoder(decoder)?
        } else {
            let decoder = image::codecs::png::PngDecoder::with_limits(Cursor::new(bytes), limits)?;
            let (width, height) = decoder.dimensions();
            dimensions(width, height)?;
            image::DynamicImage::from_decoder(decoder)?
        };
        let (width, height) = (image.width(), image.height());
        let rgba = image.into_rgba8().into_raw();
        Ok(Self {
            captured_ms: None,
            width,
            height,
            rgba,
        })
    }
}
/// Return a small changed rectangle suitable for lossless screen updates.
/// Larger changes and incompatible buffers require a complete screen.
pub fn changed_region(
    width: u32,
    height: u32,
    previous: &[u8],
    current: &[u8],
) -> Option<(u32, u32, Frame)> {
    dimensions(width, height).ok()?;
    let expected = width as usize * height as usize * 4;
    if previous.len() != expected || current.len() != expected {
        return None;
    }
    let stride = width as usize * 4;
    let (mut left, mut top, mut right, mut bottom) = (width, height, 0, 0);
    for (y, (a, b)) in previous
        .chunks_exact(stride)
        .zip(current.chunks_exact(stride))
        .enumerate()
    {
        if a == b {
            continue;
        }
        let mut row = a.chunks_exact(4).zip(b.chunks_exact(4));
        let x = row.position(|(a, b)| a != b)? as u32;
        let end = row
            .rposition(|(a, b)| a != b)
            .map_or(x + 1, |i| x + 2 + i as u32);
        left = left.min(x);
        right = right.max(end);
        top = top.min(y as u32);
        bottom = y as u32 + 1;
    }
    if bottom == 0
        || u64::from(right - left) * u64::from(bottom - top) * 2
            >= u64::from(width) * u64::from(height)
    {
        return None;
    }
    let mut rgba = Vec::with_capacity(((right - left) * (bottom - top) * 4) as usize);
    for y in top..bottom {
        let start = y as usize * stride + left as usize * 4;
        rgba.extend_from_slice(&current[start..start + (right - left) as usize * 4]);
    }
    Some((
        left,
        top,
        Frame {
            width: right - left,
            height: bottom - top,
            rgba,
            captured_ms: None,
        },
    ))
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
    fn distinguishes_temporary_dial_failures_from_approval_failures() {
        for failure in [
            ConnectionFailure::ReceiverUnavailable,
            ConnectionFailure::Unreachable,
            ConnectionFailure::TimedOut,
        ] {
            assert!(is_transient_connect_failure(
                &anyhow::Error::new(failure).context("dial failed")
            ));
        }
        for failure in [
            ConnectionFailure::Declined,
            ConnectionFailure::ApprovalTimedOut,
        ] {
            assert!(!is_transient_connect_failure(&failure.into()));
        }
        assert!(!is_transient_connect_failure(&anyhow::anyhow!(
            "password rejected"
        )));
    }

    #[test]
    fn recognizes_lost_connections_in_stream_errors_during_redial() {
        use iroh::endpoint::{ConnectionError, ReadError, ReadExactError, WriteError};
        let read = ReadExactError::ReadError(ReadError::ConnectionLost(ConnectionError::TimedOut));
        let write = WriteError::ConnectionLost(ConnectionError::Reset);
        assert!(is_transient_connect_failure(&read.into()));
        assert!(is_transient_connect_failure(&write.into()));
        assert!(!is_transient_connect_failure(
            &anyhow::Error::new(ReadError::ConnectionLost(ConnectionError::TimedOut))
                .context(ConnectionFailure::ApprovalTimedOut)
        ));
    }

    #[test]
    fn frames_are_lossless_and_bounded() {
        let frame = Frame {
            captured_ms: None,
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
                captured_ms: None,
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
            captured_ms: None,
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
