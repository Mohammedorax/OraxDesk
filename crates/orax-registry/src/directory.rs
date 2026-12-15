//! The device directory, as iroh's address lookup.
//!
//! iroh already knows how to find a machine by its id alone: the address
//! directory. Today that directory is n0's, and a machine publishes its
//! address there whether or not it wants to.
//!
//! This is the same thing pointed at a registry the deployment controls. It
//! changes WHERE the address is published and nothing else: the transport is
//! still iroh's QUIC with its own hole punching, the authorisation is still
//! the machine's own access file, and no media passes through here.
//!
//! Two things follow, and both are the point:
//!
//!   * A deployment does not depend on somebody else's directory to find its
//!     own machines, and a machine that has left that directory can still be
//!     reached.
//!   * A directory outage cannot interrupt a session. The directory is
//!     consulted when a connection is BEING MADE, never while one is running,
//!     and a running session is a QUIC connection that does not pass through
//!     it at all.
//!
//! It is additive on purpose. A deployment with no registry configured
//! publishes and resolves exactly as it did before, through n0.

use iroh::{
    address_lookup::{AddressLookup, EndpointData, EndpointInfo, Error, Item},
    EndpointAddr, EndpointId,
};
use n0_future::boxed::BoxStream;

use crate::{Client, DeviceKeys, Error as RegistryError};
use std::{future::Future, time::Duration};
use tokio::sync::watch;

// Cloudflare expires the address after 60 minutes. iroh's own pkarr
// republisher does not refresh other AddressLookup implementations.
const RENEW_AFTER: Duration = Duration::from_secs(20 * 60);
const FIRST_RETRY: Duration = Duration::from_secs(5);
const MAX_RETRY: Duration = Duration::from_secs(5 * 60);

async fn maintain_address<F, Fut>(
    mut rx: watch::Receiver<EndpointAddr>,
    mut publish: F,
    renew_after: Duration,
    first_retry: Duration,
) where
    F: FnMut(EndpointAddr) -> Fut,
    Fut: Future<Output = Result<(), RegistryError>>,
{
    let mut retry = first_retry;
    loop {
        if rx.has_changed().is_err() {
            return;
        }
        let address = rx.borrow_and_update().clone();
        // At most one signed write in flight. A newer address supersedes any
        // pending renewal, and dropping the publisher stops the timer.
        let delay = match publish(address).await {
            Ok(()) => {
                retry = first_retry;
                renew_after
            }
            Err(error) => {
                let delay = match error {
                    RegistryError::Api {
                        status: 401 | 403, ..
                    } => renew_after,
                    RegistryError::Api { status: 429, .. } => MAX_RETRY,
                    _ => retry,
                };
                retry = (retry * 2).min(MAX_RETRY);
                tracing::warn!(
                    retry_secs = delay.as_secs(),
                    "could not publish registry address"
                );
                delay
            }
        };
        tokio::select! {
            changed = rx.changed() => {
                if changed.is_err() {
                    return;
                }
                retry = first_retry;
            }
            _ = tokio::time::sleep(delay) => {}
        }
    }
}

/// Where an address came from, in the provenance string iroh records.
const PROVENANCE: &str = "deskvnc-registry";

/// The directory, as iroh's address lookup.
///
/// The client is shared: it owns the connection pool, and a directory that
/// opened a new connection per lookup would cost more than the lookup it
/// exists to make cheap.
pub struct Directory {
    client: Client,
    keys: Option<DeviceKeys>,
    updates: std::sync::Mutex<Option<tokio::sync::watch::Sender<EndpointAddr>>>,
}

impl std::fmt::Debug for Directory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Directory")
            .field("publishes", &self.keys.is_some())
            .finish()
    }
}

impl Directory {
    /// A directory that only reads, for a helper that finds a machine.
    pub fn reader(client: Client) -> Self {
        Self {
            client,
            keys: None,
            updates: Default::default(),
        }
    }

    /// A directory that publishes as well, for a machine that wants to be
    /// found.
    pub fn publisher(client: Client, keys: DeviceKeys) -> Self {
        Self {
            client,
            keys: Some(keys),
            updates: Default::default(),
        }
    }

    /// The address of a device, as the registry has it.
    pub async fn address(&self, id: EndpointId) -> Result<Option<EndpointAddr>, RegistryError> {
        self.client.resolve_dial(&id.to_string()).await
    }
}

impl AddressLookup for Directory {
    /// Publish this endpoint's address, so a helper can find it by id.
    ///
    /// iroh calls this whenever the address changes, and it cannot wait for
    /// the answer, so the work happens in its own task. A failure is logged
    /// and dropped: a machine that cannot publish is a machine that cannot be
    /// found by id, which is a degraded path and not a broken session.
    fn publish(&self, data: &EndpointData) {
        let Some(keys) = self.keys.clone() else {
            return;
        };
        let client = self.client.clone();
        let id = EndpointId::from(keys.identity.public());
        let addrs: std::collections::BTreeSet<_> = data.addrs().cloned().collect();
        let address = EndpointAddr { id, addrs };
        // Publish immediately on startup. During network churn retain only the
        // latest pending address, with at most one write in flight per endpoint.
        let mut updates = self.updates.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tx) = updates.as_ref() {
            if !tx.is_closed() && *tx.borrow() == address {
                return;
            }
            if tx.send(address.clone()).is_ok() {
                return;
            }
        }
        let (tx, rx) = watch::channel(address);
        *updates = Some(tx);
        tokio::spawn(maintain_address(
            rx,
            move |address| {
                let client = client.clone();
                let keys = keys.clone();
                async move { client.publish_address(&keys, &address).await }
            },
            RENEW_AFTER,
            FIRST_RETRY,
        ));
    }

    /// Resolve a device id to the address it published.
    ///
    /// One item, or none. A device that has not published, or whose address
    /// has gone stale, resolves to nothing, and the caller falls back to
    /// whatever else it knows.
    fn resolve(&self, endpoint_id: EndpointId) -> Option<BoxStream<Result<Item, Error>>> {
        let client = self.client.clone();
        let stream = n0_future::stream::once_future(async move {
            let resolved = client.resolve_dial(&endpoint_id.to_string()).await;
            if std::env::var("ORAXDESK_DIAL_TRACE").as_deref() == Ok("1") {
                let state = match &resolved {
                    Ok(Some(_)) => "present",
                    Ok(None) => "absent",
                    Err(_) => "error",
                };
                eprintln!("directory_result state={state}");
            }
            match resolved {
                Ok(Some(address)) => {
                    let info: EndpointInfo = address.into();
                    Ok(Item::new(info, PROVENANCE, None))
                }
                // A device that is not in the directory is not an error: it is
                // the ordinary answer for a machine that has not published,
                // and the caller falls back to another source.
                Ok(None) => Err(Error::from_err(
                    PROVENANCE,
                    std::io::Error::other("the device has not published an address"),
                )),
                Err(error) => Err(Error::from_err(
                    PROVENANCE,
                    std::io::Error::other(error.to_string()),
                )),
            }
        });
        Some(Box::pin(stream))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn refreshes_unchanged_address_retries_and_stops_with_endpoint() {
        let address = EndpointAddr::new(iroh::SecretKey::generate().public());
        let changed = address
            .clone()
            .with_ip_addr("192.0.2.2:7000".parse().unwrap());
        let (tx, rx) = watch::channel(address.clone());
        let (writes, mut sent) = tokio::sync::mpsc::unbounded_channel();
        let mut fail = true;
        let task = tokio::spawn(maintain_address(
            rx,
            move |value| {
                writes.send(value).unwrap();
                std::future::ready(if std::mem::take(&mut fail) {
                    Err(RegistryError::Client("temporary".into()))
                } else {
                    Ok(())
                })
            },
            Duration::from_millis(50),
            Duration::from_millis(5),
        ));
        tokio::time::timeout(Duration::from_secs(3), async {
            // Initial attempt, retry after a transient failure, scheduled renewal.
            for _ in 0..3 {
                assert_eq!(sent.recv().await.unwrap(), address);
            }
            tx.send(changed.clone()).unwrap();
            while sent.recv().await.unwrap() != changed {}
            assert_eq!(sent.recv().await.unwrap(), changed);
            drop(tx);
            task.await.unwrap();
            assert!(sent.recv().await.is_none());
        })
        .await
        .expect("address publisher did not recover or stop");
    }
}
