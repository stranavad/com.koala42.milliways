//! Saved hosts and snippets, stored as JSON. Records carry what sync needs to
//! merge two copies: a stable id, a modification time, and deletion markers.

use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

use super::storage::{config_dir, write_atomically};

/// Fields that only a newer version of the app knows. They are kept, also when syncing.
type Unknown = serde_json::Map<String, serde_json::Value>;

const VERSION: u32 = 2;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Host {
    pub id: String,
    pub name: String,
    pub group: Option<String>,
    /// In order of preference, e.g. the local address before the Tailscale one.
    pub addresses: Vec<String>,
    pub port: Option<u16>,
    pub user: Option<String>,
    /// Kept as typed: "~/" stays valid on another computer.
    pub identity: Option<PathBuf>,
    /// Id of the host to connect through.
    pub jump: Option<String>,
    /// Tailscale exit node to switch on while connected.
    pub exit_node: Option<String>,
    /// Used before, so offered again. Never opened by themselves.
    pub forwards: Vec<Forward>,
    /// Merged apart from the rest: using a port must not win over an edit made elsewhere.
    pub forwards_updated_at: Option<u64>,
    /// Milliseconds since the Unix epoch.
    pub updated_at: u64,
    pub deleted: bool,
    /// When the password in the keychain changed; merged apart from the rest.
    pub password_updated_at: Option<u64>,
    #[serde(flatten)]
    pub unknown: Unknown,
}

/// Local port forwarded to an address as seen from the server.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Forward {
    pub local_port: u16,
    pub remote_host: Destination,
    pub remote_port: u16,
    /// What the container is called, as its name may be a mere id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// Where a forward leads, as seen from the server.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum Destination {
    /// The server itself.
    Localhost,
    Address(String),
    /// By name, as its address changes. Written as `docker:NAME`.
    Container(String),
}

const LOCALHOST: &str = "localhost";
const CONTAINER: &str = "docker:";

impl From<String> for Destination {
    fn from(text: String) -> Self {
        match text.strip_prefix(CONTAINER) {
            Some(name) => Self::Container(name.into()),
            None if text == LOCALHOST => Self::Localhost,
            None => Self::Address(text),
        }
    }
}

impl From<Destination> for String {
    fn from(destination: Destination) -> Self {
        destination.to_string()
    }
}

impl std::fmt::Display for Destination {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::Localhost => f.write_str(LOCALHOST),
            Self::Address(address) => f.write_str(address),
            Self::Container(name) => write!(f, "{CONTAINER}{name}"),
        }
    }
}

/// Reads the number of a port.
pub fn parse_port(text: &str) -> Option<u16> {
    text.trim().parse().ok().filter(|port| *port > 0)
}

impl Forward {
    pub fn container(&self) -> Option<&str> {
        match &self.remote_host {
            Destination::Container(name) => Some(name),
            _ => None,
        }
    }

    pub fn destination(&self) -> (&Destination, u16) {
        (&self.remote_host, self.remote_port)
    }

    /// Reads `[local port:][address:]port`; the address is the server itself by default.
    pub fn parse(text: &str) -> Option<Self> {
        let (rest, remote) = match text.trim().rsplit_once(':') {
            Some((rest, remote)) => (Some(rest), parse_port(remote)?),
            None => (None, parse_port(text)?),
        };
        let (local, address) = match rest {
            None => (None, None),
            Some(rest) if rest.starts_with('[') => (None, Some(rest)),
            Some(rest) => match rest.split_once(':') {
                Some((local, address)) => (Some(parse_port(local)?), Some(address)),
                None => match parse_port(rest) {
                    Some(local) => (Some(local), None),
                    None => (None, Some(rest)),
                },
            },
        };
        let address = address.map(|a| a.trim_start_matches('[').trim_end_matches(']'));
        let bad = |a: &&str| a.is_empty() || a.chars().any(|c| c.is_whitespace() || c.is_control());
        if address.as_ref().is_some_and(bad) {
            return None;
        }
        Some(Self {
            local_port: local.unwrap_or(remote),
            remote_host: address.unwrap_or(LOCALHOST).to_string().into(),
            remote_port: remote,
            label: None,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snippet {
    pub id: String,
    pub name: String,
    pub command: String,
    pub updated_at: u64,
    pub deleted: bool,
    #[serde(flatten)]
    pub unknown: Unknown,
}

/// Contents of the file, deleted records included.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Data {
    pub version: u32,
    #[serde(default)]
    pub hosts: Vec<Host>,
    #[serde(default)]
    pub snippets: Vec<Snippet>,
    #[serde(flatten)]
    pub unknown: Unknown,
}

impl Default for Data {
    fn default() -> Self {
        Self { version: VERSION, hosts: vec![], snippets: vec![], unknown: Unknown::new() }
    }
}

impl Data {
    /// Hosts that are not deleted, sorted by group, then name.
    pub fn visible_hosts(&self) -> Vec<Host> {
        let mut hosts: Vec<Host> = self.hosts.iter().filter(|h| !h.deleted).cloned().collect();
        let lower = |s: &str| s.to_lowercase();
        // Groups that differ only in case stay apart.
        hosts.sort_by_key(|h| (h.group.as_deref().map(lower), h.group.clone(), lower(&h.name)));
        hosts
    }

    pub fn visible_snippets(&self) -> Vec<Snippet> {
        let mut all: Vec<Snippet> = self.snippets.iter().filter(|s| !s.deleted).cloned().collect();
        all.sort_by_key(|s| s.name.to_lowercase());
        all
    }

    fn parse(text: &str) -> Result<Self> {
        let value: serde_json::Value = serde_json::from_str(text)?;
        if value.is_array() {
            let hosts: Vec<HostV1> = serde_json::from_value(value)?;
            return Ok(Self {
                hosts: hosts.into_iter().map(Host::from).collect(),
                ..Self::default()
            });
        }
        let data: Self = serde_json::from_value(value)?;
        if data.version != VERSION {
            bail!("format {} was written by a newer version of Milliways", data.version);
        }
        Ok(data)
    }
}

/// Version 1 of the file was a bare array of these.
#[derive(Deserialize)]
struct HostV1 {
    id: String,
    name: String,
    target: TargetV1,
    updated_at: u64,
    #[serde(default)]
    deleted: bool,
}

#[derive(Deserialize)]
struct TargetV1 {
    host: String,
    user: Option<String>,
    port: Option<u16>,
    identity: Option<PathBuf>,
}

impl From<HostV1> for Host {
    fn from(old: HostV1) -> Self {
        Self {
            id: old.id,
            name: old.name,
            addresses: vec![old.target.host],
            port: old.target.port,
            user: old.target.user,
            identity: old.target.identity,
            updated_at: old.updated_at,
            deleted: old.deleted,
            ..Self::default()
        }
    }
}

#[derive(Clone)]
pub struct HostStore {
    path: PathBuf,
}

impl HostStore {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// `$XDG_CONFIG_HOME/milliways/hosts.json`, by default under `~/.config`.
    pub fn open_default() -> Result<Self> {
        Ok(Self::new(config_dir()?.join("hosts.json")))
    }

    pub fn dir(&self) -> &Path {
        self.path.parent().unwrap_or(Path::new("."))
    }

    pub fn load(&self) -> Result<Data> {
        let text = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Data::default()),
            Err(e) => return Err(e).with_context(|| format!("reading {}", self.path.display())),
        };
        Data::parse(&text).with_context(|| format!("reading {}", self.path.display()))
    }

    /// Changes the file under a lock, starting from what is on disk now, so other
    /// windows' changes survive. An unreadable file is reported, not overwritten.
    pub fn update<R>(&self, change: impl FnOnce(&mut Data) -> R) -> Result<R> {
        let saving = || format!("saving {}", self.path.display());
        fs::create_dir_all(self.path.parent().context("no parent directory")?)
            .with_context(saving)?;
        let lock = File::create(self.path.with_extension("lock")).with_context(saving)?;
        lock.lock().with_context(saving)?;
        let mut data = self.load()?;
        let result = change(&mut data);
        write_atomically(&self.path, &serde_json::to_vec_pretty(&data)?).with_context(saving)?;
        Ok(result)
    }

    /// Adds a host, or replaces the one with the same id. An empty id gets a new one.
    /// `password_updated_at`, `forwards` and unknown fields of a known host are not taken from
    /// `host`, which may be older; they have ways of their own to change.
    pub fn save_host(&self, mut host: Host) -> Result<Host> {
        if host.id.is_empty() {
            host.id = uuid::Uuid::new_v4().to_string();
        }
        self.update(|data| {
            let old = data.hosts.iter_mut().find(|h| h.id == host.id);
            host.updated_at = newer_than(old.as_ref().map(|h| h.updated_at));
            host.password_updated_at = old.as_ref().and_then(|h| h.password_updated_at);
            if let Some(old) = &old {
                host.forwards = old.forwards.clone();
                host.forwards_updated_at = old.forwards_updated_at;
                host.unknown = old.unknown.clone();
            }
            match old {
                Some(old) => *old = host.clone(),
                None => data.hosts.push(host.clone()),
            }
            host
        })
    }

    pub fn remember_forward(&self, host_id: &str, forward: &Forward) -> Result<()> {
        self.change_forwards(host_id, |all| {
            match all.iter_mut().find(|f| f.destination() == forward.destination()) {
                Some(known) => *known = forward.clone(),
                None => all.push(forward.clone()),
            }
        })
    }

    pub fn forget_forward(&self, host_id: &str, forward: &Forward) -> Result<()> {
        self.change_forwards(host_id, |all| {
            all.retain(|f| f.destination() != forward.destination());
        })
    }

    fn change_forwards(&self, id: &str, change: impl FnOnce(&mut Vec<Forward>)) -> Result<()> {
        self.update(|data| {
            if let Some(host) = data.hosts.iter_mut().find(|h| h.id == id) {
                let before = host.forwards.clone();
                change(&mut host.forwards);
                // An unneeded change could win over a real one when syncing.
                if host.forwards != before {
                    host.forwards_updated_at = Some(newer_than(host.forwards_updated_at));
                }
            }
        })
    }

    pub fn delete_host(&self, id: &str) -> Result<()> {
        self.update(|data| {
            if let Some(host) = data.hosts.iter_mut().find(|h| h.id == id) {
                host.updated_at = newer_than(Some(host.updated_at));
                host.deleted = true;
            }
        })
    }

    pub fn save_snippet(&self, mut snippet: Snippet) -> Result<Snippet> {
        if snippet.id.is_empty() {
            snippet.id = uuid::Uuid::new_v4().to_string();
        }
        self.update(|data| {
            let old = data.snippets.iter_mut().find(|s| s.id == snippet.id);
            snippet.updated_at = newer_than(old.as_ref().map(|s| s.updated_at));
            if let Some(old) = &old {
                snippet.unknown = old.unknown.clone();
            }
            match old {
                Some(old) => *old = snippet.clone(),
                None => data.snippets.push(snippet.clone()),
            }
            snippet
        })
    }

    pub fn delete_snippet(&self, id: &str) -> Result<()> {
        self.update(|data| {
            if let Some(snippet) = data.snippets.iter_mut().find(|s| s.id == id) {
                snippet.updated_at = newer_than(Some(snippet.updated_at));
                snippet.deleted = true;
            }
        })
    }
}

/// The current time, but always after `previous`, even if the clock went back.
pub fn newer_than(previous: Option<u64>) -> u64 {
    now().max(previous.map_or(0, |p| p + 1))
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(name: &str) -> (PathBuf, HostStore) {
        let dir = std::env::temp_dir().join(format!("milliways-{name}-{}", uuid::Uuid::new_v4()));
        (dir.clone(), HostStore::new(dir.join("sub/hosts.json")))
    }

    fn host(name: &str) -> Host {
        Host { name: name.into(), addresses: vec![name.into()], ..Host::default() }
    }

    #[test]
    fn saves_edits_deletes_and_protects_bad_files() {
        let (dir, store) = store("hosts");
        assert_eq!(store.load().unwrap(), Data::default());

        let web = store.save_host(host("web")).unwrap();
        let db = store.save_host(host("Db")).unwrap();
        let grouped = Host { group: Some("a".into()), ..host("zed") };
        store.save_host(grouped).unwrap();
        let names = |s: &HostStore| -> Vec<String> {
            s.load().unwrap().visible_hosts().into_iter().map(|h| h.name).collect()
        };
        assert_eq!(names(&store), ["Db", "web", "zed"]);

        let edited = store.save_host(Host { name: "www".into(), ..web.clone() }).unwrap();
        assert!(edited.updated_at > web.updated_at && edited.id == web.id);
        store.delete_host(&db.id).unwrap();
        assert_eq!(names(&store), ["www", "zed"]);
        // The deletion marker is kept for sync.
        assert_eq!(store.load().unwrap().hosts.len(), 3);

        for bad in ["broken", r#"{"version": 99}"#] {
            fs::write(&store.path, bad).unwrap();
            assert!(store.save_host(host("x")).is_err());
            assert_eq!(fs::read_to_string(&store.path).unwrap(), bad);
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reads_and_remembers_forwards() {
        let parse = |text| {
            Forward::parse(text).map(|f| (f.local_port, f.remote_host.to_string(), f.remote_port))
        };
        assert_eq!(parse(" 3000 "), Some((3000, "localhost".into(), 3000)));
        assert_eq!(parse("8080:80"), Some((8080, "localhost".into(), 80)));
        assert_eq!(parse("db:5432"), Some((5432, "db".into(), 5432)));
        assert_eq!(parse("1:db:5432"), Some((1, "db".into(), 5432)));
        assert_eq!(parse("1:[fd7a::1]:22"), Some((1, "fd7a::1".into(), 22)));
        for bad in ["", "0", "a", "80:", ":80", "1:2:", "99999", "x:db:1", "a b:1"] {
            assert_eq!(parse(bad), None, "{bad}");
        }

        let json = r#"{"local_port":1,"remote_host":"docker:db","remote_port":2}"#;
        let forward: Forward = serde_json::from_str(json).unwrap();
        assert_eq!(forward.container(), Some("db"));
        assert_eq!(serde_json::to_string(&forward).unwrap(), json);

        let (dir, store) = store("forwards");
        let host = store.save_host(host("web")).unwrap();
        let forward = Forward::parse("8080:80").unwrap();
        store.remember_forward(&host.id, &forward).unwrap();
        let load = || store.load().unwrap().hosts.remove(0);
        let other = Forward::parse("81").unwrap();
        store.remember_forward(&host.id, &other).unwrap();
        let before = load();
        assert!(before.forwards_updated_at.is_some());
        // Used again, which changes nothing.
        store.remember_forward(&host.id, &forward).unwrap();
        assert_eq!(load(), before);
        // The form had the host from before.
        store.save_host(host.clone()).unwrap();
        assert_eq!(load().forwards, [forward.clone(), other.clone()]);
        assert_eq!(load().forwards_updated_at, before.forwards_updated_at);
        store.forget_forward(&host.id, &other).unwrap();
        assert!(load().forwards_updated_at > before.forwards_updated_at);
        store.forget_forward(&host.id, &forward).unwrap();
        assert!(load().forwards.is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn migrates_version_1() {
        let old = r#"[{"id":"i","name":"n","target":{"host":"h","user":"u","port":2,"identity":null},
            "updated_at":5,"deleted":false}]"#;
        let host = &Data::parse(old).unwrap().hosts[0];
        assert_eq!((host.id.as_str(), host.updated_at, host.port), ("i", 5, Some(2)));
        assert_eq!(host.addresses, ["h"]);
    }

    #[test]
    fn keeps_what_a_newer_version_wrote() {
        let (dir, store) = store("newer");
        let text = r#"{"version":2,"theme":"x",
            "hosts":[{"id":"h","name":"web","color":"red","updated_at":1}],
            "snippets":[{"id":"s","tags":["a"]}]}"#;
        fs::create_dir_all(store.dir()).unwrap();
        fs::write(&store.path, text).unwrap();
        let host = store.load().unwrap().hosts.remove(0);
        // As in a form that was opened before a sync brought them.
        store.save_host(Host { name: "www".into(), unknown: Unknown::new(), ..host }).unwrap();
        store.save_snippet(Snippet { id: "s".into(), ..Snippet::default() }).unwrap();
        let saved: serde_json::Value =
            serde_json::from_slice(&fs::read(&store.path).unwrap()).unwrap();
        assert_eq!(saved["theme"], "x");
        assert_eq!(
            (&saved["hosts"][0]["name"], &saved["hosts"][0]["color"]),
            (&"www".into(), &"red".into())
        );
        assert_eq!(saved["snippets"][0]["tags"][0], "a");
        fs::remove_dir_all(dir).unwrap();
    }
}
