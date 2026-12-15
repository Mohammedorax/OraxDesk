//! One-shot handoff from number resolution to the independent iroh resolver.
//! A fresh number lookup is mandatory for every dial, even on a warm connection.
use super::{Client, DeviceRecord, Error};
use iroh::EndpointAddr;
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use tokio::sync::oneshot;

type Response = Result<Option<EndpointAddr>, Error>;
type Routes = HashMap<(String, String), (Instant, oneshot::Receiver<Response>)>;
static ROUTES: LazyLock<Mutex<Routes>> = LazyLock::new(Default::default);
const TTL: Duration = Duration::from_secs(3);
const LIMIT: usize = 32;

impl Client {
    pub async fn lookup_for_connection(&self, number: &str) -> Result<DeviceRecord, Error> {
        let digits: String = number.chars().filter(char::is_ascii_digit).collect();
        let mut value = self
            .call_get(&format!("/v1/devices/by-number/{digits}?include=address"))
            .await?;
        let address = value.get_mut("address").map(serde_json::Value::take);
        let record: DeviceRecord =
            serde_json::from_value(value).map_err(|e| Error::Decode(e.to_string()))?;
        let id = &record.id;
        if record.revoked_at.is_some() {
            self.take_route(id);
            return Ok(record);
        }
        if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(record);
        }
        let Some(sender) = self.reserve_route(id) else {
            return Ok(record);
        };
        if let Some(route) = address.and_then(|v| serde_json::from_value::<EndpointAddr>(v).ok()) {
            if route.id.to_string() == *id && !route.addrs.is_empty() {
                let _ = sender.send(Ok(Some(route)));
                return Ok(record);
            }
        }
        // A late reply belongs only to the attempt which started the GET.
        // Never write it back into a slot a later attempt may have replaced.
        let client = self.clone();
        let id = id.clone();
        tokio::spawn(async move {
            let _ = sender.send(client.lookup_address(&id).await);
        });
        Ok(record)
    }

    fn reserve_route(&self, id: &str) -> Option<oneshot::Sender<Response>> {
        let mut routes = ROUTES.lock().unwrap_or_else(|e| e.into_inner());
        routes.retain(|_, (when, _)| when.elapsed() < TTL);
        let key = (self.origin.clone(), id.to_owned());
        if routes.len() >= LIMIT && !routes.contains_key(&key) {
            return None;
        }
        let (tx, rx) = oneshot::channel();
        routes.insert(key, (Instant::now(), rx));
        Some(tx)
    }

    fn take_route(&self, id: &str) -> Option<oneshot::Receiver<Response>> {
        ROUTES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&(self.origin.clone(), id.to_owned()))
            .filter(|(when, _)| when.elapsed() < TTL)
            .map(|(_, route)| route)
    }

    /// Seed the first QUIC flight with all matching paths, not just the
    /// fastest directory's relay. Never issue a request or wait unboundedly.
    /// Leave the same response for iroh's background directory lookup.
    pub async fn initial_route(
        &self,
        peer: iroh::EndpointId,
        budget: Duration,
    ) -> Option<EndpointAddr> {
        let key = (self.origin.clone(), peer.to_string());
        let (when, mut rx) = ROUTES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key)?;
        let remaining = TTL.checked_sub(when.elapsed())?;
        let result = match tokio::time::timeout(remaining.min(budget), &mut rx).await {
            Ok(Ok(response)) => {
                let hint = match &response {
                    Ok(Some(addr)) if addr.id == peer && !addr.addrs.is_empty() => {
                        Some(addr.clone())
                    }
                    _ => None,
                };
                let (tx, ready) = oneshot::channel();
                let _ = tx.send(response);
                rx = ready;
                hint
            }
            Ok(Err(_)) => return None,
            Err(_) => None,
        };
        let mut routes = ROUTES.lock().unwrap_or_else(|e| e.into_inner());
        if when.elapsed() >= TTL || routes.contains_key(&key) {
            return None;
        }
        if routes.len() < LIMIT {
            routes.insert(key, (when, rx));
        }
        result
    }

    pub(super) async fn resolve_dial(&self, id: &str) -> Result<Option<EndpointAddr>, Error> {
        if let Some(route) = self.take_route(id) {
            if let Ok(result) = route.await {
                return result;
            }
        }
        self.lookup_address(id).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn initial_route_does_not_lose_slow_responses_or_accept_another_identity() {
        let client = Client::new("https://dial.test").unwrap();
        let peer = iroh::SecretKey::from_bytes(&[17; 32]).public();
        let id = peer.to_string();
        let sender = client.reserve_route(&id).unwrap();
        assert!(client
            .initial_route(peer, Duration::from_millis(5))
            .await
            .is_none());
        let address = EndpointAddr::new(peer).with_ip_addr("192.0.2.10:4010".parse().unwrap());
        sender.send(Ok(Some(address.clone()))).unwrap();
        assert_eq!(
            client.initial_route(peer, Duration::from_millis(5)).await,
            Some(address.clone())
        );
        assert_eq!(client.resolve_dial(&id).await.unwrap(), Some(address));
        let wrong = EndpointAddr::new(iroh::SecretKey::from_bytes(&[18; 32]).public())
            .with_ip_addr("192.0.2.11:4010".parse().unwrap());
        client
            .reserve_route(&id)
            .unwrap()
            .send(Ok(Some(wrong)))
            .unwrap();
        assert!(client
            .initial_route(peer, Duration::from_millis(5))
            .await
            .is_none());
    }

    #[test]
    fn route_is_single_use_scoped_and_expires() {
        let a = Client::new("https://one.test").unwrap();
        let b = Client::new("https://two.test").unwrap();
        let route = EndpointAddr::new(iroh::SecretKey::from_bytes(&[9; 32]).public())
            .with_ip_addr("192.0.2.4:4010".parse().unwrap());
        let id = route.id.to_string();
        let old = a.reserve_route(&id).unwrap();
        let latest = a.reserve_route(&id).unwrap();
        assert!(old.send(Ok(None)).is_err());
        assert!(b.take_route(&id).is_none());
        latest.send(Ok(Some(route))).unwrap();
        assert!(a
            .take_route(&id)
            .unwrap()
            .try_recv()
            .unwrap()
            .unwrap()
            .is_some());
        assert!(a.take_route(&id).is_none());
        let _expired = a.reserve_route(&id).unwrap();
        ROUTES
            .lock()
            .unwrap()
            .get_mut(&(a.origin.clone(), id.clone()))
            .unwrap()
            .0 -= TTL;
        assert!(a.take_route(&id).is_none());
    }
}
