use super::*;

struct Probe;
impl crate::VideoEncoder for Probe {
    fn encode(&mut self, _: &Frame, bps: u32, key: bool) -> Result<(Vec<u8>, bool)> {
        Ok((bps.to_be_bytes().to_vec(), key))
    }
}
#[test]
fn cold_codec_stays_on_images_until_an_independent_unit() {
    struct Cold(bool);
    impl crate::VideoEncoder for Cold {
        fn ready(&mut self, _: u32, _: u32, _: u32) -> Result<bool> {
            Ok(std::mem::replace(&mut self.0, true))
        }
        fn encode(&mut self, _: &Frame, _: u32, key: bool) -> Result<(Vec<u8>, bool)> {
            assert!(key);
            Ok((vec![1], true))
        }
    }
    let mut h = Hybrid {
        codec: Some(Box::new(Cold(false))),
        ..Default::default()
    };
    let a = picture([255, 0, 0, 255]);
    let p = Connectivity::default();
    assert!(h.prepare(&a, None, 1, &p, 4).0.is_none());
    assert!(!h.prepare(&a, Some((&a, 1)), 2, &p, 5).0.unwrap().1);
}
fn active() -> Hybrid {
    Hybrid {
        codec: Some(Box::new(Probe)),
        ..Default::default()
    }
}
fn picture(color: [u8; 4]) -> Arc<Frame> {
    Arc::new(Frame {
        width: 320,
        height: 180,
        rgba: color.repeat(320 * 180),
    })
}
#[test]
fn video_loss_and_image_restart() {
    let mut h = active();
    let p = Connectivity::default();
    let a = picture([255, 0, 0, 255]);
    let b = picture([0, 255, 0, 255]);
    for i in 1..=6 {
        let (data, full) = h.prepare(&a, Some((&b, i - 1)), i, &p, (i - 1) as u8);
        if i >= 4 {
            assert_eq!(data.unwrap().1, i != 4);
            assert!(!full);
        }
    }
    // Prepared #6 never reached the wire. Its successor cannot depend on it.
    assert!(!h.prepare(&a, Some((&b, 5)), 7, &p, 5).0.unwrap().1);
    h.last = Some((8, true));
    h.feedback(Duration::ZERO, true);
    assert_eq!(h.prepare(&b, None, 9, &p, 5), (None, true));
    assert!(h.codec.is_none());
}
#[test]
fn repeated_animation_phase_keeps_wire_dependencies_but_text_stops_video() {
    let mut h = active();
    let p = Connectivity::default();
    let a = picture([255, 0, 0, 255]);
    let b = picture([0, 255, 0, 255]);
    assert_eq!(streak(&a, Some((&b, 2))), 3);
    assert!(!h.prepare(&a, None, 4, &p, 3).0.unwrap().1);
    // The wire skipped a complete cycle. Consecutive captures still moved.
    assert!(h.prepare(&a, Some((&a, 4)), 12, &p, 11).0.unwrap().1);
    let page = picture([255; 4]);
    let n = streak(&page, Some((&a, 11)));
    assert_eq!(n, 0);
    assert_eq!(h.prepare(&page, Some((&a, 12)), 13, &p, n), (None, true));
}
#[test]
fn pressure_and_recovery() {
    for mbps in [1u64, 2, 5, 10, 50] {
        let mut h = active();
        let mut path = Connectivity::default();
        path.network.estimate_bps = Some(mbps * 1_000_000);
        path.network.pressure = 2;
        let a = picture([255, 0, 0, 255]);
        let b = picture([0, 255, 0, 255]);
        for i in 1..=5 {
            h.prepare(&a, Some((&b, i - 1)), i, &path, 3);
        }
        let low = h.bps;
        assert_eq!(low, (mbps * 450_000).min(8_000_000) as u32);
        path.network.pressure = 0;
        path.network.estimate_bps = Some(50_000_000);
        for i in 6..=90 {
            h.prepare(&a, Some((&b, i - 1)), i, &path, 3);
            h.feedback(Duration::from_millis(15), false);
        }
        assert_eq!(h.bps, 8_000_000);
        assert_eq!(h.interval.load(Ordering::Relaxed), 34);
        path.route = Some(Route::Relay);
        h.prepare(&a, Some((&b, 90)), 91, &path, 3);
        assert_eq!(h.interval.load(Ordering::Relaxed), 67);
        path.network.epoch = 1;
        assert!(!h.prepare(&a, Some((&b, 91)), 92, &path, 3).0.unwrap().1);
    }
}

#[test]
fn reject_missing_base_and_size_change() {
    let mut data = [0u8; 25];
    data[7] = 5;
    data[15] = 4;
    data[16..20].copy_from_slice(MAGIC);
    data[21] = 20;
    data[23] = 10;
    assert!(parse(&data, None).is_err());
    assert!(parse(&data, Some((4, 18, 10))).is_err());
    assert!(parse(&data, Some((4, 20, 10))).is_ok());
    data[15] = 0;
    assert!(parse(&data, None).unwrap().2);
}

#[test]
#[ignore = "requires P52_MEDIA fixtures"]
fn scenes() -> Result<()> {
    let root = std::path::PathBuf::from(std::env::var("P52_MEDIA")?);
    for scene in [
        "typing",
        "erp",
        "sheet",
        "scroll",
        "move",
        "static",
        "video1280",
    ] {
        let frames = delta::fixtures(&root, scene)?;
        let moving = frames.windows(2).filter(|f| motion(&f[1], &f[0])).count();
        println!("SCENE,{scene},{moving}");
        if scene == "video1280" {
            assert_eq!(moving, 7);
        } else {
            assert_eq!(moving, 0);
        }
    }
    Ok(())
}

// Replay real Annex B access units over the authenticated session, with a
// test sink standing in for the separately measured WebView.
struct Pipe(std::process::Child);
impl Pipe {
    fn open(name: &str) -> Result<Self> {
        use std::process::{Command, Stdio};
        let mut command =
            Command::new(std::path::PathBuf::from(std::env::var("P65_LIVE")?).join(name));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        Ok(Self(
            command
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()?,
        ))
    }
    fn exchange(&mut self, fields: &[u32], payload: &[u8]) -> Result<u32> {
        use std::io::{Read, Write};
        let tx = self.0.stdin.as_mut().unwrap();
        for n in fields {
            tx.write_all(&n.to_le_bytes())?;
        }
        tx.write_all(payload)?;
        tx.flush()?;
        let mut reply = [0; 4];
        self.0.stdout.as_mut().unwrap().read_exact(&mut reply)?;
        Ok(u32::from_le_bytes(reply))
    }
}
impl Drop for Pipe {
    fn drop(&mut self) {
        self.0.stdin.take();
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
impl crate::VideoEncoder for Pipe {
    fn encode(&mut self, frame: &Frame, bps: u32, key: bool) -> Result<(Vec<u8>, bool)> {
        use std::io::Read;
        let code = self.exchange(
            &[frame.width.into(), frame.height.into(), bps, key as u32],
            &frame.rgba,
        )?;
        let n = (code >> 1) as usize;
        ensure!((1..=4194304).contains(&n));
        let mut data = vec![0; n];
        self.0.stdout.as_mut().unwrap().read_exact(&mut data)?;
        Ok((data, code & 1 != 0))
    }
}
struct Replay {
    units: Vec<Vec<u8>>,
    at: usize,
}
impl crate::VideoEncoder for Replay {
    fn encode(&mut self, _: &Frame, _: u32, key: bool) -> Result<(Vec<u8>, bool)> {
        if key || self.at == 30 {
            self.at = 0;
        }
        self.at += 1;
        Ok((self.units[self.at - 1].clone(), self.at == 1))
    }
}
struct Desk {
    pictures: Vec<Frame>,
    marker: Option<bool>,
    at: usize,
}
impl Desktop for Desk {
    fn capture(&mut self) -> Result<Frame> {
        self.at += 1;
        let mut f = self.pictures[self.at % 8].clone();
        if let Some(white) = self.marker {
            let (w, h) = (f.width as usize, f.height as usize);
            for y in h / 2 - 24..h / 2 + 24 {
                for x in w / 2 - 24..w / 2 + 24 {
                    let i = 4 * (y * w + x);
                    f.rgba[i..i + 3].fill(if white { 255 } else { 0 });
                }
            }
        }
        Ok(f)
    }
    fn video_encoder(&self, _: crate::AvcV1) -> Option<Box<dyn crate::VideoEncoder>> {
        if std::env::var_os("P65_LIVE").is_some() {
            return Some(Box::new(Pipe::open("produce.exe").unwrap()));
        }
        let root = std::path::PathBuf::from(std::env::var("P63_DATA").unwrap());
        let data = std::fs::read(root.join("1280.h264")).unwrap();
        let mut pos = 0;
        let units = std::fs::read_to_string(root.join("1280.csv"))
            .unwrap()
            .lines()
            .take(30)
            .map(|line| {
                let len = line.split(',').nth(1).unwrap().parse::<usize>().unwrap();
                pos += len;
                data[pos - len..pos].to_vec()
            })
            .collect();
        Some(Box::new(Replay { units, at: 0 }))
    }
    fn input(&mut self, input: Input) -> Result<()> {
        if let (Some(white), Input::Text(_)) = (&mut self.marker, input) {
            *white = !*white;
        }
        Ok(())
    }
    fn release(&mut self) {}
}
async fn exercise() -> Result<()> {
    let mut sink = if std::env::var_os("P65_LIVE").is_some() {
        let mut pipe = Pipe::open("probe.exe")?;
        ensure!(pipe.exchange(&[], &[])? == 1);
        Some(pipe)
    } else {
        None
    };
    let relay = std::env::var_os("P63_RELAY_ONLY").is_some();
    let opts = HostOptions {
        relay,
        bind_ip: if relay {
            None
        } else {
            Some("127.0.0.1".parse()?)
        },
        ..Default::default()
    };
    let pictures = delta::fixtures(
        std::path::Path::new(&std::env::var("P52_MEDIA")?),
        "video1280",
    )?;
    let marker = sink.is_some().then_some(false);
    let mut pending = None::<Instant>;
    let mut expected = false;
    let mut matched = 0;
    let mut h = host(opts.clone(), move || {
        Ok(Box::new(Desk {
            pictures,
            marker,
            at: 0,
        }))
    });
    let ticket = loop {
        match h.events.recv().await.context("closed")? {
            Event::Invitation(s) => break s,
            Event::Finished(r) => {
                r?;
                bail!("host stopped")
            }
            _ => {}
        }
    };
    if relay {
        let inv = Invitation::decode(&ticket)?;
        ensure!(
            inv.address.ip_addrs().next().is_none() && inv.address.relay_urls().next().is_some(),
            "No isolated relay"
        );
    }
    let mut v = viewer_with_tools(ticket, "Local fixture".into(), opts, None);
    let mut count = 0;
    let mut images = 0;
    let mut total = 0;
    let mut first = Instant::now();
    loop {
        tokio::select! {
            Some(e)=h.events.recv()=>match e{Event::Approval{answer,..}=>{println!("approved");let _=answer.send(if marker.is_some(){Approval::Control}else{Approval::View});},Event::Finished(r)=>{r?;bail!("host ended")},_=>{}},
            Some(Event::Finished(r))=v.events.recv()=>{r?;bail!("viewer ended")},
            Some(packet)=v.video.recv()=>{
                if count==0 {ensure!(packet.key);first=Instant::now();println!("first IDR");}
                if packet.key {println!("key {count}");}
                total+=packet.bytes.len();
                count+=1;
                if let Some(pipe)=sink.as_mut(){
                    let t=Instant::now();
                    let response=pipe.exchange(&[12+packet.bytes.len() as u32,packet.width.into(),packet.height.into(),packet.key as u32],&packet.bytes)?;
                    let us=response>>1;
                    ensure!(us>0);
                    let white=response&1==1;
                    if count==1 {ensure!(!white);}
                    if white==expected && let Some(start)=pending.take(){
                        matched+=1;
                        println!("ECHO,{count},{}",start.elapsed().as_micros());
                    }
                    if pending.is_none() && count<15{
                        expected=!expected;
                        pending=Some(Instant::now());
                        v.input(Input::Text("toggle".into()))?;
                    }
                    println!("DRAW,{count},{},{},{us},{}",packet.key as u8,packet.bytes.len(),t.elapsed().as_micros());
                }
                let _=packet.uploaded.send(count<20);
            }
            Ok(())=v.frames.changed()=>{
                if v.frames.borrow().is_some(){
                    images+=1;
                    if images%10==1 {println!("images {images}, video {count}, route {:?}",v.connectivity.borrow().route);}
                }
                if count>=20 && v.frames.borrow().is_some(){
                    if sink.is_some(){ensure!(matched>0 && pending.is_none(),"Missing render marker");}
                    let route=v.connectivity.borrow().route;
                    println!("HYBRID,{route:?},{count},{total},{}ms,recovered",first.elapsed().as_millis());
                    if relay{ensure!(route==Some(Route::Relay));}
                    return Ok(());
                }
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires ORAXDESK_HYBRID=1, P52_MEDIA and P63_DATA"]
async fn transport() -> Result<()> {
    tokio::time::timeout(Duration::from_secs(85), async {
        if std::env::var_os("P63_DUAL").is_some() {
            tokio::try_join!(exercise(), exercise())?;
        } else {
            exercise().await?;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await?
}
