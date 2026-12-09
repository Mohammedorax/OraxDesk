//! Stream a moving Arabic fixture through a real loopback-only Boundary session.
//! Stdout is a sequence of [u64 capture epoch ms LE][1280 x 720 RGBA bytes].
use anyhow::{Context, Result, bail};
use boundary_session::{Approval, Desktop, Event, Frame, HostOptions, Input, ScreenQuality};
use std::{io::Write, time::Duration};

struct Slide {
    title: Frame,
    index: usize,
    window_drag: bool,
}
impl Desktop for Slide {
    fn capture(&mut self) -> Result<Frame> {
        let mut frame = self.title.clone();
        let (top, bottom, width, travel) = if self.window_drag {
            (240, 420, 300, 960)
        } else {
            (650, 682, 64, 1200)
        };
        for y in top..bottom {
            let start = 4 * (y * frame.width as usize + (self.index * 9) % travel);
            for pixel in frame.rgba[start..start + width * 4].chunks_exact_mut(4) {
                pixel.copy_from_slice(&[10, 40, 80, 255]);
            }
        }
        self.index += 1;
        Ok(frame)
    }
    fn input(&mut self, _: Input) -> Result<()> {
        Ok(())
    }
    fn release(&mut self) {}
}

#[tokio::main]
async fn main() -> Result<()> {
    tokio::time::timeout(
        Duration::from_secs(if std::env::args().any(|arg| arg == "--host") {
            300
        } else {
            30
        }),
        run(),
    )
    .await?
}
async fn run() -> Result<()> {
    let net = HostOptions {
        relay: false,
        bind_ip: Some("127.0.0.1".parse()?),
        ..Default::default()
    };
    let mut host = boundary_session::host(net.clone(), || {
        let text = Frame::decode(include_bytes!("../tests/fixtures/arabic-screen.png"))?;
        let mut title = Frame {
            width: 1280,
            height: 720,
            rgba: vec![255; 1280 * 720 * 4],
            captured_ms: None,
        };
        for line in 0..8 {
            for column in 0..3 {
                for (y, row) in text.rgba.chunks_exact(text.width as usize * 4).enumerate() {
                    let start = 4 * ((line * 76 + y) * 1280 + column * 400);
                    title.rgba[start..start + row.len()].copy_from_slice(row);
                }
            }
        }
        Ok(Box::new(Slide {
            title,
            index: 0,
            window_drag: std::env::args().any(|arg| arg == "--drag"),
        }))
    });
    let ticket = loop {
        match host.events.recv().await.context("missing invitation")? {
            Event::Invitation(t) => break t,
            Event::Finished(r) => bail!("host ended: {r:?}"),
            _ => {}
        }
    };
    if std::env::args().any(|arg| arg == "--host") {
        println!("{ticket}");
        std::io::stdout().flush()?;
        while let Some(event) = host.events.recv().await {
            match event {
                Event::Approval { answer, .. } => {
                    let _ = answer.send(Approval::View);
                }
                Event::Finished(result) => return result,
                _ => {}
            }
        }
        return Ok(());
    }
    let mut viewer = boundary_session::viewer(ticket, "Local screen test".into(), net);
    viewer.set_screen_quality(ScreenQuality::Auto);
    loop {
        match host.events.recv().await.context("no approval")? {
            Event::Approval { answer, .. } => {
                answer.send(Approval::View).ok().context("viewer closed")?;
                break;
            }
            Event::Finished(r) => bail!("host ended: {r:?}"),
            _ => {}
        }
    }
    for _ in 0..100 {
        viewer.frames.changed().await?;
        let Some(frame) = viewer.frames.borrow_and_update().clone() else {
            continue;
        };
        let mut out = std::io::stdout().lock();
        out.write_all(
            &frame
                .captured_ms
                .context("no capture timestamp")?
                .to_le_bytes(),
        )?;
        out.write_all(&frame.rgba)?;
        out.flush()?;
    }
    viewer.stop();
    host.stop();
    Ok(())
}
