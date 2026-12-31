//! Where a server is and how it is reached there. Support for another cloud starts with a variant
//! of [`Address`]; the compiler then finds the rest, all of it in this file.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, Result, ensure};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::time::timeout;

use super::Error;
use super::config::{Resolved, Target, expand_home, resolve_with_openssh};
use super::connect::Connection;
use crate::core::gcloud::{Gcloud, Instance};

#[derive(Clone, Debug, PartialEq)]
pub enum Address {
    /// A name or an IP address.
    Direct(String),
    /// A machine of Google Cloud, through its Identity-Aware Proxy.
    Gcloud(Instance),
}

impl std::fmt::Display for Address {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::Direct(host) => f.write_str(host),
            Self::Gcloud(instance) => instance.fmt(f),
        }
    }
}

/// What a connection runs on.
pub trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}

impl Address {
    pub fn parse(text: &str) -> Result<Self> {
        if Instance::is_address(text) {
            let instance = Instance::parse(text).context("expected iap://project/zone/name")?;
            return Ok(Self::Gcloud(instance));
        }
        ensure!(!text.contains("://"), "expected a name or an IP address");
        Ok(Self::Direct(text.into()))
    }

    /// The host as the user knows it.
    pub fn name(&self) -> &str {
        match self {
            Self::Direct(host) => host,
            Self::Gcloud(instance) => &instance.name,
        }
    }

    /// The service that knows the way there, and the project in it.
    pub fn provider(&self) -> Option<(&'static str, &str)> {
        match self {
            Self::Direct(_) => None,
            Self::Gcloud(instance) => Some(("Google Cloud", &instance.project)),
        }
    }

    /// Dialed from this computer or a jump host, rather than by a provider.
    pub(super) fn is_direct(&self) -> bool {
        self.provider().is_none()
    }

    pub(super) fn place(&self, port: u16) -> String {
        match self.provider() {
            Some((_, project)) => format!("{} ({project})", self.name()),
            None => format!("{self}:{port}"),
        }
    }

    /// What may help after the server refused the login.
    pub(super) fn login_hint(&self) -> Option<String> {
        match self {
            Self::Direct(_) => None,
            Self::Gcloud(Instance { project, zone, name }) => Some(format!(
                "If gcloud's key is not registered yet, connect once with: \
                 gcloud compute ssh {name} --project={project} --zone={zone}"
            )),
        }
    }

    /// Finds out how to log in there. `config` is used instead of `~/.ssh/config`.
    pub(super) async fn resolve(
        target: &Target,
        config: Option<&Path>,
        gcloud: &Gcloud,
    ) -> Result<Resolved, Error> {
        match &target.address {
            Self::Direct(host) => Ok(resolve_with_openssh(host, target, config).await?),
            Self::Gcloud(instance) => {
                let resolved = resolve_instance(target, instance, gcloud).await;
                // Mostly the network, and a machine that is just restarting.
                resolved.map_err(|e| {
                    Error::Unreachable(format!("cannot reach {}: {e:#}", instance.name))
                })
            }
        }
    }

    /// Connects to a port there, or says why that failed.
    pub(super) async fn dial(
        &self,
        port: u16,
        jump: Option<&Connection>,
        gcloud: &Gcloud,
        patience: Duration,
    ) -> Result<Box<dyn Stream>, String> {
        let host = match self {
            Self::Direct(host) => host,
            Self::Gcloud(instance) => {
                let tunnel = gcloud.dial(instance, port).await;
                return Ok(Box::new(tunnel.map_err(|e| format!("{e:#}"))?));
            }
        };
        let dialing = async {
            let stream: Box<dyn Stream> = match jump {
                Some(jump) => {
                    Box::new(jump.open_port(host, port).await.map_err(|e| e.to_string())?)
                }
                None => Box::new(dial_directly(host, port).await.map_err(|e| plain(&e))?),
            };
            Ok(stream)
        };
        timeout(patience, dialing).await.unwrap_or_else(|_| Err("timed out".into()))
    }

    /// Whether this is no longer the machine that was looked up as `known`, as a new one may have
    /// been made under the same name. It has another host key.
    pub(super) async fn was_replaced(&self, known: &Resolved, gcloud: &Gcloud) -> bool {
        let Self::Gcloud(instance) = self else { return false };
        gcloud.forget(instance);
        let login = gcloud.login(instance, None).await;
        login.is_ok_and(|login| Some(login.host_key_alias) != known.host_key_alias)
    }
}

async fn dial_directly(host: &str, port: u16) -> std::io::Result<TcpStream> {
    let stream = TcpStream::connect((host, port)).await?;
    stream.set_nodelay(true)?;
    Ok(stream)
}

/// The words of an error without its number, which tells users nothing.
fn plain(error: &std::io::Error) -> String {
    let text = error.to_string();
    let words = text.split(" (os error").next().unwrap_or_default();
    // Such as "Connection refused", which stands within a sentence.
    let mut chars = words.chars();
    chars.next().map_or(String::new(), |first| first.to_lowercase().chain(chars).collect())
}

/// Settings `gcloud compute ssh` would use. `~/.ssh/config` does not apply.
async fn resolve_instance(
    target: &Target,
    instance: &Instance,
    gcloud: &Gcloud,
) -> Result<Resolved> {
    let login = gcloud.login(instance, target.user.as_deref()).await?;
    let identity = match &target.identity {
        Some(identity) => expand_home(&identity.to_string_lossy()),
        None => gcloud.ssh_dir.join("google_compute_engine"),
    };
    Ok(Resolved {
        port: target.port.unwrap_or(22),
        user: login.user,
        identities: vec![identity],
        known_hosts: vec![gcloud.ssh_dir.join("google_compute_known_hosts")],
        host_key_alias: Some(login.host_key_alias),
        agent: gcloud.agent.clone(),
        identities_only: true,
        ..Resolved::new(target.address.clone())
    })
}
