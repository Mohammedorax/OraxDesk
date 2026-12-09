use anyhow::Result;
use boundary_session::Frame;
use image::ImageEncoder;
fn main() -> Result<()> {
    let text = Frame::decode(include_bytes!("../tests/fixtures/arabic-screen.png"))?;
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
    for trial in 0..3 {
        for filter in [
            image::codecs::png::FilterType::Adaptive,
            image::codecs::png::FilterType::Sub,
            image::codecs::png::FilterType::Up,
            image::codecs::png::FilterType::NoFilter,
        ] {
            let started = std::time::Instant::now();
            let mut len = 0;
            for _ in 0..30 {
                let mut bytes = Vec::new();
                image::codecs::png::PngEncoder::new_with_quality(
                    &mut bytes,
                    image::codecs::png::CompressionType::Fast,
                    filter,
                )
                .write_image(
                    &frame.rgba,
                    frame.width,
                    frame.height,
                    image::ExtendedColorType::Rgba8,
                )?;
                len = bytes.len();
            }
            println!(
                "trial={trial} filter={filter:?} encode_ms={} bytes={len}",
                started.elapsed().as_millis()
            );
        }
    }
    Ok(())
}
