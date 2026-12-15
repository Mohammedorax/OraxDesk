// Loopback only. All units independent. Never pass controls or references.
use super::*;
const SIZE: usize = 43000;
const EXPIRY: Duration = Duration::from_millis(250);

async fn datagrams(
    tx: &Connection,
    rx: &Connection,
    id: u32,
    bytes: &[u8],
    drop_one: bool,
) -> Result<usize> {
    let mtu = tx
        .max_datagram_size()
        .context("DATAGRAM unavailable")?
        .min(1200);
    ensure!(mtu >= 256);
    let unit = mtu - 8;
    let n = SIZE.div_ceil(unit);
    ensure!(n <= 192);
    let mut buffer = vec![0u8; SIZE];
    let mut seen = vec![false; n];
    let mut count = 0;
    let started = Instant::now();
    let (sent, received) = tokio::try_join!(
        async {
            let mut sent = 0;
            for i in (0..n).rev().chain(std::iter::once(n - 1)) {
                if drop_one && i == 1 {
                    continue;
                }
                let mut packet = id.to_be_bytes().to_vec();
                packet.extend((i as u32).to_be_bytes());
                packet.extend(&bytes[i * unit..SIZE.min((i + 1) * unit)]);
                ensure!(packet.len() <= mtu);
                sent += packet.len();
                tx.send_datagram_wait(packet.into()).await?;
            }
            Ok::<_, anyhow::Error>(sent)
        },
        async {
            while count < n {
                let Ok(p) = tokio::time::timeout(
                    EXPIRY.saturating_sub(started.elapsed()),
                    rx.read_datagram(),
                )
                .await
                else {
                    break;
                };
                let p = p?;
                ensure!(p.len() >= 8);
                if u32::from_be_bytes(p[..4].try_into()?) != id {
                    continue;
                }
                let i = u32::from_be_bytes(p[4..8].try_into()?) as usize;
                ensure!(i < n && p.len() - 8 == unit.min(SIZE - i * unit));
                if !seen[i] {
                    seen[i] = true;
                    count += 1;
                    buffer[i * unit..i * unit + p.len() - 8].copy_from_slice(&p[8..]);
                }
            }
            if count == n {
                ensure!(buffer == bytes);
            }
            Ok::<_, anyhow::Error>(count)
        }
    )?;
    println!("DGRAM,{id},{mtu},{n},{sent},{received}");
    Ok(received)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "isolated real QUIC loopback transport comparison"]
async fn transport_lab() -> Result<()> {
    tokio::time::timeout(Duration::from_secs(40), async {
        let (tx, rx, _a, _b) = pair().await?;
        let mtu = tx.max_datagram_size().context("No DATAGRAM")?.min(1200);
        ensure!(mtu >= 256);
        for i in 0..36u32 {
            let data = vec![i as u8; SIZE];
            for j in 0..3 {
                let mode = (i + j) % 3;
                let t = Instant::now();
                let late = i % 9 == 8;
                let mut delivered = true;
                if mode == 2 {
                    delivered =
                        datagrams(&tx, &rx, i, &data, late).await? == SIZE.div_ceil(mtu - 8);
                } else {
                    let mut s = tx.open_uni().await?;
                    s.write_all(&data[..1024]).await?;
                    if mode == 1 && late {
                        // Deterministic expired deadline after prefix delivery.
                        let mut r = rx.accept_uni().await?;
                        let mut first = [0; 1024];
                        r.read_exact(&mut first).await?;
                        s.reset(1u8.into())?;
                        ensure!(r.read_to_end(SIZE).await.is_err());
                        delivered = false;
                    } else {
                        s.write_all(&data[1024..]).await?;
                        s.finish()?;
                        ensure!(read(&rx).await? == data);
                    }
                }
                let elapsed = t.elapsed().as_micros();
                if !delivered {
                    // Explicit recovery request on a reliable reverse stream.
                    let mut req = rx.open_uni().await?;
                    req.write_all(&i.to_be_bytes()).await?;
                    req.finish()?;
                    ensure!(read(&tx).await? == i.to_be_bytes());
                    let mut retry = tx.open_uni().await?;
                    retry.write_all(&data).await?;
                    retry.finish()?;
                    ensure!(read(&rx).await? == data);
                }
                println!(
                    "LAB,{mode},{i},{late},{delivered},{elapsed},{}",
                    t.elapsed().as_micros()
                );
            }
        }
        Ok::<_, anyhow::Error>(())
    })
    .await?
}
