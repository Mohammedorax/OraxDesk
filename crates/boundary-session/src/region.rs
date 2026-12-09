use super::{Frame, ScreenProfile};
use anyhow::{Result, ensure};
use std::sync::Arc;

const MAGIC: &[u8; 4] = b"ODR1";
pub(super) const HEADER: usize = 24;

pub(super) fn serial(bytes: &[u8]) -> Option<u64> {
    bytes
        .starts_with(MAGIC)
        .then(|| bytes.get(16..24)?.try_into().ok().map(u64::from_le_bytes))
        .flatten()
}

pub(super) struct Snapshot {
    pub frame: Arc<Frame>,
    pub profile: ScreenProfile,
}

fn changed_area(old: &Frame, new: &Frame) -> Option<(u32, u32, Frame)> {
    if (old.width, old.height) != (new.width, new.height) {
        return None;
    }
    crate::changed_region(new.width, new.height, &old.rgba, &new.rgba)
}

impl Snapshot {
    pub fn encode(&self, previous: Option<&Self>, serial: u64) -> Result<Vec<u8>> {
        let p = self.profile;
        self.frame.validate()?;
        let patch = previous
            .filter(|old| old.profile == p && !p.grayscale && p.bounds.is_none())
            .and_then(|old| changed_area(&old.frame, &self.frame));
        let (x, y, image) = if let Some((x, y, area)) = patch {
            (x as u16, y as u16, area.encode()?)
        } else {
            // A mostly flat desktop often compresses losslessly into a small PNG.
            let pixels = self.frame.rgba.as_chunks::<4>().0;
            let mut samples = pixels.windows(2).step_by((pixels.len() / 256).max(1));
            let flat = samples.by_ref().filter(|p| p[0] == p[1]).count() >= 215;
            let png = if flat && p.bounds.is_none() && !p.grayscale {
                self.frame
                    .encode()
                    .ok()
                    .filter(|data| data.len() <= 256 * 1024)
            } else {
                None
            };
            let data = match png {
                Some(bytes) => bytes,
                None => self
                    .frame
                    .encode_jpeg_with(p.jpeg_quality, p.grayscale, p.bounds)?,
            };
            (u16::MAX, 0, data)
        };
        let mut packet = Vec::with_capacity(HEADER + image.len());
        packet.extend_from_slice(MAGIC);
        packet.extend_from_slice(&self.frame.captured_ms.unwrap_or_default().to_le_bytes());
        packet.extend_from_slice(&x.to_le_bytes());
        packet.extend_from_slice(&y.to_le_bytes());
        packet.extend_from_slice(&serial.to_le_bytes());
        packet.extend_from_slice(&image);
        Ok(packet)
    }
}

pub(super) fn decode(bytes: &[u8], previous: Option<Arc<Frame>>) -> Result<Frame> {
    if !bytes.starts_with(MAGIC) {
        return Frame::decode(bytes);
    }
    ensure!(bytes.len() > HEADER, "Truncated screen update");
    let time = u64::from_le_bytes(bytes[4..12].try_into()?);
    let x = u16::from_le_bytes(bytes[12..14].try_into()?);
    let y = u16::from_le_bytes(bytes[14..16].try_into()?) as u32;
    let mut part = Frame::decode(&bytes[HEADER..])?;
    if x == u16::MAX {
        part.captured_ms = Some(time);
        return Ok(part);
    }
    let x = u32::from(x);
    let previous = previous.ok_or_else(|| anyhow::anyhow!("Missing screen reference"))?;
    ensure!(
        x + part.width <= previous.width && y + part.height <= previous.height,
        "Screen update outside reference"
    );
    let mut frame = Arc::unwrap_or_clone(previous);
    for (i, row) in part.rgba.chunks_exact(part.width as usize * 4).enumerate() {
        let start = ((y as usize + i) * frame.width as usize + x as usize) * 4;
        frame.rgba[start..start + row.len()].copy_from_slice(row);
    }
    frame.captured_ms = Some(time);
    Ok(frame)
}
#[cfg(test)]
mod tests {
    use super::*;
    const ARABIC: &[u8] = include_bytes!("../tests/fixtures/arabic-screen.png");
    #[test]
    fn desktop_png_encoding_cost_and_fidelity() -> Result<()> {
        use image::ImageEncoder;
        let text = Frame::decode(ARABIC)?;
        let mut frame = Frame {
            width: 1280,
            height: 720,
            rgba: vec![255; 1280 * 720 * 4],
            captured_ms: None,
        };
        for line in 0..8 {
            for column in 0..3 {
                for (y, row) in text.rgba.chunks_exact(text.width as usize * 4).enumerate() {
                    let start = 4 * ((line * 76 + y) * 1280 + column * 400);
                    frame.rgba[start..start + row.len()].copy_from_slice(row);
                }
            }
        }
        for filter in [
            image::codecs::png::FilterType::Adaptive,
            image::codecs::png::FilterType::Sub,
        ] {
            let started = std::time::Instant::now();
            let mut total = 0;
            for _ in 0..20 {
                let mut encoded = Vec::new();
                image::codecs::png::PngEncoder::new_with_quality(
                    &mut encoded,
                    image::codecs::png::CompressionType::Fast,
                    filter,
                )
                .write_image(
                    &frame.rgba,
                    frame.width,
                    frame.height,
                    image::ExtendedColorType::Rgba8,
                )?;
                total += encoded.len();
                assert_eq!(Frame::decode(&encoded)?.rgba, frame.rgba);
            }
            println!(
                "filter={filter:?} encode_decode_ms={} bytes_per_frame={}",
                started.elapsed().as_millis(),
                total / 20
            );
        }
        Ok(())
    }

    #[test]
    fn arabic_text_and_motion_reconstruct_exactly() -> Result<()> {
        let frame = Frame::decode(ARABIC)?;
        let profile = ScreenProfile::for_quality(None, false);
        let blank = Frame {
            rgba: vec![255; frame.rgba.len()],
            ..frame.clone()
        };
        let mut old = Snapshot {
            frame: Arc::new(blank),
            profile,
        };
        let initial = old.encode(None, 1)?;
        let mut viewer = Arc::new(decode(&initial, None)?);
        let mut total = 0;
        let mut total_full = 0;
        for i in 0..60usize {
            let mut next = frame.clone();
            for y in 60..65 {
                let offset = 4 * (y * next.width as usize + 3 * i);
                next.rgba[offset..offset + 4].copy_from_slice(&[10, 40, 80, 255]);
            }
            let next = Snapshot {
                frame: Arc::new(next),
                profile,
            };
            let packet = next.encode(Some(&old), i as u64 + 2)?;
            if i > 0 {
                assert_ne!(u16::from_le_bytes(packet[12..14].try_into()?), u16::MAX);
            }
            if i > 0 {
                assert!(decode(&packet, None).is_err());
            }
            total += packet.len();
            total_full += next.frame.encode_jpeg()?.len();
            viewer = Arc::new(decode(&packet, Some(viewer))?);
            assert_eq!(viewer.rgba, next.frame.rgba);
            old = next;
        }
        println!("motion_packets=60 region_bytes={total} jpeg_bytes={total_full}");
        assert!(total < total_full);
        assert!(decode(b"ODR1", None).is_err());
        Ok(())
    }
}
