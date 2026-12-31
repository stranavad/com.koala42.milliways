//! Ports of a server made available on this computer.
//!
//! A tunnel has a connection of its own, so it needs no open terminal, and a large download
//! through it does not slow down typing. The local ports stay open while it reconnects.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::task::{AbortHandle, JoinSet};
use tokio::time::{sleep, timeout};

use super::containers::{self, Addresses, Container};
use super::hosts::{Destination, Forward};
use super::ssh::{Connection, Keeper, LoginEvent, Lost, Plan, Services, runtime, sanitize};

/// Prints listening TCP ports: `ss` on Linux, `lsof` on macOS and BSD.
const FIND: &str = "ss -Hltnp 2>/dev/null || lsof +c0 -nP -iTCP -sTCP:LISTEN 2>/dev/null";

pub enum Command {
    /// List the server's ports; answered by [`Event::Found`] once connected.
    Find,
    Open(Forward),
    Close(Forward),
    /// Connect now instead of waiting, or again after giving up.
    Retry,
}

pub enum Event {
    Login(LoginEvent),
    Connected,
    /// Open ports stay open. Gave up unless `retrying`.
    Lost {
        reason: String,
        retrying: bool,
    },
    Found(Vec<Listening>),
    /// Reachable at this port of this computer, which differs from the wanted one if that is
    /// taken.
    Opened(Forward, Result<u16, String>),
}

impl From<LoginEvent> for Event {
    fn from(event: LoginEvent) -> Self {
        Self::Login(event)
    }
}

impl From<Lost> for Event {
    fn from(Lost { reason, retrying }: Lost) -> Self {
        Self::Lost { reason, retrying }
    }
}

/// Something that accepts connections on the server.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Listening {
    pub port: u16,
    pub host: Destination,
    /// Known only for the user's own programs, or to root.
    pub program: Option<String>,
    /// More about a container.
    pub detail: Option<String>,
}

/// Dropping it closes all ports and disconnects.
pub struct Tunnel {
    pub commands: mpsc::UnboundedSender<Command>,
    pub events: mpsc::Receiver<Event>,
}

type Link = watch::Sender<Option<Arc<Connection>>>;

pub fn start(plan: Plan, services: Arc<dyn Services>) -> Tunnel {
    let (event_tx, events) = mpsc::channel(64);
    let (commands, command_rx) = mpsc::unbounded_channel();
    runtime().spawn(async move {
        let link = Link::new(None);
        let (retry_tx, retry_rx) = watch::channel(());
        let keeper = Keeper::new(&plan, &*services, &event_tx, retry_rx);
        tokio::select! {
            () = keep_connected(keeper, &event_tx, &link) => {}
            () = obey(command_rx, &event_tx, &link, retry_tx) => {}
        }
        let last = link.send_replace(None);
        if let Some(connection) = last {
            connection.disconnect().await;
        }
    });
    Tunnel { commands, events }
}

async fn keep_connected(mut keeper: Keeper<'_, Event>, events: &mpsc::Sender<Event>, link: &Link) {
    while let Some(connection) = keeper.connect().await {
        let closed = connection.closed.clone();
        link.send_replace(Some(Arc::new(connection)));
        let _ = events.send(Event::Connected).await;
        keeper.until_lost(&closed).await;
        link.send_replace(None);
    }
}

async fn obey(
    mut commands: mpsc::UnboundedReceiver<Command>,
    events: &mpsc::Sender<Event>,
    link: &Link,
    retry: watch::Sender<()>,
) {
    let mut ports: HashMap<Forward, AbortHandle> = HashMap::new();
    // Dropping them ends the tasks.
    let mut listeners = JoinSet::new();
    let mut finding = JoinSet::new();
    let addresses = Arc::new(Addresses::default());
    while let Some(command) = commands.recv().await {
        while listeners.try_join_next().is_some() {}
        while finding.try_join_next().is_some() {}
        match command {
            Command::Retry => {
                let _ = retry.send(());
            }
            Command::Find => {
                finding.abort_all();
                finding.spawn(find(events.clone(), link.subscribe()));
            }
            Command::Open(forward) => {
                if ports.get(&forward).is_some_and(|task| !task.is_finished()) {
                    continue;
                }
                let task =
                    open(forward.clone(), events.clone(), link.subscribe(), addresses.clone());
                ports.insert(forward, listeners.spawn(task));
            }
            Command::Close(forward) => {
                if let Some(task) = ports.remove(&forward) {
                    task.abort();
                }
            }
        }
    }
}

/// Lists the server's ports as soon as there is a connection.
async fn find(events: mpsc::Sender<Event>, mut link: watch::Receiver<Option<Arc<Connection>>>) {
    let Ok(connected) = link.wait_for(Option::is_some).await.map(|link| link.clone()) else {
        return;
    };
    let Some(server) = connected else { return };
    let (ports, containers) = tokio::join!(server.run(FIND), containers::list(&server));
    // Without the tools the list is empty; a port can still be typed.
    let mut found = parse(&ports.unwrap_or_default());
    found.extend(ports_of(containers.unwrap_or_default()));
    let _ = events.send(Event::Found(found)).await;
}

/// Opens a port here and serves it until the task is aborted.
async fn open(
    forward: Forward,
    events: mpsc::Sender<Event>,
    link: watch::Receiver<Option<Arc<Connection>>>,
    addresses: Arc<Addresses>,
) {
    let (listener, result) = match listen(forward.local_port).await {
        Ok((listener, port)) => (Some(listener), Ok(port)),
        Err(e) => (None, Err(e.to_string())),
    };
    let _ = events.send(Event::Opened(forward.clone(), result)).await;
    if let Some(listener) = listener {
        accept(listener, link, forward, addresses).await;
    }
}

/// Opens the wanted port or, if it is not available, a similar one.
async fn listen(wanted: u16) -> std::io::Result<(TcpListener, u16)> {
    // Ports below 1024 need root: 80 becomes 8080, and 443 becomes 8443.
    let first = if wanted < 1024 { wanted + 8000 } else { wanted };
    // One closed just now may take a moment. If it is taken for good, 5432 becomes 15432 and so on,
    // which programs can be set up for, unlike a random port.
    let others = (first <= 55000).then(|| first + 10_000..first + 10_020);
    let all = [first; 3].into_iter().chain(others.into_iter().flatten()).chain([0]);
    for port in all {
        if port != 0 && is_answered(port).await {
            sleep(Duration::from_millis(40)).await;
            continue;
        }
        match TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await {
            Ok(listener) => {
                let port = listener.local_addr()?.port();
                return Ok((listener, port));
            }
            Err(e) if port != 0 && e.kind() == ErrorKind::AddrInUse => {
                sleep(Duration::from_millis(40)).await;
            }
            Err(e) => return Err(e),
        }
    }
    Err(ErrorKind::AddrInUse.into())
}

/// A program listening on all addresses, or on IPv6 only, would not prevent opening the port,
/// but one of the two would then be out of reach.
async fn is_answered(port: u16) -> bool {
    let addresses: [SocketAddr; 2] =
        [(Ipv4Addr::LOCALHOST, port).into(), (Ipv6Addr::LOCALHOST, port).into()];
    for address in addresses {
        if let Ok(Ok(_)) = timeout(Duration::from_millis(200), TcpStream::connect(address)).await {
            return true;
        }
    }
    false
}

async fn accept(
    listener: TcpListener,
    link: watch::Receiver<Option<Arc<Connection>>>,
    forward: Forward,
    addresses: Arc<Addresses>,
) {
    let mut streams = JoinSet::new();
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            // Out of file descriptors, most likely.
            sleep(Duration::from_millis(200)).await;
            continue;
        };
        while streams.try_join_next().is_some() {}
        // Without a connection the program sees its own closed at once.
        let Some(server) = link.borrow().clone() else { continue };
        streams.spawn(carry(stream, server, forward.clone(), addresses.clone()));
    }
}

async fn carry(
    mut stream: TcpStream,
    server: Arc<Connection>,
    forward: Forward,
    addresses: Arc<Addresses>,
) {
    let _ = stream.set_nodelay(true);
    let host = match &forward.remote_host {
        Destination::Container(name) => match addresses.find(&server, name).await {
            Some(address) => address.to_string(),
            // It is not running.
            None => return,
        },
        host => host.to_string(),
    };
    if let Ok(mut remote) = server.open_port(&host, forward.remote_port).await {
        let _ = tokio::io::copy_bidirectional(&mut stream, &mut remote).await;
    }
}

/// Of a container that runs in two versions, each port is listed once.
fn ports_of(containers: Vec<Container>) -> Vec<Listening> {
    let mut found: Vec<Listening> = Vec::new();
    for Container { key, title, detail, ports, .. } in containers {
        let host = Destination::Container(key);
        for port in ports {
            if !found.iter().any(|l| l.host == host && l.port == port) {
                let (host, program) = (host.clone(), Some(title.clone()));
                found.push(Listening { port, host, program, detail: detail.clone() });
            }
        }
    }
    found
}

/// Understands the output of [`FIND`]. One entry per port, sorted.
fn parse(output: &str) -> Vec<Listening> {
    let mut found: Vec<Listening> = Vec::new();
    for line in output.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        let (address, program) = match words[..] {
            // LISTEN 0 4096 127.0.0.1:5432 0.0.0.0:* users:(("postgres",pid=1,fd=5))
            ["LISTEN", _, _, address, _, ..] => {
                let program = line.split_once("((\"").and_then(|(_, rest)| rest.split_once('"'));
                (address, program.map(|(name, _)| name))
            }
            // node 123 me 23u IPv4 0x1 0t0 TCP 127.0.0.1:3000 (LISTEN)
            [program, .., address, "(LISTEN)"] => (address, Some(program)),
            _ => continue,
        };
        // lsof writes spaces as \x20.
        let program = program.map(|name| sanitize(&name.replace("\\x20", " ")));
        let Some((host, port)) = address.rsplit_once(':') else { continue };
        let Ok(port) = port.parse() else { continue };
        // An interface may follow, as in 127.0.0.53%lo.
        let host = host.trim_matches(['[', ']']).split('%').next().unwrap_or_default();
        let host = match host {
            "" | "*" | "0.0.0.0" | "::" | "127.0.0.1" | "::1" => Destination::Localhost,
            host => Destination::Address(sanitize(host)),
        };
        let new = Listening { port, host, program, detail: None };
        match found.iter_mut().find(|l| l.port == port) {
            // Reachable without knowing the address is better.
            Some(old) if new.host == Destination::Localhost && old.host != new.host => *old = new,
            Some(old) => old.program = old.program.take().or(new.program),
            None => found.push(new),
        }
    }
    found.sort();
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_lists_of_ports() {
        let ss = "\
LISTEN 0      4096   127.0.0.53%lo:53        0.0.0.0:*
LISTEN 0      4096       127.0.0.1:5432      0.0.0.0:*    users:((\"postgres\",pid=812,fd=5))
LISTEN 0      511       100.64.0.1:3000      0.0.0.0:*
LISTEN 0      511                *:3000            *:*    users:((\"node\",pid=99,fd=18),(\"node\",pid=98,fd=1))
LISTEN 0      128             [::]:22           [::]:*";
        let entry = |port, host: &str, program: Option<&str>| Listening {
            port,
            host: host.to_string().into(),
            program: program.map(Into::into),
            detail: None,
        };
        let expected = [
            entry(22, "localhost", None),
            entry(53, "127.0.0.53", None),
            entry(3000, "localhost", Some("node")),
            entry(5432, "localhost", Some("postgres")),
        ];
        assert_eq!(parse(ss), expected);
        let lsof = "\
COMMAND   PID USER   FD   TYPE             DEVICE SIZE/OFF NODE NAME
node      501 me     23u  IPv6 0x1234567890abcdef      0t0  TCP [::1]:5173 (LISTEN)";
        assert_eq!(parse(lsof), [entry(5173, "localhost", Some("node"))]);
        assert!(parse("sh: ss: not found").is_empty());
    }

    #[test]
    fn lists_ports_of_containers_once() {
        let container = |title: &str, ports: &[u16]| Container {
            key: "web".into(),
            title: title.into(),
            detail: None,
            address: Ipv4Addr::LOCALHOST,
            ports: ports.into(),
        };
        let found = ports_of(vec![container("new", &[80, 8080]), container("old", &[80])]);
        let entry = |port| Listening {
            port,
            host: Destination::Container("web".into()),
            program: Some("new".into()),
            detail: None,
        };
        assert_eq!(found, [entry(80), entry(8080)]);
    }

    #[tokio::test]
    async fn avoids_ports_in_use() {
        let taken = TcpListener::bind("0.0.0.0:0").await.unwrap();
        let port = taken.local_addr().unwrap().port();
        let (_listener, other) = listen(port).await.unwrap();
        assert_ne!(other, port);
        drop(taken);
        assert_eq!(listen(port).await.unwrap().1, port);
    }
}
