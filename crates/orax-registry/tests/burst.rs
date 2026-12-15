//! Local synthetic registry. No public requests, no credentials.
use orax_registry::Client;
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

#[tokio::test]
async fn simultaneous_reads_and_fresh_retry() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(AtomicUsize::new(0));
    let counter = requests.clone();
    let server = tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let seq = counter.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let mut buf = [0; 4096];
                socket.read_exact(&mut buf[..4]).await.unwrap();
                let mut end = 4;
                while !buf[..end].ends_with(b"\r\n\r\n") {
                    end += socket.read(&mut buf[end..]).await.unwrap();
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
                let body = format!(
                    r#"{{"id":"test","fingerprint":"test","protocol_version":1,"created_at":{seq}}}"#
                );
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            });
        }
    });
    let client = Client::new(&url).unwrap();
    let mut times = vec![];
    for _ in 0..20 {
        let start = Instant::now();
        let mut tasks = vec![];
        for _ in 0..5 {
            let c = Client::new(&url).unwrap();
            tasks.push(tokio::spawn(async move {
                c.lookup_by_number("123456789").await.unwrap().created_at
            }));
        }
        let mut last = 0;
        for task in tasks {
            last = last.max(task.await.unwrap());
        }
        times.push(start.elapsed().as_micros());
        assert!(
            client
                .lookup_by_number("123456789")
                .await
                .unwrap()
                .created_at
                > last
        );
    }
    times.sort();
    println!(
        "20 bursts x 5 + 20 fresh reads: http={} p50_us={} p95_us={}",
        requests.load(Ordering::SeqCst),
        times[9],
        times[18]
    );
    server.abort();
}

#[tokio::test]
async fn one_round_trip_for_supported_dials() {
    use orax_registry::directory::Directory;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let id = iroh::SecretKey::from_bytes(&[42; 32]).public();
    let addr = iroh::EndpointAddr::new(id).with_ip_addr("192.0.2.10:41234".parse().unwrap());
    let expected = addr.clone();
    let count = Arc::new(AtomicUsize::new(0));
    let hits = count.clone();
    let server = tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0; 4096];
            let mut end = 0;
            while !buf[..end].ends_with(b"\r\n\r\n") {
                let n = socket.read(&mut buf[end..]).await.unwrap();
                assert!(n > 0);
                end += n;
            }
            hits.fetch_add(1, Ordering::SeqCst);
            let path = std::str::from_utf8(&buf[..end])
                .unwrap()
                .split_whitespace()
                .nth(1)
                .unwrap();
            let mut record = serde_json::json!({"id":id.to_string(), "fingerprint":"test","protocol_version":1,"created_at":1});
            if path.ends_with("/address") {
                record = serde_json::json!(addr);
            } else if path.ends_with("111222333?include=address") {
                record["revoked_at"] = serde_json::json!(123);
                record["address"] = serde_json::json!(addr);
            } else if path.ends_with("333222111?include=address") {
                record["address"] = serde_json::json!(addr);
                record["address"]["id"] =
                    serde_json::json!(iroh::SecretKey::from_bytes(&[1; 32]).public().to_string());
            } else if path.ends_with("123456789?include=address") {
                record["address"] = serde_json::json!(addr);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            let body = record.to_string();
            let reply = format!(
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
        }
    });
    let client = Client::new(&url).unwrap();
    let resolver = Directory::reader(Client::new(&url).unwrap());
    let mut times = [Vec::new(), Vec::new()];
    for _ in 0..10 {
        for (i, samples) in times.iter_mut().enumerate() {
            let start = Instant::now();
            let before = count.load(Ordering::SeqCst);
            if i == 0 {
                client.lookup_by_number("123456789").await.unwrap();
            } else {
                client.lookup_for_connection("123456789").await.unwrap();
            }
            assert_eq!(
                resolver.address(id).await.unwrap().as_ref(),
                Some(&expected)
            );
            assert_eq!(count.load(Ordering::SeqCst) - before, 2 - i);
            samples.push(start.elapsed().as_micros());
        }
    }
    for (i, samples) in times.iter_mut().enumerate() {
        samples.sort();
        println!(
            "dial mode={i} p50_us={} max_us={}",
            (samples[4] + samples[5]) / 2,
            samples[9]
        );
    }
    // An older service ignores include=address. Resolve via its normal GET.
    for (number, delay) in [("987654321", 0), ("987654321", 150), ("333222111", 0)] {
        let before = count.load(Ordering::SeqCst);
        client.lookup_for_connection(number).await.unwrap();
        tokio::time::sleep(Duration::from_millis(delay)).await;
        assert_eq!(
            resolver.address(id).await.unwrap().as_ref(),
            Some(&expected)
        );
        assert_eq!(count.load(Ordering::SeqCst) - before, 2);
    }
    let before = count.load(Ordering::SeqCst);
    assert!(client
        .lookup_for_connection("111222333")
        .await
        .unwrap()
        .revoked_at
        .is_some());
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(count.load(Ordering::SeqCst) - before, 1);
    server.abort();
}
