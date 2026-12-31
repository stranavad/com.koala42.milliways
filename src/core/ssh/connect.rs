//! Reaching a server: exit node, jump hosts, address fallback, host keys, login.

use std::borrow::Cow;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context as _, anyhow};
use futures::future::{BoxFuture, FutureExt as _, Shared, join_all};
use futures::stream::{self, StreamExt as _};
use russh::client::{self, DisconnectReason, Handle};
use russh::keys::{Algorithm, HashAlg, PublicKey, PublicKeyOrCertificate, known_hosts};
use russh::{ChannelMsg, ChannelStream, Disconnect};
use tokio::sync::watch;
use tokio::time::{Instant, sleep_until, timeout};
use tokio_util::sync::{CancellationToken, DropGuard};
use zeroize::Zeroizing;

use super::address::{Address, Stream};
use super::auth::{Memory, authenticate};
use super::config::{Plan, Resolved, Target};
use super::{Error, Question, Step, Ui};
use crate::core::gcloud::Gcloud;
use crate::core::tailscale::ExitNodes;

const PATIENT: Duration = Duration::from_secs(15);
/// Behind a jump host, while another address is left to try.
const HASTY: Duration = Duration::from_millis(1500);
/// How long an address is preferred before the next one is tried at the same time.
const HEAD_START: Duration = Duration::from_millis(300);
/// For the handshake, which takes several round trips.
const HANDSHAKE: Duration = Duration::from_secs(30);
/// While another address is left to try.
const HASTY_HANDSHAKE: Duration = Duration::from_secs(5);

/// Unread output a server may send to a terminal. It is what still scrolls by after Ctrl+C, so
/// on a slow line it must be small; a fast one hardly notices.
pub const NARROW: u32 = 64 * 1024;
/// Allows for full speed on fast lines with a long delay.
pub const WIDE: u32 = 8 << 20;
const MAX_HOPS: usize = 8;
/// How long a server that answered waits for a provider to tell under which names it is known.
const LOOKUP: Duration = Duration::from_secs(5);
const GOODBYE: Duration = Duration::from_secs(2);

const SCRIPT_TIMEOUT: Duration = Duration::from_secs(20);
const SCRIPT_LIMIT: usize = 1 << 20;

/// A saved password on its way from the keychain, which may ask the user to unlock it.
pub type Lookup = Pin<Box<dyn Future<Output = Option<Zeroizing<String>>> + Send>>;

/// What connections need from the rest of the app.
pub trait Services: Send + Sync {
    fn password(&self, host_id: &str) -> Lookup;

    /// For machines behind Google's IAP.
    fn gcloud(&self) -> Gcloud;

    /// `None` if Tailscale is unavailable.
    fn exit_nodes(&self) -> Option<&ExitNodes> {
        None
    }

    /// Used instead of `~/.ssh/config`, if any.
    fn ssh_config(&self) -> Option<&Path>;
}

/// A logged-in connection, along with everything it depends on.
pub struct Connection {
    pub handle: Handle<Client>,
    /// Cancelled when the connection ends, for whatever reason.
    pub closed: CancellationToken,
    _jump: Option<Box<Connection>>,
}

impl Connection {
    /// Connects from the server to a port there or elsewhere.
    pub async fn open_port(
        &self,
        host: &str,
        port: u16,
    ) -> Result<ChannelStream<client::Msg>, russh::Error> {
        let channel = self.handle.channel_open_direct_tcpip(host, port.into(), "127.0.0.1", 0);
        Ok(channel.await?.into_stream())
    }

    /// Runs a script of `sh` on the server and returns what it prints.
    pub async fn run(&self, script: &str) -> Result<String, Error> {
        let output = timeout(SCRIPT_TIMEOUT, self.run_unlimited(script)).await;
        output.unwrap_or_else(|_| Err(Error::Unreachable("the server does not answer".into())))
    }

    async fn run_unlimited(&self, script: &str) -> Result<String, Error> {
        let mut channel = self.handle.channel_open_session().await?;
        // Through its input, as the user's own shell may be another kind and quote differently.
        channel.exec(true, "sh").await?;
        channel.data(script.as_bytes()).await?;
        channel.eof().await?;
        let mut output = Vec::new();
        while let Some(message) = channel.wait().await {
            if let ChannelMsg::Data { data } = message {
                output.extend_from_slice(&data);
                if output.len() > SCRIPT_LIMIT {
                    break;
                }
            }
        }
        Ok(String::from_utf8_lossy(&output).into_owned())
    }

    /// Says goodbye, unless the connection is stuck.
    pub async fn disconnect(&self) {
        let goodbye = self.handle.disconnect(Disconnect::ByApplication, "", "en");
        let _ = timeout(GOODBYE, goodbye).await;
    }
}

type Opening<'a> = Pin<Box<dyn Future<Output = Result<Connection, Error>> + Send + 'a>>;

pub fn open<'a>(
    plan: &'a Plan,
    services: &'a dyn Services,
    memory: &'a mut Memory,
    ui: &'a Ui,
    window: u32,
) -> Opening<'a> {
    open_hop(plan, services, memory, ui, window, 0)
}

/// Boxed, as jump hosts make it recursive.
fn open_hop<'a>(
    plan: &'a Plan,
    services: &'a dyn Services,
    memory: &'a mut Memory,
    ui: &'a Ui,
    window: u32,
    depth: usize,
) -> Opening<'a> {
    Box::pin(async move {
        if depth > MAX_HOPS {
            return Err(anyhow!("too many jump hosts").into());
        }
        if plan.addresses.is_empty() {
            return Err(anyhow!("no address").into());
        }
        let gcloud = services.gcloud();
        let resolve = |target: &Target| Candidate::new(target, services.ssh_config(), &gcloud);
        let candidates: Vec<Candidate> = plan.addresses.iter().map(resolve).collect();
        // At once, as the keys known under one address matter when connecting to another. What
        // fails is reported when its turn comes.
        let direct = candidates.iter().filter(|c| c.address.is_direct());
        join_all(direct.map(|c| c.resolved.clone())).await;
        let jump = match find_jump(plan, &candidates).await? {
            Some(jump) => {
                let ui = ui.through(jump.name());
                Some(Box::new(open_hop(&jump, services, memory, &ui, window, depth + 1).await?))
            }
            None => {
                // Only the hop dialed directly goes through the exit node.
                if let Some(node) = &plan.exit_node {
                    memory.use_exit_node(node, services, ui).await?;
                }
                None
            }
        };
        // Nobody may be watching a reconnect, so it never accepts a new key.
        let policy = if memory.reconnecting { Policy::KnownOnly } else { Policy::AskIfUnknown };
        let known = Arc::new(KnownKeys(candidates));
        let dialer = Dialer { jump: jump.as_deref(), gcloud, known, window, ui };
        let Reached { mut handle, closed, address } = dialer.reach(policy).await?;
        let login = format!("{}@{}", address.user, address.address.name());
        ui.step(Step::LogIn(login)).await;
        let host_id = plan.host_id.as_deref();
        let result = authenticate(&mut handle, &address, host_id, services, memory, ui).await;
        result.map_err(|e| match (e, address.address.login_hint()) {
            (Error::Rejected(e), Some(hint)) => Error::Rejected(format!("{e}. {hint}")),
            (e, _) => e,
        })?;
        Ok(Connection { handle, closed, _jump: jump })
    })
}

/// The server to connect through: a saved one, or else that of `~/.ssh/config`.
async fn find_jump<'a>(
    plan: &'a Plan,
    candidates: &[Candidate],
) -> Result<Option<Cow<'a, Plan>>, Error> {
    if let Some(jump) = &plan.jump {
        return Ok(Some(Cow::Borrowed(jump)));
    }
    let Some(first) = candidates.iter().find(|c| c.address.is_direct()) else { return Ok(None) };
    let first = first.resolved.clone().await?;
    let jump = first.proxy_jump.iter().fold(None, |jump, hop| {
        let exit_node = plan.exit_node.clone();
        Some(Box::new(Plan { jump, exit_node, ..Plan::from(hop.clone()) }))
    });
    Ok(jump.map(|jump| Cow::Owned(*jump)))
}

/// One address of a server. A provider is asked about it only when it is needed, as that can
/// take a while.
struct Candidate {
    address: Address,
    resolved: Shared<BoxFuture<'static, Result<Arc<Resolved>, Error>>>,
}

impl Candidate {
    fn new(target: &Target, config: Option<&Path>, gcloud: &Gcloud) -> Self {
        let address = target.address.clone();
        let (target, config) = (target.clone(), config.map(Path::to_path_buf));
        let gcloud = gcloud.clone();
        let resolving = async move {
            Address::resolve(&target, config.as_deref(), &gcloud).await.map(Arc::new)
        };
        Self { address, resolved: resolving.boxed().shared() }
    }
}

/// What to do about a server key that is not in `known_hosts`.
#[derive(Clone)]
enum Policy {
    KnownOnly,
    AskIfUnknown,
    /// Ask whether to replace the known key by this one, seen on an earlier connection.
    Replace(Box<PublicKey>),
}

/// What all attempts to reach one server share.
struct Dialer<'a> {
    jump: Option<&'a Connection>,
    gcloud: Gcloud,
    known: Arc<KnownKeys>,
    window: u32,
    ui: &'a Ui,
}

/// A server with an acceptable key, not logged in to yet.
struct Reached {
    handle: Handle<Client>,
    /// See [`Connection::closed`].
    closed: CancellationToken,
    address: Arc<Resolved>,
}

/// A server that has another key than before.
struct Mismatch {
    address: Arc<Resolved>,
    /// `None` if it may not be accepted anyway.
    key: Option<PublicKey>,
    reason: String,
}

impl Dialer<'_> {
    /// Returns the first address where a server with an acceptable key answers.
    async fn reach(&self, policy: Policy) -> Result<Reached, Error> {
        let candidates = &self.known.0;
        let last = candidates.len() - 1;
        let attempts = candidates.iter().enumerate().map(|(i, c)| self.attempt(c, i, i == last));
        let attempts: Vec<_> = attempts.collect();
        // Several at once through a jump host would be no faster.
        let at_once = if self.jump.is_some() { 1 } else { attempts.len() };
        let mut left = attempts.len();
        let mut attempts = std::pin::pin!(stream::iter(attempts).buffer_unordered(at_once));
        let mut mismatches = Vec::new();
        let mut failures = Vec::new();
        while let Some(attempt) = attempts.next().await {
            left -= 1;
            let error = match attempt {
                Ok((address, stream)) => {
                    let patience = if left == 0 { HANDSHAKE } else { HASTY_HANDSHAKE };
                    let changed = Arc::new(OnceLock::new());
                    match self.greet(&address, stream, patience, policy.clone(), &changed).await {
                        Ok((handle, closed)) => return Ok(Reached { handle, closed, address }),
                        Err(Error::KeyMismatch(reason)) => {
                            self.ui.status(&reason).await;
                            let key = changed.get().cloned();
                            mismatches.push(Mismatch { address, key, reason });
                            continue;
                        }
                        Err(e) => e,
                    }
                }
                Err(e) => e,
            };
            let Error::Unreachable(e) = error else { return Err(error) };
            if left > 0 {
                self.ui.status(format!("{e}; trying the next address")).await;
            }
            failures.push(e);
        }
        if mismatches.is_empty() {
            return Err(Error::Unreachable(failures.join("; ")));
        }
        self.settle(mismatches, policy).await
    }

    /// Nothing is left but servers whose key has changed.
    async fn settle(&self, mismatches: Vec<Mismatch>, policy: Policy) -> Result<Reached, Error> {
        for Mismatch { address, .. } in &mismatches {
            if address.address.was_replaced(address, &self.gcloud).await {
                return Err(address.unreachable("it was just created anew; connect once more"));
            }
        }
        // The address that is preferred.
        let Some(Mismatch { address, key, reason }) = mismatches.into_iter().next() else {
            return Err(anyhow!("no address").into());
        };
        let (Some(key), Policy::AskIfUnknown) = (key, policy) else {
            return Err(Error::KeyMismatch(reason));
        };
        let stream = self.connect(&address, PATIENT).await?;
        let (policy, changed) = (Policy::Replace(Box::new(key)), Arc::default());
        let (handle, closed) = self.greet(&address, stream, HANDSHAKE, policy, &changed).await?;
        Ok(Reached { handle, closed, address })
    }

    async fn attempt(
        &self,
        candidate: &Candidate,
        position: usize,
        last: bool,
    ) -> Result<(Arc<Resolved>, Box<dyn Stream>), Error> {
        if self.jump.is_none() {
            tokio::time::sleep(HEAD_START * position as u32).await;
        }
        if let Some((service, _)) = candidate.address.provider() {
            let name = candidate.address.name();
            self.ui.status(format!("Asking {service} about {name} ...")).await;
        }
        let address = candidate.resolved.clone().await?;
        let patience = if self.jump.is_none() || last { PATIENT } else { HASTY };
        let stream = self.connect(&address, patience).await?;
        Ok((address, stream))
    }

    async fn connect(
        &self,
        address: &Resolved,
        patience: Duration,
    ) -> Result<Box<dyn Stream>, Error> {
        self.ui.step(Step::Reach(address.place())).await;
        let stream = address.address.dial(address.port, self.jump, &self.gcloud, patience).await;
        stream.map_err(|e| address.unreachable(&e))
    }

    /// The handshake, up to and including the check of the server's key. Also returns a token that
    /// is cancelled when the connection ends.
    async fn greet(
        &self,
        address: &Resolved,
        stream: Box<dyn Stream>,
        patience: Duration,
        policy: Policy,
        changed: &Arc<OnceLock<PublicKey>>,
    ) -> Result<(Handle<Client>, CancellationToken), Error> {
        self.ui.step(Step::Key(address.place())).await;
        let (asking, mut asked) = watch::channel(false);
        let mut config = client::Config::default();
        config.keepalive_interval = Some(Duration::from_secs(10));
        config.keepalive_max = 3;
        config.window_size = self.window;
        config.preferred.key = preferred(&self.known.so_far()?, &config.preferred.key);
        let config = Arc::new(config);
        let closed = CancellationToken::new();
        let client = Client {
            address: address.clone(),
            known: self.known.clone(),
            policy,
            changed: changed.clone(),
            asking,
            ui: self.ui.clone(),
            _closed: closed.clone().drop_guard(),
        };
        let handshake = client::connect_stream(config, stream, client);
        tokio::pin!(handshake);
        let mut deadline = Instant::now() + patience;
        let handle = loop {
            tokio::select! {
                result = &mut handshake => break result.map_err(|e| match e {
                    Error::Unreachable(e) => address.unreachable(&e),
                    e => e,
                })?,
                // The user may take long to read a fingerprint; that is not the server's fault.
                Ok(()) = asked.changed() => deadline = Instant::now() + patience,
                _ = sleep_until(deadline), if !*asked.borrow() => {
                    return Err(address.unreachable("the server does not answer"));
                }
            }
        };
        Ok((handle, closed))
    }
}

impl Resolved {
    fn unreachable(&self, reason: &str) -> Error {
        Error::Unreachable(format!("cannot reach {}: {reason}", self.place()))
    }
}

#[derive(Debug, PartialEq)]
enum Verdict {
    Known,
    Unknown,
    Changed { expected: String },
}

/// The keys recorded for any address of one server.
struct KnownKeys(Vec<Candidate>);

impl KnownKeys {
    /// Those of addresses that have been looked up by now.
    fn so_far(&self) -> Result<Vec<PublicKey>, Error> {
        let found = self.0.iter().filter_map(|c| c.resolved.peek()?.as_ref().ok());
        recorded_keys(found.map(|address| &**address))
    }

    /// Also those of addresses still being looked up, if that does not take too long.
    async fn all(&self) -> Result<Vec<PublicKey>, Error> {
        let _ = timeout(LOOKUP, self.addresses()).await;
        self.so_far()
    }

    /// Without those that could not be looked up.
    async fn addresses(&self) -> Vec<Arc<Resolved>> {
        join_all(self.0.iter().map(|c| c.resolved.clone())).await.into_iter().flatten().collect()
    }

    /// Forgets all recorded keys of the server. OpenSSH's own tool also handles hashed names
    /// and leaves a backup.
    async fn forget(&self) -> anyhow::Result<()> {
        for address in self.addresses().await {
            let name = match address.host_key_name() {
                (host, 22) => host.to_string(),
                (host, port) => format!("[{host}]:{port}"),
            };
            for file in &address.known_hosts {
                // Others may not be writable, and need not be.
                if keys_in(&address, file)?.is_empty() {
                    continue;
                }
                let mut command = tokio::process::Command::new("ssh-keygen");
                command.arg("-R").arg(&name).arg("-f").arg(file);
                let out = command.output().await.context("could not run ssh-keygen")?;
                let problem = String::from_utf8_lossy(&out.stderr);
                anyhow::ensure!(
                    out.status.success(),
                    "cannot remove the old key from {}: {}",
                    file.display(),
                    problem.trim()
                );
            }
        }
        Ok(())
    }
}

fn recorded_keys<'a>(
    addresses: impl Iterator<Item = &'a Resolved>,
) -> Result<Vec<PublicKey>, Error> {
    let mut all = Vec::new();
    for address in addresses {
        for file in &address.known_hosts {
            all.extend(keys_in(address, file)?);
        }
    }
    Ok(all)
}

/// Keys that a `known_hosts` file has for an address.
fn keys_in(address: &Resolved, file: &Path) -> anyhow::Result<Vec<PublicKey>> {
    let (host, port) = address.host_key_name();
    let keys = known_hosts::known_host_keys_path(host, port, file)
        .with_context(|| format!("reading {}", file.display()))?;
    Ok(keys.into_iter().map(|(_, key)| key).collect())
}

fn check(known: &[PublicKey], offered: &PublicKey) -> Verdict {
    if known.iter().any(|k| k.key_data() == offered.key_data()) {
        return Verdict::Known;
    }
    let same_type = |k: &&PublicKey| family(&k.algorithm()) == family(&offered.algorithm());
    match known.iter().find(same_type) {
        Some(k) => Verdict::Changed { expected: k.fingerprint(HashAlg::Sha256).to_string() },
        None => Verdict::Unknown,
    }
}

/// Asks for the key types already known, which is the only way to recognize the server.
fn preferred(known: &[PublicKey], defaults: &[Algorithm]) -> Cow<'static, [Algorithm]> {
    let known: Vec<_> = known.iter().map(|k| family(&k.algorithm())).collect();
    let mut algorithms = defaults.to_vec();
    algorithms.sort_by_key(|a| !known.contains(&family(a)));
    algorithms.into()
}

/// RSA keys are the same whatever hash they sign with.
fn family(algorithm: &Algorithm) -> String {
    if algorithm.clone().is_rsa() { "ssh-rsa".into() } else { algorithm.to_string() }
}

pub struct Client {
    address: Resolved,
    known: Arc<KnownKeys>,
    policy: Policy,
    /// Set to an offered key that conflicts with the known one.
    changed: Arc<OnceLock<PublicKey>>,
    /// The user is being asked, so time does not matter.
    asking: watch::Sender<bool>,
    ui: Ui,
    /// Dropped with the connection.
    _closed: DropGuard,
}

impl Client {
    /// Waits for something that is not the server's fault.
    async fn meanwhile<T>(&self, work: impl Future<Output = T>) -> T {
        self.asking.send_replace(true);
        let result = work.await;
        self.asking.send_replace(false);
        result
    }

    async fn ask(&self, question: Question, text: &str) -> Result<String, Error> {
        let answer = self.meanwhile(self.ui.ask(question, text, false)).await;
        Ok(answer?.trim().to_string())
    }

    fn learn(&self, key: &PublicKey) -> Result<(), Error> {
        let (host, port) = self.address.host_key_name();
        if let Some(file) = self.address.known_hosts.first() {
            known_hosts::learn_known_hosts_path(host, port, key, file)
                .with_context(|| format!("saving host key to {}", file.display()))?;
        }
        Ok(())
    }
}

impl client::Handler for Client {
    type Error = Error;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, Error> {
        let PublicKeyOrCertificate::PublicKey { key, .. } = key else {
            return Err(anyhow!("host certificates are not supported").into());
        };
        let place = self.address.place();
        let offered = key.fingerprint(HashAlg::Sha256);
        if check(&self.known.so_far()?, key) == Verdict::Known {
            return Ok(true);
        }
        // Another address, still being looked up, may be known by this key.
        let known = self.meanwhile(self.known.all()).await?;
        match check(&known, key) {
            Verdict::Known => return Ok(true),
            Verdict::Changed { expected } => {
                let error = || {
                    Error::KeyMismatch(format!(
                        "the key of {place} has changed: it was {expected}, now it is {offered}"
                    ))
                };
                // Only the very key that was reported before may be accepted.
                let Policy::Replace(seen) = &self.policy else {
                    let _ = self.changed.set(key.clone());
                    return Err(error());
                };
                if seen.key_data() != key.key_data() {
                    return Err(error());
                }
                let question = Question::ChangedKey { before: expected, now: offered.to_string() };
                let text = "Type \"replace\" to trust the new key: ";
                if self.ask(question, text).await? != Question::REPLACE {
                    return Err(Error::KeyMismatch("the new key was not accepted".into()));
                }
                self.known.forget().await?;
            }
            // With another type of key known, this could be someone else avoiding that one.
            Verdict::Unknown if self.address.accept_unknown && known.is_empty() => {}
            Verdict::Unknown if matches!(self.policy, Policy::KnownOnly) => {
                return Err(Error::KeyMismatch(format!(
                    "{place} has a key that is not known, {offered}; connect again to check it"
                )));
            }
            Verdict::Unknown => {
                let question = Question::NewKey {
                    algorithm: key.algorithm().to_string(),
                    fingerprint: offered.to_string(),
                    familiar: !known.is_empty(),
                };
                if self.ask(question, "Trust it? (yes/no): ").await? != Question::TRUST {
                    return Err(anyhow!("the server's key was not trusted").into());
                }
            }
        }
        self.learn(key)?;
        Ok(true)
    }

    async fn disconnected(&mut self, reason: DisconnectReason<Error>) -> Result<(), Error> {
        match reason {
            DisconnectReason::ReceivedDisconnect(info) => {
                self.ui.status(format!("Server closed the connection: {}", info.message)).await;
                Ok(())
            }
            DisconnectReason::Error(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use russh::keys::PrivateKey;

    use super::*;

    #[test]
    fn judges_keys_across_addresses() {
        let new = |a| PrivateKey::random(&mut rand::rng(), a).unwrap().public_key().clone();
        let (known, other) = (new(Algorithm::Ed25519), new(Algorithm::Ed25519));
        let p256 = new(Algorithm::Ecdsa { curve: russh::keys::EcdsaCurve::NistP256 });
        let keys = [known.clone()];
        assert_eq!(check(&keys, &known), Verdict::Known);
        assert!(matches!(check(&keys, &other), Verdict::Changed { .. }));
        assert_eq!(check(&keys, &p256), Verdict::Unknown);
        let order = preferred(&keys, &[p256.algorithm(), Algorithm::Ed25519]);
        assert_eq!(order[0], Algorithm::Ed25519);
    }
}
