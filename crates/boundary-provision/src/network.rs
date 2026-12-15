//! How this computer reaches a helper when it shares: the saved connection
//! mode, kept as `network.json` in the shared data folder so OraxDesk and
//! OraxDesk Support on one computer use the same one.

use anyhow::{Context, Result, ensure};
use boundary_session::HostOptions;
use serde::{Deserialize, Serialize};
use std::{net::IpAddr, path::PathBuf};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "mode", deny_unknown_fields)]
pub enum Profile {
    #[default]
    Automatic,
    Private {
        address: IpAddr,
    },
    Relay {
        url: String,
    },
}
impl Profile {
    /// The options this network profile means.
    ///
    /// The address directory is added on top, and it comes from the
    /// environment rather than from the profile: `ORAX_REGISTRY_URL` is the
    /// same variable the desktop app uses, so a deployment that points its
    /// machines at a registry of its own has this app pointed there too.
    ///
    /// It is added as a READER. A helper looks a machine up in the directory
    /// as well as in n0, so a machine that only ever published to the
    /// deployment's own directory is still findable. A machine that HOSTS
    /// from this app cannot publish there, because the registry key lives in
    /// the desktop app's keychain and not here, and the publish path falls
    /// back to n0 rather than failing.
    pub fn options(&self) -> HostOptions {
        let base = match self {
            Self::Automatic => HostOptions::default(),
            Self::Private { address } => HostOptions {
                relay: false,
                relay_url: None,
                bind_ip: Some(*address),
                directory: None,
            },
            Self::Relay { url } => HostOptions {
                relay: true,
                relay_url: Some(url.clone()),
                bind_ip: None,
                directory: None,
            },
        };
        base.with_directory_from_env(None)
    }
    /// Use the desktop's already-resolved directory only on public profiles.
    pub fn listener_options(
        &self,
        directory: Option<boundary_session::DirectoryOptions>,
    ) -> HostOptions {
        let mut options = self.options();
        options.directory = if options.relay { directory } else { None };
        options
    }

    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Private { address } => ensure!(
                !address.is_unspecified() && !address.is_multicast() && !address.is_loopback(),
                "Choose an address on your private network interface"
            ),
            Self::Relay { url } => boundary_session::validate_relay_url(url)?,
            Self::Automatic => {}
        }
        Ok(())
    }
    /// What can be checked on this computer before saving: the private
    /// address must be one it has.
    pub fn check_local(&self) -> Result<()> {
        self.validate()?;
        if let Self::Private { address } = self {
            let _socket = std::net::UdpSocket::bind((*address, 0)).context(
                "This IP is not available on this device. Connect your private network and check its address",
            )?;
        }
        Ok(())
    }
    pub fn label(&self) -> String {
        match self {
            Self::Automatic => "Automatic connection with relay fallback".into(),
            Self::Private { address } => {
                format!("Private interface {address}. Public relay fallback is off")
            }
            Self::Relay { .. } => "Your compatible relay. No default public relay is added".into(),
        }
    }
}
fn config_path() -> Result<PathBuf> {
    Ok(crate::platform::data_dir()?.join("network.json"))
}
pub fn load() -> Result<Profile> {
    let path = config_path()?;
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Profile::default()),
        Err(error) => return Err(error.into()),
    };
    let profile: Profile = serde_json::from_slice(&bytes)
        .context("Saved network settings are invalid. Choose and save a connection mode again")?;
    profile.validate()?;
    Ok(profile)
}
pub fn save(profile: &Profile) -> Result<()> {
    use std::io::Write;
    profile.validate()?;
    let path = config_path()?;
    let parent = path.parent().context("Invalid settings path")?;
    std::fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(&serde_json::to_vec_pretty(profile)?)?;
    file.as_file().sync_all()?;
    file.persist(path)
        .map_err(|error| anyhow::anyhow!("Could not save network settings: {}", error.error))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listener_respects_relay_and_private_interface() {
        let directory = || {
            Some(boundary_session::DirectoryOptions {
                url: "https://registry.example".into(),
                signing_key: None,
            })
        };
        let relay = Profile::Relay {
            url: "https://relay.example".into(),
        };
        let options = relay.listener_options(directory());
        assert_eq!(options.relay_url.as_deref(), Some("https://relay.example"));
        assert!(options.directory.is_some());
        let address = "100.100.1.2".parse().unwrap();
        let private = Profile::Private { address }.listener_options(directory());
        assert_eq!(private.bind_ip, Some(address));
        assert!(!private.relay && private.directory.is_none());
        let auto = Profile::Automatic.listener_options(directory());
        assert!(auto.relay && auto.relay_url.is_none() && auto.directory.is_some());
    }
    #[test]
    fn private_settings_never_enable_relay() {
        let profile = Profile::Private {
            address: "100.100.1.2".parse().unwrap(),
        };
        let restored: Profile =
            serde_json::from_slice(&serde_json::to_vec(&profile).unwrap()).unwrap();
        assert!(!restored.options().relay);
        assert_eq!(
            restored.options().bind_ip,
            Some("100.100.1.2".parse().unwrap())
        );
        assert!(
            serde_json::from_str::<Profile>(r#"{"mode":"Private","address":"0.0.0.0"}"#)
                .unwrap()
                .validate()
                .is_err()
        );
        assert!(serde_json::from_str::<Profile>(r#"{"mode":"unexpected"}"#).is_err());
    }
}
