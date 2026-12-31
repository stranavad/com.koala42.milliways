//! Passwords and sync pairing keys, in the macOS Keychain or the Linux Secret Service.
//!
//! Everything here blocks, possibly while the system asks the user to unlock the
//! keychain, so call it from a background thread. An error means that the keychain
//! cannot be used; a missing entry is `Ok(None)`.

use std::fs::{self, File};
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow, ensure};
use keyring_core::{CredentialStore, Entry, Error};
use zeroize::Zeroizing;

use crate::core::hosts::{HostStore, newer_than};

const SERVICE: &str = "milliways";
/// From when the app was called Terminus. Still read, and removed along with the new entry.
const OLD_SERVICE: &str = "terminus";

pub type PairingKey = Zeroizing<[u8; 32]>;

type OpenStore = dyn Fn() -> keyring_core::Result<Arc<CredentialStore>> + Send + Sync;

#[derive(Clone)]
pub struct Vault {
    hosts: HostStore,
    /// Opened for each use, so that a Secret Service started later is found.
    open: Arc<OpenStore>,
}

fn system_store() -> keyring_core::Result<Arc<CredentialStore>> {
    #[cfg(target_os = "macos")]
    let store = apple_native_keyring_store::keychain::Store::new()?;
    #[cfg(target_os = "linux")]
    let store = zbus_secret_service_keyring_store::Store::new()?;
    Ok(store)
}

impl Vault {
    pub fn new(hosts: HostStore) -> Self {
        Self::with_store(hosts, system_store)
    }

    pub fn with_store(
        hosts: HostStore,
        open: impl Fn() -> keyring_core::Result<Arc<CredentialStore>> + Send + Sync + 'static,
    ) -> Self {
        Self { hosts, open: Arc::new(open) }
    }

    pub fn hosts(&self) -> &HostStore {
        &self.hosts
    }

    pub fn password(&self, host_id: &str) -> Result<Option<Zeroizing<String>>> {
        let Some(mut bytes) = self.read(&password_account(host_id))? else { return Ok(None) };
        let password = String::from_utf8(std::mem::take(&mut *bytes))
            .map_err(|_| anyhow!("the saved password is not valid text"))?;
        Ok(Some(Zeroizing::new(password)))
    }

    /// Saves the password of a saved host and records when it changed.
    pub fn set_password(&self, host_id: &str, password: &str) -> Result<()> {
        let _lock = self.lock_passwords()?;
        let known = self.hosts.load()?.hosts.iter().any(|h| h.id == host_id && !h.deleted);
        ensure!(known, "this host is not saved");
        self.write_password(host_id, password)?;
        self.stamp(host_id, true)
    }

    /// Forgets the password on this computer only; sync brings it back if the other has it.
    pub fn delete_password(&self, host_id: &str) -> Result<()> {
        let _lock = self.lock_passwords()?;
        self.remove_password(host_id)?;
        self.stamp(host_id, false)
    }

    pub fn pairing_key(&self, device_id: &str) -> Result<Option<PairingKey>> {
        let Some(bytes) = self.read(&pairing_account(device_id))? else { return Ok(None) };
        let key = bytes.as_slice().try_into().context("the saved pairing key is damaged")?;
        Ok(Some(Zeroizing::new(key)))
    }

    pub fn set_pairing_key(&self, device_id: &str, key: &PairingKey) -> Result<()> {
        self.write(&pairing_account(device_id), key.as_slice())
    }

    #[cfg(test)]
    pub fn delete_pairing_key(&self, device_id: &str) -> Result<()> {
        self.remove(&pairing_account(device_id))
    }

    /// Held while a password and its time change together. Apart from the lock of the
    /// host list, which must not wait for a keychain dialog.
    pub(crate) fn lock_passwords(&self) -> Result<File> {
        let path = self.hosts.dir().join("passwords.lock");
        let locking = || format!("locking {}", path.display());
        fs::create_dir_all(self.hosts.dir()).with_context(locking)?;
        let file = File::create(&path).with_context(locking)?;
        file.lock().with_context(locking)?;
        Ok(file)
    }

    /// Leaves `password_updated_at` to the caller, who holds the lock.
    pub(crate) fn write_password(&self, host_id: &str, password: &str) -> Result<()> {
        self.write(&password_account(host_id), password.as_bytes())
    }

    /// Leaves `password_updated_at` to the caller, who holds the lock.
    pub(crate) fn remove_password(&self, host_id: &str) -> Result<()> {
        self.remove(&password_account(host_id))
    }

    fn stamp(&self, host_id: &str, present: bool) -> Result<()> {
        self.hosts.update(|data| {
            if let Some(host) = data.hosts.iter_mut().find(|h| h.id == host_id) {
                host.password_updated_at = present.then(|| newer_than(host.password_updated_at));
            }
        })
    }

    fn entry(&self, service: &str, account: &str) -> Result<Entry> {
        let store = (self.open)().context("no keychain available")?;
        store.build(service, account, None).context("no keychain available")
    }

    fn read(&self, account: &str) -> Result<Option<Zeroizing<Vec<u8>>>> {
        for service in [SERVICE, OLD_SERVICE] {
            match self.entry(service, account)?.get_secret() {
                Ok(secret) => return Ok(Some(Zeroizing::new(secret))),
                Err(Error::NoEntry) => {}
                Err(e) => return Err(e).context("reading from the keychain"),
            }
        }
        Ok(None)
    }

    fn write(&self, account: &str, secret: &[u8]) -> Result<()> {
        self.entry(SERVICE, account)?.set_secret(secret).context("saving to the keychain")
    }

    fn remove(&self, account: &str) -> Result<()> {
        // The old one first: if that fails, it does not come back in place of the new one.
        for service in [OLD_SERVICE, SERVICE] {
            match self.entry(service, account)?.delete_credential() {
                Ok(()) | Err(Error::NoEntry) => {}
                Err(e) => return Err(e).context("deleting from the keychain"),
            }
        }
        Ok(())
    }
}

fn password_account(host_id: &str) -> String {
    format!("password:{host_id}")
}

fn pairing_account(device_id: &str) -> String {
    format!("pairing:{device_id}")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::core::hosts::Host;

    /// Files in a temporary directory, removed when dropped, and secrets in memory.
    pub(crate) struct TestVault {
        pub vault: Vault,
        dir: std::path::PathBuf,
    }

    impl TestVault {
        pub fn new() -> Self {
            let store = keyring_core::mock::Store::new().unwrap();
            Self::with_store(move || Ok(store.clone()))
        }

        pub fn without_keychain() -> Self {
            Self::with_store(|| Err(Error::NoStorageAccess("no service".into())))
        }

        fn with_store(
            open: impl Fn() -> keyring_core::Result<Arc<CredentialStore>> + Send + Sync + 'static,
        ) -> Self {
            let dir = std::env::temp_dir().join(format!("milliways-{}", uuid::Uuid::new_v4()));
            Self { vault: Vault::with_store(HostStore::new(dir.join("hosts.json")), open), dir }
        }
    }

    impl std::ops::Deref for TestVault {
        type Target = Vault;

        fn deref(&self) -> &Vault {
            &self.vault
        }
    }

    impl Drop for TestVault {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn stamp(vault: &Vault) -> Option<u64> {
        vault.hosts().load().unwrap().hosts[0].password_updated_at
    }

    #[test]
    fn password_and_its_time_change_together() {
        let vault = TestVault::new();
        assert!(vault.set_password("unknown", "x").is_err());

        let host = vault.hosts().save_host(Host::default()).unwrap();
        assert!(vault.password(&host.id).unwrap().is_none());
        vault.set_password(&host.id, "one").unwrap();
        let first = stamp(&vault).unwrap();
        vault.set_password(&host.id, "two").unwrap();
        assert_eq!(vault.password(&host.id).unwrap().unwrap().as_str(), "two");
        assert!(stamp(&vault).unwrap() > first);

        // An editor still holding the old record does not reset the time.
        vault.hosts().save_host(host.clone()).unwrap();
        assert!(stamp(&vault).is_some());

        vault.delete_password(&host.id).unwrap();
        vault.delete_password(&host.id).unwrap();
        assert!(vault.password(&host.id).unwrap().is_none());
        assert_eq!(stamp(&vault), None);
    }

    #[test]
    fn finds_passwords_saved_by_terminus() {
        let vault = TestVault::new();
        let host = vault.hosts().save_host(Host::default()).unwrap();
        let password = || vault.password(&host.id).unwrap().map(|p| p.to_string());
        let old = vault.entry(OLD_SERVICE, &password_account(&host.id)).unwrap();
        old.set_secret(b"old").unwrap();
        assert_eq!(password().as_deref(), Some("old"));
        vault.set_password(&host.id, "new").unwrap();
        assert_eq!(password().as_deref(), Some("new"));
        vault.delete_password(&host.id).unwrap();
        assert_eq!(password(), None);
    }

    #[test]
    fn missing_keychain_is_an_error() {
        let vault = TestVault::without_keychain();
        let host = vault.hosts().save_host(Host::default()).unwrap();
        assert!(vault.password(&host.id).is_err());
        assert!(vault.set_password(&host.id, "x").is_err());
        assert_eq!(stamp(&vault), None);
    }

    #[test]
    fn keeps_pairing_keys_per_device() {
        let vault = TestVault::new();
        let key = Zeroizing::new([7; 32]);
        vault.set_pairing_key("a", &key).unwrap();
        assert_eq!(vault.pairing_key("a").unwrap(), Some(key));
        assert_eq!(vault.pairing_key("b").unwrap(), None);
        vault.delete_pairing_key("a").unwrap();
        assert_eq!(vault.pairing_key("a").unwrap(), None);
    }
}
