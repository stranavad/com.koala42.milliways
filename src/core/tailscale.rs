//! Tailscale peers and exit nodes, through the `tailscale` command line tool.

use std::collections::HashMap;
use std::fs::{self, File, TryLockError};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

use super::runtime::runtime;

const MAC_APP_CLI: &str = "/Applications/Tailscale.app/Contents/MacOS/Tailscale";
const TIMEOUT: Duration = Duration::from_secs(10);
const POLL_INTERVAL: Duration = Duration::from_millis(200);

/// A device in the tailnet, this one included.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Peer {
    /// Tailscale's stable node id.
    pub id: String,
    /// Short name for display.
    pub name: String,
    /// Full MagicDNS name without the trailing dot; may be empty.
    pub dns_name: String,
    pub ips: Vec<String>,
    pub os: String,
    pub online: bool,
    pub is_exit_node_option: bool,
    pub is_exit_node_active: bool,
    pub is_self: bool,
    /// Owned by the same user as this device. Never true for other tagged devices.
    pub same_user: bool,
}

/// Runs `f` where it may block. It is finished even if the caller stops waiting.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    runtime().spawn_blocking(f).await.context("Tailscale task failed")?
}

/// Switches the exit node on while connections need it. Clones share the same state.
#[derive(Clone)]
pub struct ExitNodes(Arc<Shared>);

struct Shared {
    cli: Cli,
    state_path: PathBuf,
    timeout: Duration,
    closing: AtomicBool,
    /// Guards being dropped on other threads.
    releasing: AtomicUsize,
    /// Locked for the whole of a switch, so that others wait for it.
    in_use: Mutex<Option<InUse>>,
}

/// This computer can use only one exit node at a time.
#[derive(Clone, Debug, thiserror::Error)]
#[error("exit node {wanted} is needed, but other connections are using {used}")]
pub struct Busy {
    pub wanted: String,
    pub used: String,
}

struct InUse {
    node: Peer,
    guards: usize,
    /// None if the node was on already, so there is nothing to restore.
    switched: Option<Switched>,
}

struct Switched {
    saved: Saved,
    /// Tells other processes that the state file is not from a crash.
    lock: Lock,
}

/// Unlocks when dropped. Closing the file is not enough: a process being started at that moment
/// holds a copy of it for a while.
struct Lock(File);

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// Contents of the state file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Saved {
    /// Tells apart switches between the same nodes.
    #[serde(default)]
    id: uuid::Uuid,
    /// Argument for `--exit-node`; empty for none.
    previous: String,
    previous_name: Option<String>,
    managed_id: String,
    managed_ip: String,
    managed_name: String,
    /// Access to the local network was off before.
    lan_was_off: bool,
}

/// Keeps the exit node on. Dropping the last one restores the previous setting, which blocks for
/// as long as the `tailscale` command takes.
pub struct ExitNodeGuard(Arc<Shared>);

impl ExitNodeGuard {
    /// Drops it without blocking. Whoever acquires a node next waits for that.
    pub fn release_in_background(self) {
        let shared = self.0.clone();
        shared.releasing.fetch_add(1, Ordering::SeqCst);
        runtime().spawn_blocking(move || {
            drop(self);
            shared.releasing.fetch_sub(1, Ordering::SeqCst);
        });
    }
}

impl Drop for ExitNodeGuard {
    fn drop(&mut self) {
        if let Err(e) = self.0.release() {
            eprintln!("milliways: could not restore the exit node: {e:#}");
        }
    }
}

/// An exit node left on by a crash.
pub struct Leftover {
    /// Name of the node that is on.
    pub managed: String,
    /// Name of the node that was on before, if any.
    pub previous: Option<String>,
    saved: Saved,
    shared: Arc<Shared>,
}

impl Leftover {
    /// Restores the setting from before the crash. If connections use the node by now, that
    /// happens after the last of them.
    pub async fn restore(self) -> Result<()> {
        blocking(move || self.shared.settle_leftover(&self.saved, true)).await
    }

    /// Keeps the current setting.
    pub async fn dismiss(self) -> Result<()> {
        blocking(move || self.shared.settle_leftover(&self.saved, false)).await
    }
}

impl ExitNodes {
    /// `folder` is where what to restore after a crash is kept.
    pub fn new(cli: Cli, folder: &Path) -> Self {
        Self::with_timeout(cli, folder.join("exit-node.json"), TIMEOUT)
    }

    fn with_timeout(cli: Cli, state_path: PathBuf, timeout: Duration) -> Self {
        Self(Arc::new(Shared {
            cli,
            state_path,
            timeout,
            closing: AtomicBool::new(false),
            releasing: AtomicUsize::new(0),
            in_use: Mutex::new(None),
        }))
    }

    /// Makes `node`, given by DNS name, short name or IP, the exit node, and waits until it is
    /// active. Cancelling is safe: a switch in progress is then undone.
    pub async fn acquire(&self, node: &str) -> Result<ExitNodeGuard> {
        let (shared, node) = (self.0.clone(), node.to_string());
        blocking(move || {
            shared.acquire(&node)?;
            Ok(ExitNodeGuard(shared))
        })
        .await
    }

    /// Restores the previous setting, for when the app quits. Nothing can be acquired afterwards.
    pub fn restore_now(&self) -> Result<()> {
        self.0.closing.store(true, Ordering::Relaxed);
        self.0.finish(&mut self.0.in_use())
    }

    /// What a crash left behind, to ask about at startup.
    pub async fn leftover(&self) -> Option<Leftover> {
        let shared = self.0.clone();
        blocking(move || shared.leftover()).await.ok().flatten()
    }
}

impl Shared {
    fn in_use(&self) -> MutexGuard<'_, Option<InUse>> {
        self.in_use.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn acquire(&self, wanted: &str) -> Result<()> {
        let start = Instant::now();
        while self.releasing.load(Ordering::SeqCst) > 0 && start.elapsed() < TIMEOUT {
            thread::sleep(Duration::from_millis(10));
        }
        let mut in_use = self.in_use();
        self.check_not_closing()?;
        let peers = self.cli.peers()?;
        let node = find_exit_node(&peers, wanted)?;
        let mut lock = None;
        if let Some(current) = &mut *in_use {
            if current.node.id != node.id {
                let (wanted, used) = (node.name.clone(), current.node.name.clone());
                return Err(Busy { wanted, used }.into());
            }
            if node.is_exit_node_active {
                current.guards += 1;
                return Ok(());
            }
            // The user has changed the exit node since, which is now the setting to restore.
            lock = current.switched.take().map(|switched| switched.lock);
        }
        let switched = if node.is_exit_node_active {
            self.adopt_leftover(node)?
        } else {
            Some(self.switch(node, &peers, lock)?)
        };
        let guards = in_use.as_ref().map_or(0, |current| current.guards) + 1;
        *in_use = Some(InUse { node: node.clone(), guards, switched });
        Ok(())
    }

    fn release(&self) -> Result<()> {
        let mut in_use = self.in_use();
        match &mut *in_use {
            Some(current) if current.guards > 1 => {
                current.guards -= 1;
                Ok(())
            }
            _ => self.finish(&mut in_use),
        }
    }

    fn finish(&self, in_use: &mut Option<InUse>) -> Result<()> {
        match in_use.take().and_then(|current| current.switched) {
            Some(switched) => self.restore(&switched.saved),
            None => Ok(()),
        }
    }

    fn check_not_closing(&self) -> Result<()> {
        if self.closing.load(Ordering::Relaxed) {
            bail!("Milliways is quitting");
        }
        Ok(())
    }

    /// `lock` is given if this process holds it already.
    fn switch(&self, node: &Peer, peers: &[Peer], lock: Option<Lock>) -> Result<Switched> {
        let lock = match lock {
            Some(lock) => lock,
            None => self
                .try_lock()?
                .context("another running Milliways has switched the exit node; close it first")?,
        };
        if let Some(leftover) = self.read_state() {
            self.restore(&leftover).context("restoring the exit node after a crash")?;
        }
        let prefs = self.cli.prefs()?;
        let (previous, previous_name) = prefs.exit_node(peers)?;
        let saved = Saved {
            id: uuid::Uuid::new_v4(),
            previous,
            previous_name,
            managed_id: node.id.clone(),
            managed_ip: node.ips.first().context("the exit node has no address")?.clone(),
            managed_name: node.name.clone(),
            lan_was_off: !prefs.allow_lan,
        };
        fs::write(&self.state_path, serde_json::to_string(&saved)?)
            .with_context(|| format!("writing {}", self.state_path.display()))?;

        // Hosts on the local network must stay reachable.
        let lan = saved.lan_was_off.then_some(true);
        let result =
            self.cli.set(Some(&saved.managed_ip), lan).and_then(|()| self.wait_active(node));
        if let Err(e) = result {
            return Err(match self.restore(&saved) {
                Ok(()) => e,
                Err(undo) => e.context(format!("could not restore the exit node ({undo:#})")),
            });
        }
        Ok(Switched { saved, lock })
    }

    fn wait_active(&self, node: &Peer) -> Result<()> {
        let start = Instant::now();
        loop {
            self.check_not_closing()?;
            let peers = self.cli.peers()?;
            if peers.iter().any(|p| p.id == node.id && p.is_exit_node_active && p.online) {
                return Ok(());
            }
            if start.elapsed() >= self.timeout {
                bail!("exit node {} did not become active in time", node.name);
            }
            thread::sleep(POLL_INTERVAL);
        }
    }

    /// Puts back what `saved` describes, except an exit node the user has changed since.
    /// On failure the state file stays, so that the next start offers to restore.
    fn restore(&self, saved: &Saved) -> Result<()> {
        let prefs = self.cli.prefs()?;
        let exit_node = prefs.selects(saved).then_some(saved.previous.as_str());
        let lan = (saved.lan_was_off && prefs.allow_lan).then_some(false);
        if exit_node.is_some() || lan.is_some() {
            self.cli.set(exit_node, lan)?;
        }
        self.remove_state()
    }

    /// If `node` is on because of a crash, takes over restoring the setting from before it.
    fn adopt_leftover(&self, node: &Peer) -> Result<Option<Switched>> {
        let Some(lock) = self.try_lock()? else { return Ok(None) };
        let saved = self.read_state().filter(|saved| saved.managed_id == node.id);
        Ok(saved.map(|saved| Switched { saved, lock }))
    }

    fn leftover(self: Arc<Self>) -> Result<Option<Leftover>> {
        let in_use = self.in_use();
        if in_use.is_some() {
            return Ok(None);
        }
        let Some(_lock) = self.try_lock()? else { return Ok(None) };
        let Some(saved) = self.read_state() else { return Ok(None) };
        if !self.cli.prefs()?.selects(&saved) {
            self.remove_state()?;
            return Ok(None);
        }
        drop(in_use);
        Ok(Some(Leftover {
            managed: saved.managed_name.clone(),
            previous: saved.previous_name.clone(),
            saved,
            shared: self,
        }))
    }

    fn settle_leftover(&self, saved: &Saved, restore: bool) -> Result<()> {
        let mut in_use = self.in_use();
        if let Some(current) = &mut *in_use
            && current.switched.as_ref().is_some_and(|s| s.saved == *saved)
        {
            if !restore {
                self.remove_state()?;
                current.switched = None;
            }
            return Ok(());
        }
        let Some(_lock) = self.try_lock()? else { return Ok(()) };
        match self.read_state() {
            Some(state) if state == *saved => {
                if restore {
                    self.restore(saved)
                } else {
                    self.remove_state()
                }
            }
            // Already settled, by a switch to another node or by another process.
            _ => Ok(()),
        }
    }

    /// Returns None if another process is managing the exit node.
    fn try_lock(&self) -> Result<Option<Lock>> {
        let path = self.state_path.with_extension("lock");
        let locking = || format!("locking {}", path.display());
        fs::create_dir_all(path.parent().context("no parent directory")?).with_context(locking)?;
        let file = File::create(&path).with_context(locking)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Lock(file))),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(e).with_context(locking),
        }
    }

    /// A file cut short by a crash counts as none: it is written before anything is switched.
    fn read_state(&self) -> Option<Saved> {
        serde_json::from_slice(&fs::read(&self.state_path).ok()?).ok()
    }

    fn remove_state(&self) -> Result<()> {
        match fs::remove_file(&self.state_path) {
            Err(e) if e.kind() != ErrorKind::NotFound => {
                Err(e).with_context(|| format!("removing {}", self.state_path.display()))
            }
            _ => Ok(()),
        }
    }
}

fn find_exit_node<'a>(peers: &'a [Peer], wanted: &str) -> Result<&'a Peer> {
    let wanted = wanted.trim_end_matches('.');
    let exact =
        |p: &&Peer| p.dns_name.eq_ignore_ascii_case(wanted) || p.ips.iter().any(|ip| ip == wanted);
    let node = peers
        .iter()
        .find(exact)
        .or_else(|| peers.iter().find(|p| p.name.eq_ignore_ascii_case(wanted)))
        .with_context(|| format!("exit node {wanted} is not in your tailnet"))?;
    if !node.is_exit_node_option {
        bail!("{} does not offer to be an exit node", node.name);
    }
    if !node.online {
        bail!("exit node {} is offline", node.name);
    }
    Ok(node)
}

/// Path of the `tailscale` command.
#[derive(Clone)]
pub struct Cli(pub PathBuf);

impl Cli {
    /// The installed one.
    pub fn find() -> Self {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let in_path = std::env::split_paths(&path).map(|dir| dir.join("tailscale"));
        let found = in_path.chain([MAC_APP_CLI.into()]).find(|p| p.is_file());
        Self(found.unwrap_or_else(|| "tailscale".into()))
    }

    /// All devices, sorted by name.
    pub async fn devices(self) -> Result<Vec<Peer>> {
        blocking(move || self.peers()).await
    }

    fn peers(&self) -> Result<Vec<Peer>> {
        parse_status(&self.run(&["status", "--json"])?)
    }

    fn prefs(&self) -> Result<Prefs> {
        serde_json::from_slice(&self.run(&["debug", "prefs"])?)
            .context("unexpected output of tailscale debug prefs")
    }

    fn set(&self, exit_node: Option<&str>, allow_lan: Option<bool>) -> Result<()> {
        let exit_node = exit_node.map(|node| format!("--exit-node={node}"));
        let allow_lan = allow_lan.map(|on| format!("--exit-node-allow-lan-access={on}"));
        let args: Vec<&str> =
            ["set"].into_iter().chain(exit_node.as_deref()).chain(allow_lan.as_deref()).collect();
        self.run(&args).map(drop)
    }

    fn run(&self, args: &[&str]) -> Result<Vec<u8>> {
        // A thread and a runtime of its own: the caller's thread may be running one already, and
        // the shared one could end up waiting for itself.
        let output = thread::scope(|scope| {
            scope.spawn(|| self.output(args)).join().expect("running tailscale panicked")
        })?;
        if output.status.success() {
            return Ok(output.stdout);
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        let lower = stderr.to_lowercase();
        if lower.contains("access denied") || lower.contains("permission denied") {
            bail!(
                "Tailscale does not let you change its settings. To allow it, run once: \
                 sudo tailscale set --operator=$USER"
            );
        }
        if lower.contains("failed to connect to local") {
            bail!("Tailscale is not running");
        }
        bail!("tailscale {} failed: {}", args[0], stderr.trim());
    }

    fn output(&self, args: &[&str]) -> Result<Output> {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        let output = runtime.block_on(async {
            let mut command = tokio::process::Command::new(&self.0);
            // Without the variable, the macOS app started outside a terminal opens its window.
            command.args(args).env("TAILSCALE_BE_CLI", "true");
            command.stdin(Stdio::null()).kill_on_drop(true);
            tokio::time::timeout(TIMEOUT, command.output()).await
        });
        match output.context("Tailscale is not responding")? {
            Err(e) if e.kind() == ErrorKind::NotFound => bail!("Tailscale is not installed"),
            output => output.with_context(|| format!("running {}", self.0.display())),
        }
    }
}

/// The part of `tailscale debug prefs` about exit nodes.
#[derive(Deserialize)]
struct Prefs {
    #[serde(rename = "ExitNodeID")]
    id: Option<String>,
    /// Set instead of the id until Tailscale has found the node.
    #[serde(rename = "ExitNodeIP")]
    ip: Option<String>,
    /// Such as "any", when Tailscale picks the node itself.
    #[serde(rename = "AutoExitNode")]
    auto: Option<String>,
    #[serde(rename = "ExitNodeAllowLANAccess", default)]
    allow_lan: bool,
}

impl Prefs {
    fn auto(&self) -> Option<&str> {
        self.auto.as_deref().filter(|auto| !auto.is_empty())
    }

    /// The setting as an argument for `--exit-node`, and the node's name.
    fn exit_node(&self, peers: &[Peer]) -> Result<(String, Option<String>)> {
        if let Some(auto) = self.auto() {
            let arg = format!("auto:{auto}");
            return Ok((arg.clone(), Some(arg)));
        }
        if let Some(id) = self.id.as_deref().filter(|id| !id.is_empty()) {
            let peer = peers.iter().find(|p| p.id == id);
            let ip = peer.and_then(|p| p.ips.first());
            let ip = ip.context("the current exit node is no longer in your tailnet")?;
            return Ok((ip.clone(), peer.map(|p| p.name.clone())));
        }
        let ip = self.ip.clone().filter(|ip| !ip.is_empty());
        Ok((ip.clone().unwrap_or_default(), ip))
    }

    fn selects(&self, saved: &Saved) -> bool {
        self.auto().is_none()
            && (self.id.as_ref() == Some(&saved.managed_id)
                || self.ip.as_ref() == Some(&saved.managed_ip))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Status {
    backend_state: Option<String>,
    #[serde(rename = "Self")]
    this: Option<Node>,
    peer: Option<HashMap<String, Node>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Node {
    #[serde(rename = "ID")]
    id: Option<String>,
    host_name: Option<String>,
    #[serde(rename = "DNSName")]
    dns_name: Option<String>,
    #[serde(rename = "OS")]
    os: Option<String>,
    #[serde(rename = "UserID")]
    user: Option<i64>,
    #[serde(rename = "TailscaleIPs")]
    ips: Option<Vec<String>>,
    tags: Option<Vec<String>>,
    online: Option<bool>,
    exit_node: Option<bool>,
    exit_node_option: Option<bool>,
}

fn parse_status(json: &[u8]) -> Result<Vec<Peer>> {
    let status: Status =
        serde_json::from_slice(json).context("unexpected output of tailscale status")?;
    match status.backend_state.as_deref() {
        Some("Running") | None => {}
        Some("NeedsLogin") => bail!("Tailscale is not logged in"),
        Some("Starting") => bail!("Tailscale is still starting"),
        Some(_) => bail!("Tailscale is not running"),
    }
    let user = status.this.as_ref().and_then(|node| node.user);
    let peer = |node: Node, is_self: bool| {
        let dns_name = node.dns_name.unwrap_or_default().trim_end_matches('.').to_string();
        let name = match dns_name.split('.').next() {
            Some(label) if !label.is_empty() => label.to_string(),
            _ => node.host_name.unwrap_or_default(),
        };
        // All tagged devices share one user id, whoever they belong to.
        let tagged = node.tags.is_some_and(|tags| !tags.is_empty());
        Peer {
            id: node.id.unwrap_or_default(),
            name,
            dns_name,
            ips: node.ips.unwrap_or_default(),
            os: node.os.unwrap_or_default(),
            online: node.online.unwrap_or_default(),
            is_exit_node_option: node.exit_node_option.unwrap_or_default(),
            is_exit_node_active: node.exit_node.unwrap_or_default(),
            is_self,
            same_user: is_self || (user.is_some() && node.user == user && !tagged),
        }
    };
    let others = status.peer.unwrap_or_default().into_values().map(|node| peer(node, false));
    let mut peers: Vec<Peer> = others.collect();
    peers.extend(status.this.map(|node| peer(node, true)));
    peers.sort_by_key(|p| p.name.to_lowercase());
    Ok(peers)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    use super::*;

    const ONE: &str = "100.64.0.1";
    const TWO: &str = "100.64.0.2";

    /// Keeps its settings in files next to it, and logs changes.
    const FAKE_CLI: &str = r#"#!/bin/sh
cd "$(dirname "$0")"
node=$(cat node)
case "$1" in
status)
    [ -e stuck ] && node=
    peer() {
        active=false; [ "$node" = "$2" ] && active=true
        echo "\"$1\": {\"ID\": \"id-$2\", \"DNSName\": \"$1.example.ts.net.\", \"Online\": $3,
            \"TailscaleIPs\": [\"$2\"], \"ExitNode\": $active, \"ExitNodeOption\": $4}"
    }
    echo "{\"BackendState\": \"Running\", \"Peer\": {"
    peer one 100.64.0.1 true true; echo ,
    peer two 100.64.0.2 true true; echo ,
    peer off 100.64.0.3 false true; echo ,
    peer plain 100.64.0.4 true false
    echo "}}" ;;
debug)
    auto=; id=
    case "$node" in auto:*) auto=${node#auto:} ;; ?*) id=id-$node ;; esac
    echo "{\"ExitNodeID\": \"$id\", \"ExitNodeIP\": \"\", \"AutoExitNode\": \"$auto\",
        \"ExitNodeAllowLANAccess\": $(cat lan)}" ;;
set)
    if [ -e denied ]; then
        echo "Access denied: prefs write access denied" >&2
        exit 1
    fi
    shift
    echo "$*" >> log
    for arg; do
        case "$arg" in
        --exit-node=*) printf %s "${arg#*=}" > node ;;
        --exit-node-allow-lan-access=*) printf %s "${arg#*=}" > lan ;;
        esac
    done ;;
esac
"#;

    pub(crate) struct Fake(PathBuf);

    impl Fake {
        pub(crate) fn new(name: &str, node: &str, lan: bool) -> Self {
            let dir =
                std::env::temp_dir().join(format!("milliways-{name}-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            let fake = Self(dir);
            fake.write("source", FAKE_CLI);
            fs::set_permissions(fake.0.join("source"), PermissionsExt::from_mode(0o755)).unwrap();
            // Copied by another process: Linux refuses to run a file that is open for writing,
            // and a process started by a parallel test could briefly inherit our handle.
            let copied =
                Command::new("cp").arg("-p").arg(fake.0.join("source")).arg(fake.cli()).status();
            assert!(copied.unwrap().success());
            fake.write("node", node);
            fake.write("lan", &lan.to_string());
            fake
        }

        pub(crate) fn cli(&self) -> PathBuf {
            self.0.join("tailscale")
        }

        fn state(&self) -> PathBuf {
            self.0.join("state/exit-node.json")
        }

        fn nodes(&self) -> ExitNodes {
            ExitNodes::with_timeout(Cli(self.cli()), self.state(), Duration::from_millis(300))
        }

        fn write(&self, file: &str, text: &str) {
            fs::write(self.0.join(file), text).unwrap();
        }

        pub(crate) fn read(&self, file: &str) -> String {
            fs::read_to_string(self.0.join(file)).unwrap_or_default()
        }

        /// Leaves things as if the app had crashed while using `node`.
        async fn crash(&self, node: &str) {
            let nodes = self.nodes();
            let guard = nodes.acquire(node).await.unwrap();
            let (state, current, lan) =
                (fs::read(self.state()).unwrap(), self.read("node"), self.read("lan"));
            drop(guard);
            fs::write(self.state(), state).unwrap();
            self.write("node", &current);
            self.write("lan", &lan);
            self.write("log", "");
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn error<T>(result: Result<T>) -> String {
        format!("{:#}", result.err().expect("should fail"))
    }

    #[test]
    fn parses_status() {
        let json = br#"{"BackendState": "Running", "Health": null,
            "Self": {"ID": "a", "HostName": "Desk", "DNSName": "desk.example.ts.net.",
                "OS": "linux", "UserID": 7, "TailscaleIPs": ["100.64.0.9", "fd7a::9"],
                "Online": true},
            "Peer": {
                "k1": {"ID": "b", "HostName": "localhost", "DNSName": "phone.example.ts.net.",
                    "UserID": 7, "TailscaleIPs": null, "Tags": null, "ExitNode": true},
                "k2": {"ID": "c", "HostName": "box", "DNSName": "", "UserID": 7,
                    "Tags": ["tag:server"], "ExitNodeOption": true},
                "k3": {}}}"#;
        let peers = parse_status(json).unwrap();
        let names: Vec<_> = peers.iter().map(|p| (p.name.as_str(), p.same_user)).collect();
        assert_eq!(names, [("", false), ("box", false), ("desk", true), ("phone", true)]);
        assert!(peers[1].is_exit_node_option && peers[3].is_exit_node_active);
        assert!(peers[2].is_self && peers[2].online && !peers[3].is_self);
        assert_eq!(peers[2].dns_name, "desk.example.ts.net");
        assert_eq!(peers[2].ips, ["100.64.0.9", "fd7a::9"]);

        assert!(
            parse_status(br#"{"BackendState": "Running", "Self": null, "Peer": null}"#).is_ok()
        );
        let stopped = parse_status(br#"{"BackendState": "Stopped"}"#);
        assert_eq!(error(stopped), "Tailscale is not running");
    }

    #[tokio::test]
    async fn switches_once_and_restores_after_the_last_guard() {
        let fake = Fake::new("count", "", false);
        let nodes = fake.nodes();
        let first = nodes.acquire("one").await.unwrap();
        let second = nodes.acquire("one.example.ts.net").await.unwrap();
        assert_eq!((fake.read("node"), fake.read("lan")), (ONE.into(), "true".into()));
        let conflict = error(nodes.acquire(TWO).await);
        assert!(conflict.contains("one") && conflict.contains("two"), "{conflict}");

        drop(first);
        assert_eq!(fake.read("node"), ONE);
        drop(second);
        assert_eq!(
            fake.read("log"),
            "--exit-node=100.64.0.1 --exit-node-allow-lan-access=true\n\
             --exit-node= --exit-node-allow-lan-access=false\n"
        );
        assert!(!fake.state().exists());

        drop(nodes.acquire("two").await.unwrap());
        assert_eq!(fake.read("node"), "");
    }

    #[tokio::test]
    async fn waits_for_background_release() {
        let fake = Fake::new("background", "", true);
        let nodes = fake.nodes();
        for node in ["one", "two", "one"] {
            nodes.acquire(node).await.unwrap().release_in_background();
        }
        drop(nodes.acquire("two").await.unwrap());
        assert_eq!(fake.read("node"), "");
    }

    #[tokio::test]
    async fn restores_other_exit_nodes() {
        for previous in [TWO, "auto:any"] {
            let fake = Fake::new("previous", previous, true);
            drop(fake.nodes().acquire("one").await.unwrap());
            let log = format!("--exit-node={ONE}\n--exit-node={previous}\n");
            assert_eq!(fake.read("log"), log);
        }
    }

    #[tokio::test]
    async fn leaves_the_users_choice_alone() {
        let fake = Fake::new("choice", ONE, false);
        let nodes = fake.nodes();
        drop(nodes.acquire("one").await.unwrap());
        assert_eq!(fake.read("log"), "", "was active already");

        let guard = nodes.acquire("two").await.unwrap();
        fake.write("node", "");
        drop(guard);
        assert_eq!((fake.read("node"), fake.read("lan")), ("".into(), "false".into()));
        assert!(!fake.state().exists());

        // A new connection needs the node again after the user has changed it.
        let old = nodes.acquire("two").await.unwrap();
        fake.write("node", ONE);
        let new = nodes.acquire("two").await.unwrap();
        assert_eq!(fake.read("node"), TWO);
        drop(old);
        assert_eq!(fake.read("node"), TWO);
        drop(new);
        assert_eq!((fake.read("node"), fake.read("lan")), (ONE.into(), "false".into()));
    }

    #[test]
    fn concurrent_acquires_share_one_switch() {
        let fake = Fake::new("concurrent", "", true);
        let nodes = fake.nodes();
        let acquire = || {
            let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
            let guard = runtime.block_on(nodes.acquire("one")).unwrap();
            assert_eq!(fake.read("node"), ONE);
            guard
        };
        let guards: Vec<_> = thread::scope(|scope| {
            let threads: Vec<_> = (0..5).map(|_| scope.spawn(acquire)).collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        assert_eq!(fake.read("log").lines().count(), 1);
        drop(guards);
        assert_eq!(fake.read("node"), "");
    }

    #[tokio::test]
    async fn failures_change_nothing() {
        let fake = Fake::new("failures", TWO, false);
        let nodes = fake.nodes();
        assert!(error(nodes.acquire("nowhere").await).contains("not in your tailnet"));
        assert!(error(nodes.acquire("off").await).contains("offline"));
        assert!(error(nodes.acquire("plain").await).contains("does not offer"));
        assert_eq!(fake.read("log"), "");

        fake.write("stuck", "");
        assert!(error(nodes.acquire("one").await).contains("in time"));
        assert_eq!((fake.read("node"), fake.read("lan")), (TWO.into(), "false".into()));
        assert!(!fake.state().exists());

        fake.write("denied", "");
        let denied = error(nodes.acquire("one").await);
        assert!(denied.starts_with("Tailscale does not let you"), "{denied}");
        assert!(!fake.state().exists());

        let missing = ExitNodes::new(Cli(fake.0.join("missing")), &fake.0);
        assert_eq!(error(missing.acquire("one").await), "Tailscale is not installed");
    }

    #[tokio::test]
    async fn cancelled_acquire_is_undone() {
        let fake = Fake::new("cancel", "", true);
        let nodes = fake.nodes();
        let acquire = nodes.acquire("one");
        assert!(tokio::time::timeout(Duration::ZERO, acquire).await.is_err());
        let start = Instant::now();
        // It logs before it switches.
        while fake.read("log").lines().count() < 2 || !fake.read("node").is_empty() {
            assert!(start.elapsed() < Duration::from_secs(10));
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[tokio::test]
    async fn restore_now_ends_all_use() {
        let fake = Fake::new("quit", TWO, true);
        let nodes = fake.nodes();
        let guard = nodes.acquire("one").await.unwrap();
        nodes.restore_now().unwrap();
        assert_eq!(fake.read("node"), TWO);
        drop(guard);
        assert_eq!(fake.read("log").lines().count(), 2);
        assert!(nodes.acquire("one").await.is_err());
    }

    #[tokio::test]
    async fn other_processes_are_not_crashes() {
        let fake = Fake::new("processes", "", true);
        let guard = fake.nodes().acquire("one").await.unwrap();
        let other = fake.nodes();
        assert!(other.leftover().await.is_none());
        assert!(error(other.acquire("two").await).contains("another running Milliways"));
        drop(other.acquire("one").await.unwrap());
        assert_eq!(fake.read("node"), ONE);
        drop(guard);
        assert_eq!(fake.read("node"), "");
    }

    #[tokio::test]
    async fn offers_to_restore_after_a_crash() {
        let fake = Fake::new("crash", TWO, false);
        let settings = || (fake.read("node"), fake.read("lan"));
        let nodes = fake.nodes();

        fake.crash("one").await;
        let leftover = nodes.leftover().await.unwrap();
        assert_eq!((leftover.managed.as_str(), leftover.previous.as_deref()), ("one", Some("two")));
        leftover.restore().await.unwrap();
        assert_eq!(settings(), (TWO.into(), "false".into()));
        assert!(nodes.leftover().await.is_none());

        fake.crash("one").await;
        nodes.leftover().await.unwrap().dismiss().await.unwrap();
        assert_eq!(settings(), (ONE.into(), "true".into()));
        assert!(nodes.leftover().await.is_none());

        fake.write("node", TWO);
        fake.crash("one").await;
        fake.write("node", "");
        assert!(nodes.leftover().await.is_none(), "changed since");
        assert!(!fake.state().exists());
    }

    #[tokio::test]
    async fn connecting_before_the_leftover_is_settled() {
        let fake = Fake::new("adopt", "", true);
        let nodes = fake.nodes();

        // The same node: restored after use, unless dismissed.
        fake.crash("one").await;
        let leftover = nodes.leftover().await.unwrap();
        let guard = nodes.acquire("one").await.unwrap();
        leftover.restore().await.unwrap();
        assert_eq!(fake.read("node"), ONE);
        drop(guard);
        assert_eq!(fake.read("node"), "");

        fake.crash("one").await;
        let leftover = nodes.leftover().await.unwrap();
        let guard = nodes.acquire("one").await.unwrap();
        leftover.dismiss().await.unwrap();
        drop(guard);
        assert_eq!(fake.read("node"), ONE);

        // Another node: the setting from before the crash is restored.
        fake.write("node", "");
        fake.crash("one").await;
        let leftover = nodes.leftover().await.unwrap();
        let guard = nodes.acquire("two").await.unwrap();
        leftover.restore().await.unwrap();
        assert_eq!(fake.read("node"), TWO);
        drop(guard);
        assert_eq!(fake.read("node"), "");
    }

    /// Switches this computer's real exit node on for a few seconds:
    /// `MILLIWAYS_EXIT_NODE=name MILLIWAYS_LAN=host:port cargo test -- --ignored real_exit_node`
    #[tokio::test]
    #[ignore = "changes this computer's network settings"]
    async fn real_exit_node() {
        let node = std::env::var("MILLIWAYS_EXIT_NODE").unwrap();
        let active = async || {
            Cli::find().devices().await.unwrap().into_iter().find(|p| p.is_exit_node_active)
        };
        let before = active().await;
        let state = std::env::temp_dir().join(format!("milliways-real-{}", uuid::Uuid::new_v4()));
        let nodes = ExitNodes::new(Cli::find(), &state);

        let started = Instant::now();
        let guard = nodes.acquire(&node).await.unwrap();
        println!("on after {:?}", started.elapsed());
        assert_eq!(active().await.unwrap().name, node);
        if let Ok(address) = std::env::var("MILLIWAYS_LAN") {
            let connecting = tokio::net::TcpStream::connect(&address);
            tokio::time::timeout(Duration::from_secs(5), connecting).await.unwrap().unwrap();
            println!("local network reachable");
        }
        tokio::task::spawn_blocking(move || drop(guard)).await.unwrap();
        println!("restored after {:?}", started.elapsed());
        assert_eq!(active().await, before);
        let _ = fs::remove_dir_all(state);
    }
}
