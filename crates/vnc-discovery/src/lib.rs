//! LAN discovery for OraxDesk.
//!
//! Combines mDNS/DNS-SD browsing with a polite active subnet scan and RFB
//! banner fingerprinting to surface every reachable VNC server, plus
//! Wake-on-LAN support. See `PRD/04-discovery.md` for the full specification.
//!
//! The bulk sweep is deliberately stealthy: it reads the 12-byte RFB banner and
//! never writes anything back. Only the on-demand [`Discovery::deep_probe`]
//! completes the version handshake to read the security-type list, and it
//! closes before authenticating.
//!
//! RDP servers are found the same way, by an X.224 negotiation on 3389 that
//! writes nineteen bytes and reads the answer (PRDRDP/08 §4). **Nothing here
//! authenticates, for either protocol.** The RDP probe never sends an MCS
//! Connect Initial, so no client name, no capability set and no credential
//! ever leaves this process, and the promise is held by the dependency graph
//! as well as by this comment: this crate depends on `rdp-pdu` for the wire
//! format and on none of the crates that know how to authenticate
//! (PRDRDP/00 R44).

#![forbid(unsafe_code)]

mod banner;
mod dnsmsg;
mod error;
pub mod filter;
mod mdns;
mod msrpc;
mod netbios;
mod probe;
mod rdpnego;
mod registry;
pub mod resolve;
mod scan;
mod subnet;
mod tlsname;
mod types;
mod wol;

pub use banner::{parse_banner, server_label, Banner};
pub use error::{Error, Result};
pub use filter::{
    address_rank, classify, is_listable, pick_best_address, rank_addresses, AddressVerdict,
    LocalNetwork,
};
pub use rdpnego::{caps_from_confirm, MAX_NEGO_READ};
pub use registry::HostRegistry;
pub use resolve::{
    looks_like_a_windows_computer_name, resolve_host, NameSource, Resolved, RESOLVE_BUDGET,
};
pub use subnet::{local_subnets, HostIter, Subnet, MIN_SCAN_PREFIX};
pub use types::{
    DiscoveredHost, DiscoveryEvent, DiscoverySource, RdpCaps, RdpServerKind, ScanOptions,
};
pub use wol::{magic_packet, parse_mac, wake_and_wait, wake_on_lan};

/// Which protocol a discovered row's port speaks, re-exported so a caller
/// naming [`DiscoveredHost::protocol`] needs no second dependency line.
pub use remote_core::ProtocolKind;

use std::net::SocketAddr;
use tokio::sync::mpsc::Sender;
use tokio_util::sync::CancellationToken;

/// Entry point for discovery operations.
///
/// Construct with [`Discovery::new`], then drive mDNS browsing and subnet
/// scanning; both stream [`DiscoveryEvent`]s over a caller-supplied channel and
/// stop when the [`CancellationToken`] fires.
pub struct Discovery;

impl Discovery {
    /// Create a new discovery handle.
    pub fn new() -> Self {
        Discovery
    }

    /// Continuous mDNS browse. Events stream out until `cancel` is cancelled.
    pub fn browse_mdns(&self, tx: Sender<DiscoveryEvent>, cancel: CancellationToken) {
        mdns::browse_mdns(tx, cancel);
    }

    /// One-shot polite subnet scan. Returns the number of hosts found.
    pub async fn scan_subnet(
        &self,
        opts: ScanOptions,
        tx: Sender<DiscoveryEvent>,
        cancel: CancellationToken,
    ) -> Result<u32> {
        scan::scan_subnet(opts, tx, cancel).await
    }

    /// Deep probe: complete the version handshake, read the security-type list,
    /// then close **without** authenticating.
    pub async fn deep_probe(addr: SocketAddr) -> Result<Vec<u8>> {
        probe::deep_probe(addr).await
    }

    /// Deep probe an RDP host: what the sweep learned, plus whether NLA is
    /// required. Two X.224 exchanges, no credential, no MCS.
    pub async fn rdp_deep_probe(addr: SocketAddr) -> Result<RdpCaps> {
        probe::rdp_deep_probe(addr).await
    }

    /// One X.224 negotiation with `addr`, the bulk sweep's RDP probe.
    pub async fn rdp_fingerprint(
        addr: SocketAddr,
        connect_timeout: std::time::Duration,
    ) -> Option<RdpCaps> {
        probe::rdp_fingerprint(addr, connect_timeout).await
    }
}

impl Default for Discovery {
    fn default() -> Self {
        Discovery::new()
    }
}
