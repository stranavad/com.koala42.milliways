//! What all windows and connections share. Also the only way to the user's files, programs and
//! accounts, so that tests can put something else in their place.

use std::path::{Path, PathBuf};

use anyhow::Context as _;

use crate::core::gcloud::Gcloud;
use crate::core::hosts::HostStore;
use crate::core::secrets::Vault;
use crate::core::ssh;
use crate::core::storage::adopt_old_files;
use crate::core::tailscale::{Cli, ExitNodes};

pub struct Services {
    pub store: HostStore,
    pub vault: Vault,
    pub tailscale: Cli,
    pub exit_nodes: ExitNodes,
    pub gcloud: Gcloud,
    /// Used instead of `~/.ssh/config`, if any.
    pub ssh_config: Option<PathBuf>,
    /// Where the files of this computer are shown first.
    pub home: PathBuf,
    /// Holds copies of server files that are open in other programs.
    pub opened: PathBuf,
}

impl Services {
    /// Those of the user.
    pub fn open_default() -> anyhow::Result<Self> {
        let store = HostStore::open_default()?;
        adopt_old_files(store.dir())?;
        let tailscale = Cli::find();
        let home = std::env::home_dir().context("this computer has no home folder for you")?;
        Ok(Self {
            vault: Vault::new(store.clone()),
            exit_nodes: ExitNodes::new(tailscale.clone(), store.dir()),
            tailscale,
            store,
            gcloud: Gcloud::find(),
            ssh_config: None,
            opened: cache(&home).join("milliways/opened"),
            home,
        })
    }
}

/// Where programs keep what they can do without.
fn cache(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        return home.join("Library/Caches");
    }
    let set = std::env::var_os("XDG_CACHE_HOME").filter(|dir| !dir.is_empty());
    set.map_or_else(|| home.join(".cache"), PathBuf::from)
}

impl ssh::Services for Services {
    fn password(&self, host_id: &str) -> ssh::Lookup {
        let (vault, id) = (self.vault.clone(), host_id.to_string());
        Box::pin(async move {
            let lookup = tokio::task::spawn_blocking(move || vault.password(&id));
            // Without a usable keychain the user is simply asked.
            lookup.await.ok()?.ok().flatten()
        })
    }

    fn gcloud(&self) -> Gcloud {
        self.gcloud.clone()
    }

    fn exit_nodes(&self) -> Option<&ExitNodes> {
        Some(&self.exit_nodes)
    }

    fn ssh_config(&self) -> Option<&Path> {
        self.ssh_config.as_deref()
    }
}
