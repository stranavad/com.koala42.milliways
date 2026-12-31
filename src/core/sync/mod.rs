//! Manual sync of hosts, snippets and passwords between two computers of one person.
//!
//! One side listens and shows a code, the other connects. Wire format:
//!
//! 1. Both send magic, protocol version and device id.
//! 2. The connecting side asks to use the stored pairing key, or starts SPAKE2 with
//!    the code; the listener answers or rejects.
//! 3. A Noise NNpsk0 handshake keyed by that secret, bound to all of the above. It
//!    proves to each side that the other has the secret, and gives forward secrecy.
//! 4. Encrypted: clocks, then data and passwords both ways, then the results.
//!
//! The secret agreed on with a code becomes the pairing key.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use snow::{Builder, HandshakeState, TransportState};
use spake2::{Ed25519Group, Identity, Password as SpakePassword, Spake2};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::core::hosts::{Data, Forward, Host, now};
use crate::core::runtime::runtime;
use crate::core::secrets::{PairingKey, Vault};

pub const PORT: u16 = 28722;
pub const CODE_DIGITS: usize = 8;

const MAGIC: &[u8; 4] = b"TRMS";
/// Raise it when messages or the stored records change.
const PROTOCOL: u8 = 2;
const NOISE: &str = "Noise_NNpsk0_25519_ChaChaPoly_SHA256";

const USE_KEY: u8 = 0;
const USE_CODE: u8 = 1;
const ACCEPTED: u8 = 0;
const REJECTED: u8 = 1;

const MAX_WRONG_CODES: u32 = 3;
/// Slows down guessing.
const WRONG_CODE_DELAY: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 1000 });
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const AUTH_TIMEOUT: Duration = Duration::from_secs(30);
/// Short, because a silent connection keeps others waiting.
const GREETING_TIMEOUT: Duration = Duration::from_secs(5);
/// Per message; the other side may be answering a keychain dialog.
const MESSAGE_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_CLOCK_SKEW_MS: u64 = 60_000;

const MAX_HANDSHAKE_FRAME: usize = 256;
const MAX_NOISE_FRAME: usize = 65535;
const NOISE_TAG: usize = 16;
const MAX_MESSAGE: usize = 16 << 20;

pub enum Event {
    /// Code to show, replacing the previous one.
    Code(String),
    Connected(IpAddr),
    /// The other side is not paired; its user has to enter the code.
    NeedsCode,
    /// The other side entered the right code.
    Paired,
    Synced(Summary),
    /// The listener goes on, unless the channel is closed as well.
    Error(String),
}

#[derive(Debug)]
pub enum Outcome {
    Synced(Summary),
    /// Not paired yet, or one side has lost its key.
    NeedsCode,
    WrongCode,
}

#[derive(Debug, PartialEq)]
pub struct Summary {
    pub here: Changes,
    pub there: Changes,
}

/// What a sync changed on one computer.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Changes {
    pub hosts: Counts,
    pub snippets: Counts,
    pub passwords: usize,
    /// Why passwords or the pairing key could not be read or saved there.
    pub keychain_error: Option<String>,
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Counts {
    pub added: usize,
    pub changed: usize,
    pub deleted: usize,
}

/// Waits for the other computer on [`PORT`] until the receiver is dropped.
pub fn listen(ip: IpAddr, vault: Vault) -> mpsc::Receiver<Event> {
    let (events, receiver) = mpsc::channel(16);
    runtime().spawn(async move {
        match TcpListener::bind((ip, PORT)).await {
            Ok(listener) => serve(listener, &vault, &events).await,
            Err(e) => {
                let _ = events.send(Event::Error(format!("cannot listen on {ip}: {e}"))).await;
            }
        }
    });
    receiver
}

/// Syncs with a computer that is listening. Without a code, uses the stored pairing
/// key. Dropping the receiver cancels.
pub fn sync_with(
    ip: IpAddr,
    code: Option<String>,
    vault: Vault,
) -> oneshot::Receiver<Result<Outcome>> {
    let (mut sender, receiver) = oneshot::channel();
    runtime().spawn(async move {
        let result = tokio::select! {
            result = connect((ip, PORT).into(), code.as_deref(), &vault) => result,
            _ = sender.closed() => return,
        };
        let _ = sender.send(result);
    });
    receiver
}

async fn serve(listener: TcpListener, vault: &Vault, events: &mpsc::Sender<Event>) {
    tokio::select! {
        _ = events.closed() => {}
        Err(e) = accept_loop(listener, vault, events) => {
            let _ = events.send(Event::Error(format!("{e:#}"))).await;
        }
    }
}

/// Handles one connection at a time. Ends only when no code can be made or shown.
async fn accept_loop(
    listener: TcpListener,
    vault: &Vault,
    events: &mpsc::Sender<Event>,
) -> Result<()> {
    let mut code = new_code()?;
    let mut wrong_codes = 0;
    events.send(Event::Code(code.clone())).await?;
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(e) => {
                events.send(Event::Error(e.to_string())).await?;
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        events.send(Event::Connected(peer.ip())).await?;
        let result = match timeout(AUTH_TIMEOUT, admit(stream, &code, vault)).await {
            Err(_) => Err(anyhow!("the other computer did not answer in time")),
            Ok(Err(e)) => Err(e),
            Ok(Ok(Admission::NeedsCode)) => {
                events.send(Event::NeedsCode).await?;
                continue;
            }
            Ok(Ok(Admission::WrongCode)) => {
                wrong_codes += 1;
                if wrong_codes == MAX_WRONG_CODES {
                    wrong_codes = 0;
                    code = new_code()?;
                    events.send(Event::Code(code.clone())).await?;
                }
                tokio::time::sleep(WRONG_CODE_DELAY).await;
                Err(anyhow!("a wrong code was entered"))
            }
            Ok(Ok(Admission::Joined(link))) => {
                if link.new_key.is_some() {
                    events.send(Event::Paired).await?;
                    wrong_codes = 0;
                    code = new_code()?;
                    events.send(Event::Code(code.clone())).await?;
                }
                link.sync(vault).await
            }
        };
        let event = match result {
            Ok(summary) => Event::Synced(summary),
            Err(e) => Event::Error(format!("{e:#}")),
        };
        events.send(event).await?;
    }
}

fn new_code() -> Result<String> {
    let number = getrandom::u64()? % 10u64.pow(CODE_DIGITS as u32);
    Ok(format!("{number:0CODE_DIGITS$}"))
}

async fn connect(peer: SocketAddr, code: Option<&str>, vault: &Vault) -> Result<Outcome> {
    let code: Option<String> = code.map(|c| c.chars().filter(char::is_ascii_digit).collect());
    if code.as_ref().is_some_and(|c| c.len() != CODE_DIGITS) {
        return Ok(Outcome::WrongCode);
    }
    let stream = timeout(CONNECT_TIMEOUT, TcpStream::connect(peer))
        .await
        .map_err(|_| anyhow!("timed out"))
        .and_then(|result| Ok(result?))
        .with_context(|| {
            format!(
                "cannot reach the other computer. Is its Sync page open? If a firewall there \
                 blocks port {PORT}, start the sync from that computer instead"
            )
        })?;
    let admission = timeout(AUTH_TIMEOUT, join(stream, code.as_deref(), vault))
        .await
        .context("the other computer did not answer in time; it may be busy syncing")??;
    match admission {
        Admission::Joined(link) => Ok(Outcome::Synced(link.sync(vault).await?)),
        Admission::NeedsCode => Ok(Outcome::NeedsCode),
        Admission::WrongCode => Ok(Outcome::WrongCode),
    }
}

enum Admission {
    Joined(Box<Link>),
    NeedsCode,
    WrongCode,
}

/// The connecting side of steps 1 to 3.
async fn join(mut stream: TcpStream, code: Option<&str>, vault: &Vault) -> Result<Admission> {
    let (peer, ours, theirs) = greet(&mut stream, AUTH_TIMEOUT, vault).await?;
    let mut request = Zeroizing::new(vec![]);
    let mut key = None;
    let mut spake = None;
    if let Some(code) = code {
        let (state, message) = Spake2::<Ed25519Group>::start_a(
            &SpakePassword::new(code),
            &identity("connecting", &ours),
            &identity("listening", &theirs),
        );
        spake = Some(state);
        request.push(USE_CODE);
        request.extend(message);
    } else {
        key = stored_key(vault, &peer).await?;
        if key.is_none() {
            return Ok(Admission::NeedsCode);
        }
        request.push(USE_KEY);
    }
    let rejected = if code.is_some() { Admission::WrongCode } else { Admission::NeedsCode };

    write_frame(&mut stream, &request).await?;
    let reply = read_frame(&mut stream, MAX_HANDSHAKE_FRAME).await?;
    if reply.first() != Some(&ACCEPTED) {
        return Ok(rejected);
    }
    let new_key = spake.map(|s| finish_spake(s, &reply[1..])).transpose()?;
    let secret = new_key.as_ref().or(key.as_ref()).context("no key")?;

    let prologue = [&ours[..], &theirs, &request, &reply].concat();
    let mut noise = handshake(&prologue, secret)?.build_initiator()?;
    let mut buffer = [0; MAX_HANDSHAKE_FRAME];
    let len = noise.write_message(&[], &mut buffer)?;
    write_frame(&mut stream, &buffer[..len]).await?;
    let reply = read_frame(&mut stream, MAX_HANDSHAKE_FRAME).await?;
    match reply.split_first() {
        Some((&ACCEPTED, message)) if noise.read_message(message, &mut buffer).is_ok() => {}
        _ => return Ok(rejected),
    }
    Ok(Admission::Joined(Box::new(Link::new(stream, noise, peer, new_key)?)))
}

/// The listening side of steps 1 to 3.
async fn admit(mut stream: TcpStream, code: &str, vault: &Vault) -> Result<Admission> {
    let (peer, ours, theirs) = greet(&mut stream, GREETING_TIMEOUT, vault).await?;
    let request = match read_frame(&mut stream, MAX_HANDSHAKE_FRAME).await {
        // It has no key for this device, and hung up to ask for the code.
        Err(e) if is_closed(&e) => return Ok(Admission::NeedsCode),
        request => request?,
    };
    let mut reply = vec![ACCEPTED];
    let (secret, pairing) = match request.split_first() {
        Some((&USE_KEY, [])) => match stored_key(vault, &peer).await? {
            Some(key) => (key, false),
            None => {
                write_frame(&mut stream, &[REJECTED]).await?;
                return Ok(Admission::NeedsCode);
            }
        },
        Some((&USE_CODE, message)) => {
            let (state, answer) = Spake2::<Ed25519Group>::start_b(
                &SpakePassword::new(code),
                &identity("connecting", &theirs),
                &identity("listening", &ours),
            );
            reply.extend(answer);
            (finish_spake(state, message)?, true)
        }
        _ => bail!("unexpected message"),
    };
    write_frame(&mut stream, &reply).await?;

    let prologue = [&theirs[..], &ours, &request, &reply].concat();
    let mut noise = handshake(&prologue, &secret)?.build_responder()?;
    let mut buffer = [0; MAX_HANDSHAKE_FRAME];
    let message = read_frame(&mut stream, MAX_HANDSHAKE_FRAME).await?;
    // Nothing derived from the code is sent before this check, so a guess
    // can be verified only by letting us count it.
    if noise.read_message(&message, &mut buffer).is_err() {
        // It counts also if the other side has hung up already.
        let _ = write_frame(&mut stream, &[REJECTED]).await;
        return Ok(if pairing { Admission::WrongCode } else { Admission::NeedsCode });
    }
    buffer[0] = ACCEPTED;
    let len = noise.write_message(&[], &mut buffer[1..])?;
    if let Err(e) = write_frame(&mut stream, &buffer[..1 + len]).await {
        // Hanging up must not look different for a right guess.
        return if pairing { Ok(Admission::WrongCode) } else { Err(e) };
    }
    Ok(Admission::Joined(Box::new(Link::new(stream, noise, peer, pairing.then_some(secret))?)))
}

fn is_closed(error: &anyhow::Error) -> bool {
    let io = error.root_cause().downcast_ref::<std::io::Error>();
    io.is_some_and(|e| e.kind() == std::io::ErrorKind::UnexpectedEof)
}

type Greeting = [u8; 21];

/// Exchanges magic, version and device ids. Returns the other device's id and both greetings.
async fn greet(
    stream: &mut TcpStream,
    wait: Duration,
    vault: &Vault,
) -> Result<(Uuid, Greeting, Greeting)> {
    stream.set_nodelay(true)?;
    let id = blocking(vault, device_id).await??;
    let mut ours = [0; 21];
    ours[..4].copy_from_slice(MAGIC);
    ours[4] = PROTOCOL;
    ours[5..].copy_from_slice(id.as_bytes());
    stream.write_all(&ours).await?;

    let mut theirs = [0; 21];
    let closed = "the connection was closed";
    timeout(wait, stream.read_exact(&mut theirs[..5]))
        .await
        .context("the other computer did not answer in time")?
        .context(closed)?;
    ensure!(theirs[..4] == MAGIC[..], "the other side is not Milliways");
    ensure!(
        theirs[4] == PROTOCOL,
        "the computers run different versions of Milliways (sync protocol {PROTOCOL} here, {} \
         there); update both",
        theirs[4]
    );
    stream.read_exact(&mut theirs[5..]).await.context(closed)?;
    Ok((Uuid::from_slice(&theirs[5..])?, ours, theirs))
}

/// Random id of this computer, made on first use. Losing it only means pairing again.
fn device_id(vault: &Vault) -> Result<Uuid> {
    let _lock = vault.lock_passwords()?;
    let path = vault.hosts().dir().join("device-id");
    if let Some(id) = fs::read_to_string(&path).ok().and_then(|text| text.trim().parse().ok()) {
        return Ok(id);
    }
    let id = Uuid::new_v4();
    fs::write(&path, id.to_string()).with_context(|| format!("saving {}", path.display()))?;
    Ok(id)
}

/// Without a usable keychain there is no key, and a code is needed each time.
async fn stored_key(vault: &Vault, peer: &Uuid) -> Result<Option<PairingKey>> {
    let peer = peer.to_string();
    blocking(vault, move |vault| vault.pairing_key(&peer).unwrap_or(None)).await
}

/// Distinct for the two roles, so that messages cannot be reflected. The old name of the app stays in
/// it, and in `MAGIC`, as both sides have to agree.
fn identity(role: &str, greeting: &Greeting) -> Identity {
    Identity::new(&[b"terminus sync ", role.as_bytes(), b" ", greeting].concat())
}

fn finish_spake(state: Spake2<Ed25519Group>, message: &[u8]) -> Result<PairingKey> {
    let secret = state.finish(message).map_err(|e| anyhow!("invalid pairing message: {e}"))?;
    let secret = Zeroizing::new(secret);
    Ok(Zeroizing::new(secret.as_slice().try_into()?))
}

fn handshake<'a>(prologue: &'a [u8], secret: &'a PairingKey) -> Result<Builder<'a>> {
    Ok(Builder::new(NOISE.parse()?).prologue(prologue)?.psk(0, secret)?)
}

async fn write_frame(stream: &mut TcpStream, body: &[u8]) -> Result<()> {
    let mut frame = u16::try_from(body.len())?.to_be_bytes().to_vec();
    frame.extend_from_slice(body);
    Ok(stream.write_all(&frame).await?)
}

async fn read_frame(stream: &mut TcpStream, max: usize) -> Result<Vec<u8>> {
    let closed = "the connection was closed";
    let len = stream.read_u16().await.context(closed)? as usize;
    ensure!(len <= max, "message too long");
    let mut body = vec![0; len];
    stream.read_exact(&mut body).await.context(closed)?;
    Ok(body)
}

/// Runs keychain and file access without blocking the network.
async fn blocking<T: Send + 'static>(
    vault: &Vault,
    work: impl FnOnce(&Vault) -> T + Send + 'static,
) -> Result<T> {
    let vault = vault.clone();
    Ok(tokio::task::spawn_blocking(move || work(&vault)).await?)
}

#[derive(Serialize, Deserialize)]
struct Payload {
    data: Data,
    /// None without a usable keychain.
    passwords: Option<Vec<Password>>,
}

#[derive(Serialize, Deserialize)]
struct Password {
    host: String,
    updated_at: u64,
    password: Zeroizing<String>,
}

/// Encrypted connection to an authenticated device.
struct Link {
    stream: TcpStream,
    noise: TransportState,
    peer: Uuid,
    /// To be stored, after pairing with a code.
    new_key: Option<PairingKey>,
}

impl Link {
    fn new(
        stream: TcpStream,
        noise: HandshakeState,
        peer: Uuid,
        new_key: Option<PairingKey>,
    ) -> Result<Self> {
        Ok(Self { stream, noise: noise.into_transport_mode()?, peer, new_key })
    }

    async fn send(&mut self, message: &impl Serialize) -> Result<()> {
        let text = Zeroizing::new(serde_json::to_vec(message)?);
        ensure!(text.len() <= MAX_MESSAGE, "too much data to sync");
        let len = (text.len() as u32).to_be_bytes();
        let write = async {
            let mut buffer = vec![0; MAX_NOISE_FRAME];
            for chunk in [&len[..]].into_iter().chain(text.chunks(MAX_NOISE_FRAME - NOISE_TAG)) {
                let len = self.noise.write_message(chunk, &mut buffer)?;
                write_frame(&mut self.stream, &buffer[..len]).await?;
            }
            Ok(())
        };
        timeout(MESSAGE_TIMEOUT, write).await.context("the other computer stopped responding")?
    }

    async fn recv<T: DeserializeOwned>(&mut self) -> Result<T> {
        let read = async {
            let mut len = [0; 4];
            let frame = read_frame(&mut self.stream, len.len() + NOISE_TAG).await?;
            self.noise.read_message(&frame, &mut len)?;
            let len = u32::from_be_bytes(len) as usize;
            ensure!(len <= MAX_MESSAGE, "message too long");
            let mut text = Zeroizing::new(vec![0; len]);
            let mut filled = 0;
            while filled < len {
                let frame = read_frame(&mut self.stream, MAX_NOISE_FRAME).await?;
                filled += self.noise.read_message(&frame, &mut text[filled..])?;
            }
            // The parser's own error may quote a password.
            serde_json::from_slice(&text).map_err(|_| anyhow!("invalid message"))
        };
        timeout(MESSAGE_TIMEOUT, read).await.context("the other computer stopped responding")?
    }

    /// Step 4.
    async fn sync(mut self, vault: &Vault) -> Result<Summary> {
        // The connecting side speaks first; its handshake message could be a replay,
        // so the listener stores and reveals nothing before an answer to its own.
        let initiator = self.noise.is_initiator();
        if initiator {
            self.send(&now()).await?;
        }
        let skew = self.recv::<u64>().await?.abs_diff(now());
        if !initiator {
            self.send(&now()).await?;
        }

        let mut keychain_error = None;
        if let Some(key) = self.new_key.take() {
            let peer = self.peer.to_string();
            let saved = blocking(vault, move |vault| vault.set_pairing_key(&peer, &key)).await?;
            keychain_error = saved.err().map(|e| format!("{e:#}"));
        }
        ensure!(
            skew <= MAX_CLOCK_SKEW_MS,
            "the clocks of the two computers differ by {} s; set them right and sync again",
            skew / 1000
        );

        let (sent, error) = blocking(vault, collect).await??;
        keychain_error = keychain_error.or(error);
        let received: Payload = if initiator {
            self.send(&sent).await?;
            self.recv().await?
        } else {
            let received = self.recv().await?;
            self.send(&sent).await?;
            received
        };
        ensure!(
            received.data.version == sent.data.version,
            "the computers run different versions of Milliways; update both"
        );

        let mut applied = blocking(vault, move |vault| apply(vault, &sent, received)).await?;
        if let Ok(changes) = &mut applied {
            changes.keychain_error = keychain_error.or(changes.keychain_error.take());
        }
        let report = applied.as_ref().map_err(|e| format!("{e:#}"));
        let reported = self.send(&report).await;
        let here = applied?;
        let confirm = async {
            reported?;
            self.recv::<Result<Changes, String>>().await?.map_err(|e| anyhow!(e))
        };
        let there = confirm.await.context("synced here, but not on the other computer")?;
        Ok(Summary { here, there })
    }
}

/// Everything to send, and why passwords are missing from it, if they are.
fn collect(vault: &Vault) -> Result<(Payload, Option<String>)> {
    let _lock = vault.lock_passwords()?;
    let data = vault.hosts().load()?;
    let mut passwords = vec![];
    for host in data.hosts.iter().filter(|h| !h.deleted) {
        let Some(updated_at) = host.password_updated_at else { continue };
        match vault.password(&host.id) {
            Ok(Some(password)) => {
                passwords.push(Password { host: host.id.clone(), updated_at, password })
            }
            Ok(None) => {}
            Err(e) => return Ok((Payload { data, passwords: None }, Some(format!("{e:#}")))),
        }
    }
    Ok((Payload { data, passwords: Some(passwords) }, None))
}

/// Merges what was received into what is on disk now, which may be newer than `sent`.
fn apply(vault: &Vault, sent: &Payload, received: Payload) -> Result<Changes> {
    let _lock = vault.lock_passwords()?;
    let mut changes = Changes::default();
    let mut times = HashMap::new();
    if let Some(ours) = &sent.passwords {
        let merged = merge(vault.hosts().load()?, received.data.clone());
        let theirs = received.passwords.as_deref().unwrap_or_default();
        let result = apply_passwords(vault, &merged, &sent.data, ours, theirs, &mut times);
        changes.keychain_error = result.err().map(|e| format!("{e:#}"));
        changes.passwords = times.values().flatten().count();
    }
    vault.hosts().update(|data| {
        let mut merged = merge(data.clone(), received.data);
        for host in &mut merged.hosts {
            if let Some(time) = times.get(&host.id) {
                host.password_updated_at = *time;
            }
        }
        // Passwords are counted on their own.
        let plain = |hosts: &[Host]| -> Vec<Host> {
            hosts.iter().map(|h| Host { password_updated_at: None, ..h.clone() }).collect()
        };
        changes.hosts =
            count(&plain(&data.hosts), &plain(&merged.hosts), |h| (&h.id, h.updated_at, h.deleted));
        changes.snippets =
            count(&data.snippets, &merged.snippets, |s| (&s.id, s.updated_at, s.deleted));
        *data = merged;
    })?;
    Ok(changes)
}

/// Brings the keychain in line with the merged hosts. Adds to `times` the new
/// `password_updated_at` of each host whose password was written or is gone.
fn apply_passwords(
    vault: &Vault,
    merged: &Data,
    sent: &Data,
    ours: &[Password],
    theirs: &[Password],
    times: &mut HashMap<String, Option<u64>>,
) -> Result<()> {
    for host in &merged.hosts {
        let time = host.password_updated_at;
        if host.deleted {
            if time.is_some() {
                vault.remove_password(&host.id)?;
                times.insert(host.id.clone(), None);
            }
            continue;
        }
        let same_host = |p: &&Password| p.host == host.id;
        let our = ours.iter().find(same_host).filter(|p| Some(p.updated_at) == time);
        // Recorded but not in the keychain, e.g. removed with another program.
        let gone = time.is_some()
            && our.is_none()
            && sent.hosts.iter().any(|h| h.id == host.id && h.password_updated_at == time);
        let current =
            time.filter(|_| !gone).map(|time| (time, our.map_or("", |p| p.password.as_str())));
        let new = theirs
            .iter()
            .filter(same_host)
            .max_by_key(|p| (p.updated_at, p.password.as_str()))
            .filter(|p| Some((p.updated_at, p.password.as_str())) > current);
        if let Some(new) = new {
            vault.write_password(&host.id, &new.password)?;
            times.insert(host.id.clone(), Some(new.updated_at));
        } else if gone {
            times.insert(host.id.clone(), None);
        }
    }
    Ok(())
}

/// Newest version of each record, sorted by id, so both sides end up the same. Forwards are
/// merged on their own. `password_updated_at` stays as in `local`: it describes that computer's
/// keychain.
pub fn merge(local: Data, remote: Data) -> Data {
    let times: HashMap<String, Option<u64>> =
        local.hosts.iter().map(|h| (h.id.clone(), h.password_updated_at)).collect();
    let mut hosts = [local.hosts, remote.hosts].concat();
    let mut forwards = take_forwards(&mut hosts);
    for host in &mut hosts {
        host.password_updated_at = None;
    }
    let mut hosts = newest(hosts, |h| (&h.id, h.updated_at, h.deleted));
    for host in &mut hosts {
        host.password_updated_at = times.get(&host.id).copied().flatten();
        (host.forwards_updated_at, host.forwards) = forwards.remove(&host.id).unwrap_or_default();
    }
    let snippets = [local.snippets, remote.snippets].concat();
    let snippets = newest(snippets, |s| (&s.id, s.updated_at, s.deleted));
    Data { version: local.version, hosts, snippets, unknown: local.unknown }
}

/// Empties the forwards of all versions and returns the newest of each host, with their time.
/// Without a time, from before it was recorded, the newer host decides.
fn take_forwards(hosts: &mut [Host]) -> HashMap<String, (Option<u64>, Vec<Forward>)> {
    let mut newest = HashMap::new();
    for host in hosts {
        let (forwards, at) = (std::mem::take(&mut host.forwards), host.forwards_updated_at.take());
        let content = serde_json::to_string(&forwards).unwrap_or_default();
        let rank = (at, host.updated_at, host.deleted, content);
        if newest.get(&host.id).is_none_or(|(old, _)| rank > *old) {
            newest.insert(host.id.clone(), (rank, forwards));
        }
    }
    newest.into_iter().map(|(id, (rank, forwards))| (id, (rank.0, forwards))).collect()
}

/// Id, modification time and deletion of a record.
type Key<T> = fn(&T) -> (&str, u64, bool);

/// Equally new versions are ordered by deletion, then by content.
fn newest<T: Serialize>(records: Vec<T>, key: Key<T>) -> Vec<T> {
    let mut by_id = BTreeMap::new();
    for record in records {
        let (id, updated_at, deleted) = key(&record);
        let id = id.to_string();
        let rank = (updated_at, deleted, serde_json::to_string(&record).unwrap_or_default());
        if by_id.get(&id).is_none_or(|(old, _)| rank > *old) {
            by_id.insert(id, (rank, record));
        }
    }
    by_id.into_values().map(|(_, record)| record).collect()
}

fn count<T: PartialEq>(before: &[T], after: &[T], key: Key<T>) -> Counts {
    let before: HashMap<&str, (&T, bool)> = before
        .iter()
        .map(|record| {
            let (id, _, deleted) = key(record);
            (id, (record, deleted))
        })
        .collect();
    let mut counts = Counts::default();
    for record in after {
        let (id, _, deleted) = key(record);
        match (before.get(id), deleted) {
            (None | Some((_, true)), false) => counts.added += 1,
            (Some((_, false)), true) => counts.deleted += 1,
            (Some((old, false)), false) if *old != record => counts.changed += 1,
            _ => {}
        }
    }
    counts
}

#[cfg(test)]
mod tests;
