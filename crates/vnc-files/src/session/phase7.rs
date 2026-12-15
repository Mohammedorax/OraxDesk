use super::*;

#[tokio::test]
async fn window_obeys_length_and_short_eof() {
    let mut bytes = &b"abcdef"[..];
    assert_eq!(read_window(&mut bytes, 3).await.unwrap(), b"abc");
    assert_eq!(read_window(&mut bytes, 8).await.unwrap(), b"def");
}

#[tokio::test]
async fn cancellation_unblocks_read_and_buffers_are_reused() {
    let (tx, _rx) = mpsc::channel(16);
    let mut report = Reporter::new("fixture".into(), tx, Direction::Download);
    let mut out = Vec::new();
    let token = CancellationToken::new();
    report
        .copy_chunks(&mut &b"123"[..], &mut out, &token)
        .await
        .unwrap();
    let ptr = report.buffer.as_ptr();
    report
        .copy_chunks(&mut &b"456"[..], &mut out, &token)
        .await
        .unwrap();
    assert_eq!(ptr, report.buffer.as_ptr());
    assert_eq!(out, b"123456");
    let (mut rx, _tx) = tokio::io::duplex(32);
    let stop = token.clone();
    tokio::spawn(async move {
        tokio::task::yield_now().await;
        stop.cancel()
    });
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        report.copy_chunks(&mut rx, &mut out, &token),
    )
    .await
    .unwrap();
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(report.transferred, 6);
}

#[cfg(windows)]
// Read directly into the final allocation. Bound each request even when
// the allocator rounds capacity up or a peer returns short reads.
async fn direct_trial(
    source: &mut (impl tokio::io::AsyncRead + Unpin),
    want: usize,
) -> Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(want);
    while bytes.len() < want {
        let room = (want - bytes.len()).min(CHUNK);
        if (&mut *source)
            .take(room as u64)
            .read_buf(&mut bytes)
            .await?
            == 0
        {
            break;
        }
    }
    Ok(bytes)
}

// OpenSSH on local pipes only. No listening port, login or user files.
// The unique fixture directory and the resulting files remain for inspection.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Windows OpenSSH sftp-server and 2.5 GiB free"]
async fn openssh_pipes() {
    use sha2::{Digest, Sha256};
    use std::process::Stdio;
    let dir = std::env::temp_dir().join(format!("p7-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    let input = dir.join("input.bin");
    let mut seed = 123456u32;
    let block: Vec<u8> = (0..1024 * 1024)
        .map(|_| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 24) as u8
        })
        .collect();
    let mut f = tokio::fs::File::create_new(&input).await.unwrap();
    let mut expected = Sha256::new();
    let mut hashes = Vec::new();
    for i in 1..=1024 {
        f.write_all(&block).await.unwrap();
        expected.update(&block);
        if [64, 256, 1024].contains(&i) {
            hashes.push(hex::encode(expected.clone().finalize()));
        }
    }
    f.shutdown().await.unwrap();
    drop(f);
    for (mib, hash) in [64u64, 256, 1024].into_iter().zip(hashes) {
        let start = Instant::now();
        let mut child = tokio::process::Command::new(
            PathBuf::from(std::env::var_os("SystemRoot").unwrap())
                .join("System32/OpenSSH/sftp-server.exe"),
        )
        .current_dir(&dir)
        .arg("-d")
        .arg(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
        let pipe = tokio::io::join(child.stdout.take().unwrap(), child.stdin.take().unwrap());
        let client = RawSftp::new(pipe).await.unwrap();
        let init = start.elapsed().as_micros();
        let name = format!("probe-{mib}.bin");
        let mut sink = client
            .open_with_flags(
                name.clone(),
                OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
            )
            .await
            .unwrap();
        let mut src = tokio::fs::File::open(&input).await.unwrap().take(mib << 20);
        let (tx, mut events) = mpsc::channel(16);
        let drain = tokio::spawn(async move { while events.recv().await.is_some() {} });
        let mut report = Reporter::new("fixture".into(), tx, Direction::Upload);
        let start = Instant::now();
        report
            .copy_chunks(&mut src, &mut sink, &CancellationToken::new())
            .await
            .unwrap();
        sink.flush().await.unwrap();
        sink.shutdown().await.unwrap();
        let upload = start.elapsed().as_micros();
        assert_eq!(report.transferred, mib << 20);
        drop(report);
        drain.await.unwrap();
        assert_eq!(std::fs::metadata(dir.join(&name)).unwrap().len(), mib << 20);
        println!("P7,upload,{mib},{init},{upload}");
        for fast in [mib == 256, mib != 256] {
            let mut file = client.open(name.clone()).await.unwrap();
            let mut sha = Sha256::new();
            let mut micros = 0;
            for _ in 0..mib / 4 {
                let now = Instant::now();
                let data = if fast {
                    direct_trial(&mut file, 4 << 20).await
                } else {
                    read_window(&mut file, 4 << 20).await
                }
                .unwrap();
                let us = now.elapsed().as_micros();
                assert_eq!(data.len(), 4 << 20);
                micros += us;
                sha.update(&data);
                println!("P7,window,{mib},{fast},{us}");
            }
            let actual = hex::encode(sha.finalize());
            assert_eq!(actual, hash);
            println!("P7,download,{mib},{fast},{micros},{actual}");
        }
        client.close().await.unwrap();
    }
}
