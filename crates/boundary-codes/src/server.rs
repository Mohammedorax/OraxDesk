//! A bounded, temporary invitation directory. Deploy behind trusted HTTPS.
//!
//! The per-IP rate limit follows the CLIENT through a reverse proxy (see
//! [`client_ip`]). Only loopback is trusted by default; set
//! `BOUNDARY_TRUSTED_PROXIES` to a comma-separated allowlist when the proxy is
//! on another private host.
use crate::{Issued, Lookup, Register, Revoke, normalize_code};
use axum::{
    Json, Router,
    extract::{ConnectInfo, DefaultBodyLimit, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::Response,
    routing::post,
};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

struct Entry {
    invitation: String,
    revoke: String,
    deadline: Instant,
}
#[derive(Default)]
struct Store {
    entries: HashMap<String, Entry>,
    rates: HashMap<IpAddr, (Instant, u32)>,
    total: Option<(Instant, u32)>,
}
#[derive(Clone)]
pub struct Service {
    store: Arc<Mutex<Store>>,
    /// Only these direct peers may supply X-Forwarded-For. Loopback is the
    /// safe default for a same-host reverse proxy; LAN proxies must opt in.
    trusted_proxies: Vec<IpAddr>,
}
impl Default for Service {
    fn default() -> Self {
        Self {
            store: Arc::new(Mutex::new(Store::default())),
            trusted_proxies: vec![
                IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
            ],
        }
    }
}
impl Service {
    pub fn with_trusted_proxies(mut self, proxies: Vec<IpAddr>) -> Self {
        self.trusted_proxies = proxies;
        self
    }
    pub fn router(self) -> Router {
        let weak = Arc::downgrade(&self.store);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(30)).await;
                let Some(store) = weak.upgrade() else {
                    break;
                };
                if let Ok(mut store) = store.lock() {
                    store
                        .entries
                        .retain(|_, entry| entry.deadline > Instant::now());
                }
            }
        });
        Router::new()
            .route("/v1/register", post(register))
            .route("/v1/resolve", post(resolve))
            .route("/v1/revoke", post(revoke))
            .layer(DefaultBodyLimit::max(20000))
            .layer(middleware::from_fn_with_state(self.clone(), limit))
            .with_state(self)
    }
}
/// The address the limiter counts under.
///
/// Behind an explicitly trusted reverse proxy every client shares the proxy's
/// TCP address, so the first `X-Forwarded-For` hop is used. A direct peer that
/// is not on the allowlist can never choose its limiter key by sending the
/// header; private LAN peers are not trusted merely for being private.
fn client_ip(
    peer: SocketAddr,
    request: &axum::extract::Request,
    trusted_proxies: &[IpAddr],
) -> IpAddr {
    let direct = peer.ip();
    if !trusted_proxies.contains(&direct) {
        return direct;
    }
    request
        .headers()
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(direct)
}

async fn limit(
    State(service): State<Service>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: axum::extract::Request,
    next: Next,
) -> Result<Response, StatusCode> {
    // Resolved before the request is moved on: behind a proxy the per-IP
    // budget must count the CLIENT, not the proxy.
    let client = client_ip(peer, &request, &service.trusted_proxies);
    {
        let mut store = service
            .store
            .lock()
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let now = Instant::now();
        store.entries.retain(|_, entry| entry.deadline > now);
        store
            .rates
            .retain(|_, (start, _)| now.duration_since(*start) < Duration::from_secs(60));
        if store
            .total
            .is_none_or(|(start, _)| now.duration_since(start) >= Duration::from_secs(60))
        {
            store.total = Some((now, 0));
        }
        let total = &mut store.total.as_mut().unwrap().1;
        if *total >= 120 {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        *total += 1;
        let (_, count) = store.rates.entry(client).or_insert((now, 0));
        if *count >= 20 {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        *count += 1;
    }
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    Ok(response)
}
fn random() -> Result<[u8; 32], StatusCode> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(bytes)
}
fn digits() -> Result<String, StatusCode> {
    let mut code = String::new();
    while code.len() < 12 {
        for byte in random()? {
            if byte < 250 {
                code.push(char::from(b'0' + byte % 10));
            }
            if code.len() == 12 {
                break;
            }
        }
    }
    Ok(code)
}
async fn register(
    State(service): State<Service>,
    Json(body): Json<Register>,
) -> Result<Json<Issued>, StatusCode> {
    let invitation = boundary_session::Invitation::decode(&body.invitation)
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .as_secs();
    let duration = Duration::from_secs(invitation.expires.saturating_sub(now).min(600));
    let mut store = service
        .store
        .lock()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if store.entries.len() >= 1024 {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let code = loop {
        let code = digits()?;
        if !store.entries.contains_key(&code) {
            break code;
        }
    };
    let revoke: String = random()?.iter().map(|byte| format!("{byte:02x}")).collect();
    store.entries.insert(
        code.clone(),
        Entry {
            invitation: body.invitation,
            revoke: revoke.clone(),
            deadline: Instant::now() + duration,
        },
    );
    Ok(Json(Issued { code, revoke }))
}
async fn resolve(
    State(service): State<Service>,
    Json(body): Json<Lookup>,
) -> Result<Json<Register>, StatusCode> {
    let code = normalize_code(&body.code).map_err(|_| StatusCode::BAD_REQUEST)?;
    let mut store = service
        .store
        .lock()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let entry = store.entries.remove(&code).ok_or(StatusCode::NOT_FOUND)?;
    if entry.deadline <= Instant::now() {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(Json(Register {
        invitation: entry.invitation,
    }))
}
async fn revoke(
    State(service): State<Service>,
    Json(body): Json<Revoke>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    if body.token.len() != 64 {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut store = service
        .store
        .lock()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    store.entries.retain(|_, entry| entry.revoke != body.token);
    Ok(Json(serde_json::json!({"ok": true})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Client;
    use boundary_session::{Approval, Desktop, Event, Frame, HostOptions, Input, Session};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn request_with_forwarded(value: &str) -> axum::extract::Request {
        axum::extract::Request::builder()
            .header("x-forwarded-for", value)
            .body(())
            .unwrap()
    }

    #[test]
    fn forwarded_ip_is_honored_only_for_an_explicitly_trusted_proxy() {
        let loopback: SocketAddr = "127.0.0.1:1234".parse().unwrap();
        let lan: SocketAddr = "192.168.1.10:1234".parse().unwrap();
        let request = request_with_forwarded("203.0.113.7");
        let defaults = Service::default();
        assert_eq!(
            client_ip(loopback, &request, &defaults.trusted_proxies),
            "203.0.113.7".parse::<IpAddr>().unwrap()
        );
        assert_eq!(
            client_ip(lan, &request, &defaults.trusted_proxies),
            lan.ip()
        );
        let trusted =
            Service::default().with_trusted_proxies(vec!["192.168.1.10".parse().unwrap()]);
        assert_eq!(
            client_ip(lan, &request, &trusted.trusted_proxies),
            "203.0.113.7".parse::<IpAddr>().unwrap()
        );
    }

    struct Fake(Arc<AtomicUsize>);
    impl Desktop for Fake {
        fn capture(&mut self) -> anyhow::Result<Frame> {
            self.store.fetch_add(1, Ordering::SeqCst);
            Ok(Frame {
                captured_ms: None,
                width: 1,
                height: 1,
                rgba: vec![1, 2, 3, 255],
            })
        }
        fn input(&mut self, _: Input) -> anyhow::Result<()> {
            Ok(())
        }
        fn release(&mut self) {}
    }
    fn options() -> HostOptions {
        HostOptions {
            relay: false,
            relay_url: None,
            bind_ip: None,
            directory: None,
        }
    }
    async fn ticket() -> (Session, String, Arc<AtomicUsize>) {
        let captures = Arc::new(AtomicUsize::new(0));
        let probe = captures.clone();
        let mut host = boundary_session::host(options(), move || Ok(Box::new(Fake(probe))));
        loop {
            match event(&mut host).await {
                Event::Invitation(ticket) => return (host, ticket, captures),
                Event::Finished(result) => panic!("Host stopped: {result:?}"),
                _ => {}
            }
        }
    }
    async fn event(session: &mut Session) -> Event {
        tokio::time::timeout(Duration::from_secs(5), session.events.recv())
            .await
            .unwrap()
            .unwrap()
    }
    async fn start() -> (Service, Client, tokio::task::JoinHandle<()>) {
        let service = Service::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = Client::new(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let router = service.clone().router();
        let task = tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        (service, client, task)
    }
    #[tokio::test]
    async fn numeric_lookup_connects_only_after_host_consent_and_is_single_use() {
        let (_, client, task) = start().await;
        let (mut host, ticket, captures) = ticket().await;
        let lease = client.register(ticket).await.unwrap();
        let resolved = client.resolve(&lease.display()).await.unwrap();
        assert!(client.resolve(&lease.code).await.is_err());
        let mut viewer = boundary_session::viewer(resolved, "Code test".into(), options());
        loop {
            if let Event::Approval { answer, .. } = event(&mut host).await {
                assert_eq!(captures.load(Ordering::SeqCst), 0);
                answer.send(Approval::View).ok().unwrap();
                break;
            }
        }
        tokio::time::timeout(Duration::from_secs(5), viewer.frames.changed())
            .await
            .unwrap()
            .unwrap();
        // A viewer that takes JPEG gets a LOSSY round trip, and on a 1x1
        // pixel JPEG shifts channels by a step or two. What this asserts is
        // that the right frame arrived, not colour fidelity.
        let rgba = viewer.frames.borrow().as_ref().unwrap().rgba.clone();
        for (got, want) in rgba.iter().zip([1i32, 2, 3, 255]) {
            assert!((*got as i32 - want).abs() <= 2, "got {rgba:?}");
        }
        host.stop();
        viewer.stop();
        task.abort();
    }
    #[tokio::test]
    async fn revoked_and_expired_codes_cannot_resolve() {
        let (service, client, task) = start().await;
        let (_host, ticket, _) = ticket().await;
        let lease = client.register(ticket.clone()).await.unwrap();
        let code = lease.code.clone();
        drop(lease);
        tokio::time::timeout(Duration::from_secs(2), async {
            while service.store.lock().unwrap().entries.contains_key(&code) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(client.resolve(&code).await.is_err());
        let lease = client.register(ticket).await.unwrap();
        service
            .store
            .lock()
            .unwrap()
            .entries
            .get_mut(&lease.code)
            .unwrap()
            .deadline = Instant::now();
        assert!(client.resolve(&lease.code).await.is_err());
        task.abort();
    }
    #[tokio::test]
    async fn guessing_is_rate_limited_and_secrets_are_not_in_urls() {
        let (_, client, task) = start().await;
        for _ in 0..20 {
            assert!(client.resolve("000000000000").await.is_err());
        }
        let response = client
            .http
            .post(client.base.join("v1/resolve").unwrap())
            .json(&Lookup {
                code: "000000000000".into(),
            })
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        task.abort();
    }
}
