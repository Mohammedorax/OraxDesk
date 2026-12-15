//! Experimental lossless snapshots. Each strip travels on a reliable stream.
//! The envelope serial is the generation. Only a complete canvas earns ACK.
use super::*;
const ROWS: u32 = 90;
const LIMIT: usize = 1024 * 1024;
pub(super) const MAGIC: &[u8; 4] = b"PS66";
pub(crate) fn enabled() -> bool {
    std::env::var("ORAXDESK_PROGRESSIVE").as_deref() == Ok("1")
}

pub(super) fn encode(f: &Frame, focus: u64) -> Result<Vec<u8>> {
    f.validate()?;
    let (w, h) = (f.width, f.height);
    ensure!(w <= 1920 && h <= 1200);
    let count = h.div_ceil(ROWS);
    let target = ((h as u64 * focus.min(10000) / 10001) as u32) / ROWS;
    let mut order = (0..count).collect::<Vec<_>>();
    order.sort_by_key(|i| i.abs_diff(target));
    let mut out = MAGIC.to_vec();
    for i in order {
        let y = i * ROWS;
        let rows = ROWS.min(h - y);
        let stride = w as usize * 4;
        use image::{
            ImageEncoder,
            codecs::png::{CompressionType, FilterType, PngEncoder},
        };
        let mut bytes = Vec::new();
        PngEncoder::new_with_quality(&mut bytes, CompressionType::Level(1), FilterType::NoFilter)
            .write_image(
            &f.rgba[y as usize * stride..(y + rows) as usize * stride],
            w,
            rows,
            image::ExtendedColorType::Rgba8,
        )?;
        ensure!(bytes.len() <= LIMIT && out.len() + bytes.len() + 32 <= wire::MAX_FRAME);
        out.extend(((bytes.len() + 10) as u32).to_be_bytes());
        out.extend(MAGIC);
        for v in [w, h, i] {
            out.extend((v as u16).to_be_bytes());
        }
        out.extend(bytes);
    }
    Ok(out)
}

pub(super) async fn send(conn: &Connection, header: &[u8], bytes: &[u8]) -> Result<bool> {
    let mut rest = &bytes[4..];
    // Equal-priority streams are interleaved. Give the focused row
    // precedence below control (2), then drain its neighbours in order.
    let mut priority = 1;
    while !rest.is_empty() {
        let n = u32::from_be_bytes(rest[..4].try_into()?) as usize;
        let (payload, next) = rest[4..].split_at_checked(n).context("strip")?;
        let mut stream = conn.open_uni().await?;
        stream.set_priority(priority)?;
        priority -= 1;
        for part in [header, payload] {
            match stream.write_all(part).await {
                Err(iroh::endpoint::WriteError::Stopped(_)) => return Ok(false),
                result => result?,
            }
        }
        if stream.finish().is_err() {
            return Ok(false);
        }
        rest = next;
    }
    Ok(true)
}

pub(super) struct Assembly {
    pub serial: u64,
    pub began: Instant,
    seen: u32,
    pub frame: Frame,
}
impl Assembly {
    pub fn apply(slot: &mut Option<Self>, serial: u64, b: &[u8]) -> Result<bool> {
        ensure!(
            (18..=LIMIT + 10).contains(&b.len())
                && b.starts_with(MAGIC)
                && b[10..].starts_with(b"\x89PNG\r\n\x1a\n")
        );
        let read = |n: usize| u16::from_be_bytes([b[n], b[n + 1]]) as u32;
        let (w, h, i) = (read(4), read(6), read(8));
        ensure!((1..=1920).contains(&w) && (1..=1200).contains(&h) && i < h.div_ceil(ROWS));
        if slot.as_ref().is_some_and(|a| serial > a.serial) {
            *slot = None;
        }
        let a = slot.get_or_insert_with(|| Self {
            serial,
            began: Instant::now(),
            seen: 0,
            frame: Frame {
                width: w,
                height: h,
                rgba: [32, 32, 32, 255].repeat((w * h) as usize),
            },
        });
        ensure!(
            serial == a.serial
                && (w, h) == (a.frame.width, a.frame.height)
                && a.seen & (1 << i) == 0
        );
        let y = i * ROWS;
        let piece = Frame::decode_sized(&b[10..], Some((w, ROWS.min(h - y))))?;
        let start = (y * w * 4) as usize;
        a.frame.rgba[start..start + piece.rgba.len()].copy_from_slice(&piece.rgba);
        a.seen |= 1 << i;
        Ok(a.seen.count_ones() == h.div_ceil(ROWS))
    }
    pub fn preview(&self) -> bool {
        self.seen.count_ones().is_power_of_two()
    }
}

#[test]
fn atomic_order_and_stale_rejection() -> Result<()> {
    let f = Frame {
        width: 320,
        height: 197,
        rgba: (0..320 * 197).flat_map(|i| [i as u8, 1, 2, 255]).collect(),
    };
    let data = encode(&f, 9999)?;
    let mut chunks = vec![];
    let mut b = &data[4..];
    while !b.is_empty() {
        let n = u32::from_be_bytes(b[..4].try_into()?) as usize;
        chunks.push(&b[4..4 + n]);
        b = &b[n + 4..];
    }
    let mut slot = None;
    assert!(!Assembly::apply(&mut slot, 1, chunks[0])?);
    assert!(Assembly::apply(&mut slot, 1, chunks[0]).is_err());
    assert!(!Assembly::apply(&mut slot, 2, chunks[1])?);
    assert!(Assembly::apply(&mut slot, 1, chunks[2]).is_err());
    assert!(Assembly::apply(&mut slot, 2, &chunks[0][..15]).is_err());
    let mut invalid = chunks[0].to_vec();
    invalid[8] = 255;
    assert!(Assembly::apply(&mut slot, 2, &invalid).is_err());
    assert!(!Assembly::apply(&mut slot, 2, chunks[2])?);
    assert!(Assembly::apply(&mut slot, 2, chunks[0])?);
    assert_eq!(slot.unwrap().frame.rgba, f.rgba);
    Ok(())
}
