//! What to connect to, and how `~/.ssh/config` completes it.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail, ensure};

use super::address::Address;
use crate::core::hosts::{Data, Host};

/// What the user asked to connect to, before `~/.ssh/config` is applied.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub address: Address,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub identity: Option<PathBuf>,
}

impl From<Address> for Target {
    fn from(address: Address) -> Self {
        Self { address, user: None, port: None, identity: None }
    }
}

impl Target {
    /// Parses `[user@]host[:port]`, with IPv6 literals written as `[addr]:port`. The host may be
    /// any [`Address`].
    pub fn parse(input: &str) -> Result<Self> {
        let input = input.trim();
        let (user, rest) = match input.rsplit_once('@') {
            Some((user, rest)) => (Some(user.to_string()), rest),
            None => (None, input),
        };
        let (host, port) = if let Some(rest) = rest.strip_prefix('[') {
            let (host, tail) = rest.split_once(']').context("missing ] in address")?;
            let port = tail.strip_prefix(':');
            ensure!(port.is_some() || tail.is_empty(), "expected [address]:port");
            (host, port)
        } else {
            match rest.split_once(':') {
                // More than one colon means a bare IPv6 address, or a scheme.
                Some((_, tail)) if tail.contains(':') || tail.starts_with("//") => (rest, None),
                Some((host, port)) => (host, Some(port)),
                None => (rest, None),
            }
        };
        if host.is_empty() || user.as_deref() == Some("") {
            bail!("expected [user@]host[:port]");
        }
        let port =
            port.map(|p| p.parse().with_context(|| format!("invalid port {p:?}"))).transpose()?;
        Ok(Self { address: Address::parse(host)?, user, port, identity: None })
    }
}

/// The form [`Target::parse`] accepts; leaves out the key file.
impl std::fmt::Display for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        if let Some(user) = &self.user {
            write!(f, "{user}@")?;
        }
        let address = self.address.to_string();
        match self.port {
            Some(port) if address.contains(':') => write!(f, "[{address}]:{port}"),
            Some(port) => write!(f, "{address}:{port}"),
            None => f.write_str(&address),
        }
    }
}

/// A server and the way to it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    /// Id of the saved host, if it is one.
    pub host_id: Option<String>,
    /// Of the saved host.
    pub name: Option<String>,
    /// Same server under different addresses, in order of preference.
    pub addresses: Vec<Target>,
    pub jump: Option<Box<Plan>>,
    pub exit_node: Option<String>,
}

impl From<Target> for Plan {
    fn from(target: Target) -> Self {
        Self { addresses: vec![target], ..Self::default() }
    }
}

impl Plan {
    /// The name of the saved host, or else the first address.
    pub fn name(&self) -> String {
        let address = || self.addresses.first().map(|target| target.to_string());
        self.name.clone().or_else(address).unwrap_or_default()
    }

    /// Follows the saved host's chain of jump hosts.
    pub fn for_host(data: &Data, id: &str) -> Result<Self> {
        Self::follow(data, id, &mut vec![])
    }

    fn follow(data: &Data, id: &str, seen: &mut Vec<String>) -> Result<Self> {
        let host = data.hosts.iter().find(|h| h.id == id && !h.deleted);
        let host = host.context(
            "the server to connect through was deleted; edit this one to choose another",
        )?;
        ensure!(
            !seen.contains(&host.id),
            "these servers connect through each other in a circle, at {}",
            host.name
        );
        seen.push(host.id.clone());
        let addresses = targets(host)?;
        // A provider knows the way by itself.
        let needs_jump = addresses.iter().any(|target| target.address.is_direct());
        let jump = match host.jump.as_ref().filter(|_| needs_jump) {
            Some(jump) => {
                let mut jump = Self::follow(data, jump, seen)?;
                jump.use_exit_node(host.exit_node.as_ref());
                Some(Box::new(jump))
            }
            None => None,
        };
        Ok(Self {
            host_id: Some(host.id.clone()),
            name: Some(host.name.clone()),
            addresses,
            jump,
            exit_node: host.exit_node.clone(),
        })
    }

    /// For the server dialed first, unless it has an exit node of its own.
    fn use_exit_node(&mut self, node: Option<&String>) {
        match &mut self.jump {
            Some(jump) => jump.use_exit_node(node),
            None => self.exit_node = self.exit_node.take().or_else(|| node.cloned()),
        }
    }
}

/// An address may carry its own port, overriding the host's.
fn targets(host: &Host) -> Result<Vec<Target>> {
    ensure!(!host.addresses.is_empty(), "{} has no address", host.name);
    host.addresses
        .iter()
        .map(|address| {
            let parsed = Target::parse(address)?;
            Ok(Target {
                user: parsed.user.or_else(|| host.user.clone()),
                port: parsed.port.or(host.port),
                identity: host.identity.clone(),
                address: parsed.address,
            })
        })
        .collect()
}

/// Everything it takes to log in at an address.
#[derive(Clone, Debug, PartialEq)]
pub struct Resolved {
    /// With the real host name instead of an alias from `~/.ssh/config`.
    pub address: Address,
    pub port: u16,
    pub user: String,
    pub identities: Vec<PathBuf>,
    pub known_hosts: Vec<PathBuf>,
    /// Name of the host key in `known_hosts`, if it is not that of the address.
    pub host_key_alias: Option<String>,
    /// `StrictHostKeyChecking no`: accept unknown (never changed) keys silently.
    pub accept_unknown: bool,
    /// Socket of the ssh-agent to use, if any.
    pub agent: Option<PathBuf>,
    /// `IdentitiesOnly yes`: offer only agent keys that match `identities`.
    pub identities_only: bool,
    /// Hops from `ProxyJump`, first one first.
    pub proxy_jump: Vec<Target>,
}

impl Resolved {
    pub fn new(address: Address) -> Self {
        Self {
            address,
            port: 22,
            user: String::new(),
            identities: vec![],
            known_hosts: vec![],
            host_key_alias: None,
            accept_unknown: false,
            agent: None,
            identities_only: false,
            proxy_jump: vec![],
        }
    }

    pub fn place(&self) -> String {
        self.address.place(self.port)
    }

    /// Host and port under which `known_hosts` has the key. An alias stands without a port.
    pub fn host_key_name(&self) -> (&str, u16) {
        match &self.host_key_alias {
            Some(alias) => (alias, 22),
            None => (self.address.name(), self.port),
        }
    }
}

/// Lets OpenSSH itself interpret the user's config, includes and all.
pub async fn resolve_with_openssh(
    host: &str,
    target: &Target,
    config: Option<&Path>,
) -> Result<Resolved> {
    let mut cmd = tokio::process::Command::new("ssh");
    cmd.arg("-G");
    if let Some(config) = config {
        cmd.arg("-F").arg(config);
    }
    if let Some(user) = &target.user {
        cmd.arg("-l").arg(user);
    }
    if let Some(port) = target.port {
        cmd.arg("-p").arg(port.to_string());
    }
    if let Some(identity) = &target.identity {
        cmd.arg("-i").arg(expand_home(&identity.to_string_lossy()));
    }
    let out = cmd.arg("--").arg(host).output().await.context("could not run ssh -G")?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    parse_ssh_g(&String::from_utf8_lossy(&out.stdout))
}

fn parse_ssh_g(output: &str) -> Result<Resolved> {
    let env_agent = || std::env::var_os("SSH_AUTH_SOCK").map(PathBuf::from);
    let mut host = "";
    let mut identities = Vec::new();
    let mut r = Resolved { agent: env_agent(), ..Resolved::new(Address::Direct(String::new())) };
    for line in output.lines() {
        let Some((key, value)) = line.split_once(' ') else { continue };
        match key {
            "hostname" => host = value,
            "user" => r.user = value.to_string(),
            "port" => r.port = value.parse().context("invalid port in ssh config")?,
            "identityfile" if value != "none" => identities.push(value),
            "userknownhostsfile" if value != "none" => {
                r.known_hosts = split_paths(value).into_iter().map(expand_home).collect()
            }
            "hostkeyalias" => r.host_key_alias = Some(value.to_string()),
            "stricthostkeychecking" => r.accept_unknown = matches!(value, "false" | "no" | "off"),
            "identitiesonly" => r.identities_only = value == "yes",
            "identityagent" => {
                r.agent = match value {
                    "none" => None,
                    "SSH_AUTH_SOCK" => env_agent(),
                    path => Some(expand_home(path.trim_matches('"'))),
                }
            }
            "proxyjump" if value != "none" => {
                r.proxy_jump = value
                    .split(',')
                    .map(|hop| Target::parse(hop.trim_start_matches("ssh://")))
                    .collect::<Result<_>>()?
            }
            "proxycommand" if value != "none" => {
                bail!("{host} uses ProxyCommand, which is not supported")
            }
            _ => {}
        }
    }
    if host.is_empty() {
        bail!("ssh config did not yield a hostname");
    }
    r.address = Address::Direct(host.into());
    let expanded = identities.into_iter().filter_map(|key| expand_tokens(key, host, &r.user));
    r.identities = expanded.map(|key| expand_home(&key)).collect();
    Ok(r)
}

/// Splits a list of files, which `ssh -G` prints without quotes: each starts with `/` or `~`.
fn split_paths(list: &str) -> Vec<&str> {
    let starts = list.match_indices(" /").chain(list.match_indices(" ~")).map(|(at, _)| at);
    let mut starts: Vec<usize> = starts.collect();
    starts.sort();
    let mut paths = Vec::new();
    let mut from = 0;
    for at in starts {
        paths.push(&list[from..at]);
        from = at + 1;
    }
    paths.push(&list[from..]);
    paths
}

/// Fills in what `ssh -G` leaves in the path of a key. `None` if it has something else that
/// depends on the connection.
pub fn expand_tokens(path: &str, host: &str, user: &str) -> Option<String> {
    if path.contains("${") {
        return None;
    }
    let mut parts = path.split('%');
    let mut expanded = parts.next()?.to_string();
    while let Some(part) = parts.next() {
        match part.chars().next() {
            Some('d') => expanded.push('~'),
            Some('h') => expanded.push_str(host),
            Some('r') => expanded.push_str(user),
            // Written as %%, so the next part is plain text.
            None => {
                expanded.push('%');
                expanded.push_str(parts.next()?);
                continue;
            }
            _ => return None,
        }
        expanded.push_str(&part[1..]);
    }
    Some(expanded)
}

pub fn expand_home(path: &str) -> PathBuf {
    let rest = if path == "~" { Some("") } else { path.strip_prefix("~/") };
    match (rest, std::env::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_targets() {
        let t = Target::parse("root@example.com:2222").unwrap();
        assert_eq!(
            (t.user.as_deref(), t.address.name(), t.port),
            (Some("root"), "example.com", Some(2222))
        );
        assert_eq!(Target::parse("box").unwrap().address.name(), "box");
        assert_eq!(Target::parse("fd7a::1").unwrap().address.name(), "fd7a::1");
        let t = Target::parse("[fd7a::1]:22").unwrap();
        assert_eq!((t.address.name(), t.port), ("fd7a::1", Some(22)));
        for text in [
            "root@example.com:2222",
            "box",
            "me@fd7a::1",
            "[fd7a::1]:22",
            "me@iap://shop/europe-west3-a/web-1",
            "[iap://shop/europe-west3-a/web-1]:2222",
        ] {
            assert_eq!(Target::parse(text).unwrap().to_string(), text);
        }
        for bad in ["", "@host", "root@", "host:notaport", "iap://shop/web-1", "[fd7a::1]22"] {
            assert!(Target::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn parses_ssh_g() {
        let r = parse_ssh_g(
            "user me\nhostname 10.0.0.1\nport 2200\nstricthostkeychecking false\n\
             identityfile /k/one\nidentityfile /k/two\nuserknownhostsfile /a /b\nproxycommand none\n",
        )
        .unwrap();
        assert_eq!((r.address.name(), r.port, r.user.as_str()), ("10.0.0.1", 2200, "me"));
        assert_eq!(r.identities.len(), 2);
        assert_eq!(r.known_hosts, [PathBuf::from("/a"), PathBuf::from("/b")]);
        assert!(r.accept_unknown);
        assert!(parse_ssh_g("hostname x\nproxycommand nc\n").is_err());
        let r = parse_ssh_g("hostname x\nproxyjump a,me@b:23\n").unwrap();
        assert_eq!(r.proxy_jump, [Target::parse("a").unwrap(), Target::parse("me@b:23").unwrap()]);
    }

    #[test]
    fn completes_what_openssh_leaves_open() {
        let r = parse_ssh_g(
            "user me\nhostname box\nhostkeyalias alias\nport 23\nidentityfile /k/%r@%h%%\n\
             identityfile %d/.ssh/work\nidentityfile /k/%n\nidentityfile none\n\
             userknownhostsfile /a b/known /c ~/d\n",
        )
        .unwrap();
        assert_eq!(r.identities, [PathBuf::from("/k/me@box%"), expand_home("~/.ssh/work")]);
        let files = [PathBuf::from("/a b/known"), PathBuf::from("/c"), expand_home("~/d")];
        assert_eq!(r.known_hosts, files);
        assert_eq!(r.host_key_name(), ("alias", 22));
        let r = parse_ssh_g("hostname x\nuserknownhostsfile none\n").unwrap();
        assert!(r.known_hosts.is_empty());
    }

    #[test]
    fn only_direct_addresses_need_a_jump_host() {
        let host = |id: &str, jump: Option<&str>, exit: Option<&str>, address: &str| Host {
            id: id.into(),
            addresses: vec![address.into()],
            jump: jump.map(Into::into),
            exit_node: exit.map(Into::into),
            ..Host::default()
        };
        let hosts = vec![
            host("cloud", Some("way"), Some("x"), "iap://shop/zone/web"),
            host("inner", Some("way"), Some("x"), "10.0.0.1"),
            host("way", None, None, "example.com"),
        ];
        let data = Data { hosts, ..Data::default() };
        let cloud = Plan::for_host(&data, "cloud").unwrap();
        assert_eq!((cloud.jump, cloud.exit_node.as_deref()), (None, Some("x")));
        // The exit node is for the server that is dialed.
        let jump = Plan::for_host(&data, "inner").unwrap().jump.unwrap();
        assert_eq!(jump.exit_node.as_deref(), Some("x"));
    }

    #[test]
    fn plans_follow_jump_hosts() {
        let host = |id: &str, jump: Option<&str>, exit: &str| Host {
            id: id.into(),
            name: id.into(),
            addresses: vec![format!("{id}.lan"), format!("{id}.net:23")],
            port: Some(22),
            jump: jump.map(Into::into),
            exit_node: Some(exit.into()),
            ..Host::default()
        };
        let mut data = Data {
            hosts: vec![host("a", Some("b"), "x"), host("b", None, "y")],
            ..Data::default()
        };
        let plan = Plan::for_host(&data, "a").unwrap();
        assert_eq!(plan.addresses[0].port, Some(22));
        assert_eq!(plan.addresses[1].port, Some(23));
        assert_eq!(plan.jump.unwrap().exit_node.as_deref(), Some("y"));
        data.hosts[1].jump = Some("a".into());
        assert!(Plan::for_host(&data, "a").unwrap_err().to_string().contains("in a circle"));
        data.hosts[1].deleted = true;
        assert!(Plan::for_host(&data, "a").is_err());
    }
}
