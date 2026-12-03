//! The OS keychain seam: entry get/set/delete and an availability probe.
//!
//! Everything here is thin on purpose. What it consolidates is the CHOICE of
//! backend per target (one `Cargo.toml` instead of one per secret-keeping
//! crate) and the definition of "this platform's secure storage is not
//! usable", which must be the same answer for every secret the app keeps —
//! a host password and a registry signing key fall back for the same reasons.
//!
//! `keyring` is re-exported so callers can still name its `Error` in their
//! own signatures without depending on it directly.

#![forbid(unsafe_code)]

pub use keyring;

use keyring::Entry;

/// A named secret store: one `service` (application), many `account`s.
#[derive(Clone, Copy)]
pub struct KeychainStore {
    service: &'static str,
    probe_account: &'static str,
}

impl KeychainStore {
    /// `probe_account` is a name no real entry ever uses; reading it is how
    /// [`KeychainStore::is_available`] asks the store a question it cannot
    /// confuse with real data.
    pub const fn new(service: &'static str, probe_account: &'static str) -> Self {
        Self {
            service,
            probe_account,
        }
    }

    /// `Ok(None)` for "no such entry"; `Err` for "the store did not answer".
    pub fn get(&self, account: &str) -> Result<Option<String>, keyring::Error> {
        match Entry::new(self.service, account)?.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn set(&self, account: &str, secret: &str) -> Result<(), keyring::Error> {
        Entry::new(self.service, account)?.set_password(secret)
    }

    pub fn delete(&self, account: &str) -> Result<(), keyring::Error> {
        match Entry::new(self.service, account)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Cheap availability probe: reading the probe entry. `NoEntry` proves
    /// the store answered; platform/access failures mean "fall back".
    pub fn is_available(&self) -> bool {
        match Entry::new(self.service, self.probe_account) {
            Ok(entry) => match entry.get_password() {
                Ok(_) | Err(keyring::Error::NoEntry) => true,
                Err(e) => !is_unavailable(&e),
            },
            Err(_) => false,
        }
    }
}

/// Errors that mean "this platform's secure storage is not usable" and should
/// trigger a fallback (vs. per-entry errors like [`keyring::Error::NoEntry`]).
pub fn is_unavailable(err: &keyring::Error) -> bool {
    matches!(
        err,
        keyring::Error::PlatformFailure(_) | keyring::Error::NoStorageAccess(_)
    )
}
