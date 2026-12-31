//! Measures how the app feels over a real or a simulated bad connection.
//!
//! Against the system's sshd behind a simulated phone hotspot:
//!     cargo test --release -- --ignored --nocapture over_a_hotspot
//! Against a real server that `ssh` can log in to without questions. It opens shells and copies
//! files into a new folder under /tmp, which is removed at the end:
//!     MILLIWAYS_SERVER=[user@]host[:port] cargo test --release -- --ignored --nocapture over_a_real_link

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, mpsc, oneshot};

use crate::core::gcloud::Gcloud;
use crate::core::sftp::{self, Outcome, Side, Work};
use crate::core::ssh::tests::{TempDir, openssh, plan};
use crate::core::ssh::{self, Command, Event, LoginEvent, Lookup, Plan, PtySize, Services, Target};
use crate::terminal::screen::{Effect, GridSize, Screen};

/// One direction of a slow line with a full-size modem buffer.
#[derive(Clone, Copy)]
struct Link {
    bytes_per_second: f64,
    delay: Duration,
    jitter: Duration,
    /// Nothing passes for the second duration at the end of each first one.
    stall: (Duration, Duration),
    /// What waits in the modem before the sender is slowed down.
    buffer: usize,
}

const DOWN: Link = Link {
    bytes_per_second: 250_000.,
    delay: Duration::from_millis(70),
    jitter: Duration::from_millis(60),
    stall: (Duration::from_secs(9), Duration::from_millis(1200)),
    buffer: 128 * 1024,
};
const UP: Link = Link { bytes_per_second: 125_000., ..DOWN };

async fn hotspot(to: u16) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            tokio::spawn(async move {
                // The handshake of TCP itself takes a round trip too.
                tokio::time::sleep(UP.delay + DOWN.delay).await;
                let server = TcpStream::connect(("127.0.0.1", to)).await.unwrap();
                let _ = (client.set_nodelay(true), server.set_nodelay(true));
                let (client_read, client_write) = client.into_split();
                let (server_read, server_write) = server.into_split();
                tokio::join!(
                    carry(client_read, server_write, UP),
                    carry(server_read, client_write, DOWN)
                );
            });
        }
    });
    port
}

async fn carry(
    mut from: tokio::net::tcp::OwnedReadHalf,
    mut to: tokio::net::tcp::OwnedWriteHalf,
    link: Link,
) {
    let room = Arc::new(Semaphore::new(link.buffer));
    let (tx, mut rx) = mpsc::unbounded_channel();
    let started = Instant::now();
    let read = async {
        let mut free_at = Instant::now();
        let mut last_due = Instant::now();
        let mut count = 0u32;
        loop {
            let mut data = vec![0; 1400];
            let n = match from.read(&mut data).await {
                Ok(n) if n > 0 => n,
                _ => break,
            };
            data.truncate(n);
            let permit = room.clone().acquire_many_owned(n as u32).await.unwrap();
            count += 1;
            free_at = free_at.max(Instant::now())
                + Duration::from_secs_f64(n as f64 / link.bytes_per_second);
            let phase = (free_at - started).as_secs_f64() % link.stall.0.as_secs_f64();
            let left = link.stall.0.as_secs_f64() - phase;
            if left < link.stall.1.as_secs_f64() {
                free_at += Duration::from_secs_f64(left);
            }
            // Deterministic, so that runs can be compared.
            let jitter =
                link.jitter.mul_f64(f64::from(count.wrapping_mul(2_654_435_761) >> 24) / 255.);
            last_due = last_due.max(free_at + link.delay + jitter);
            let _ = tx.send((last_due, data, permit));
        }
        drop(tx);
    };
    let write = async {
        while let Some((due, data, permit)) = rx.recv().await {
            tokio::time::sleep_until(due.into()).await;
            drop(permit);
            if to.write_all(&data).await.is_err() {
                break;
            }
        }
        let _ = to.shutdown().await;
    };
    tokio::join!(read, write);
}

/// The user's own settings, without the keychain.
struct Plain;

impl Services for Plain {
    fn password(&self, _: &str) -> Lookup {
        Box::pin(std::future::ready(None))
    }

    fn gcloud(&self) -> Gcloud {
        Gcloud::find()
    }

    fn ssh_config(&self) -> Option<&Path> {
        None
    }
}

struct Shell {
    session: ssh::Session,
    screen: Screen,
}

const SIZE: PtySize = PtySize { cols: 100, rows: 30, width_px: 800, height_px: 480 };

impl Shell {
    async fn open(plan: &Plan, services: Arc<dyn Services>) -> Self {
        let session = ssh::start(plan.clone(), services, SIZE);
        let mut this = Self { session, screen: Screen::new(GridSize { cols: 100, rows: 30 }) };
        loop {
            match this.next().await {
                Event::Connected => return this,
                // Dropping it refuses: a measurement must not change known_hosts.
                Event::Login(LoginEvent::Prompt { text, .. }) => {
                    panic!("would have to ask: {text}")
                }
                Event::Closed(result) => panic!("{result:?}"),
                _ => {}
            }
        }
    }

    async fn next(&mut self) -> Event {
        let event = tokio::time::timeout(Duration::from_secs(20), self.session.events.recv());
        event.await.expect("timed out").expect("event stream ended")
    }

    fn input(&self, text: &str) {
        self.session.commands.send(Command::Input(text.into())).ok().unwrap();
    }

    async fn sees(&mut self, text: &str) {
        while !self.screen.text().contains(text) {
            match self.next().await {
                Event::Data(bytes) => {
                    // Some shells wait for answers about the terminal.
                    for effect in self.screen.feed(&bytes) {
                        if let Effect::Reply(bytes) = effect {
                            let _ = self.session.commands.send(Command::Input(bytes));
                        }
                    }
                }
                Event::Closed(result) => panic!("{result:?}"),
                _ => {}
            }
        }
    }

    /// Runs a command in a plain `sh`, whatever the user's own shell is.
    async fn run(&mut self, command: &str) {
        self.input("PS1=sh-is-re''ady exec sh\r");
        self.sees("sh-is-ready").await;
        self.input(&format!("PS1=; {command}\r"));
    }
}

fn spread(mut times: Vec<Duration>) -> String {
    times.sort();
    let at = |share: f64| times[((times.len() - 1) as f64 * share) as usize].as_millis();
    format!("median {} ms, 90% {} ms, worst {} ms", at(0.5), at(0.9), at(1.))
}

async fn measure_terminals(plan: &Plan, services: &Arc<dyn Services>) {
    let mut logins = Vec::new();
    for _ in 0..5 {
        let started = Instant::now();
        Shell::open(plan, services.clone()).await;
        logins.push(started.elapsed());
    }
    println!("open a terminal: {}", spread(logins));

    let mut shell = Shell::open(plan, services.clone()).await;
    // Answers each key by itself.
    shell.run("stty raw -echo; echo rea''dy; cat").await;
    shell.sees("ready").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    while shell.session.events.try_recv().is_ok() {}
    let mut echoes = Vec::new();
    for _ in 0..60 {
        tokio::time::sleep(Duration::from_millis(70)).await;
        let started = Instant::now();
        shell.input("k");
        while !matches!(shell.next().await, Event::Data(_)) {}
        echoes.push(started.elapsed());
    }
    println!("echo of a key: {}", spread(echoes));

    let mut shell = Shell::open(plan, services.clone()).await;
    shell.run("yes 'a line of a build log, long enough to be real''istic'").await;
    shell.sees("realistic").await;
    let flood = Instant::now();
    let mut seen = 0;
    while flood.elapsed() < Duration::from_secs(4) {
        if let Event::Data(bytes) = shell.next().await {
            seen += bytes.len();
        }
    }
    shell.input("\x03");
    let stopped = Instant::now();
    shell.input("echo sto''pped\r");
    shell.sees("stopped").await;
    println!(
        "flood of output: {:.2} MB/s; Ctrl+C works after {} ms",
        seen as f64 / 4e6,
        stopped.elapsed().as_millis()
    );
}

async fn measure_files(plan: &Plan, services: &Arc<dyn Services>, remote: &Path, size: usize) {
    let local = TempDir::new("link");
    let mut files = sftp::start(plan.clone(), services.clone());
    let started = Instant::now();
    loop {
        match files.events.recv().await.expect("event stream ended") {
            sftp::Event::Connected { .. } => break,
            sftp::Event::Disconnected { reason, .. } => panic!("{reason}"),
            _ => {}
        }
    }
    println!("open files: {} ms", started.elapsed().as_millis());
    let mut listings = Vec::new();
    for _ in 0..5 {
        let (reply, answer) = oneshot::channel();
        let started = Instant::now();
        let path = PathBuf::from("/etc");
        let _ = files.commands.send(sftp::Command::List { side: Side::Remote, path, reply });
        answer.await.unwrap().unwrap();
        listings.push(started.elapsed());
    }
    println!("list /etc: {}", spread(listings));

    // Not compressible, in case something on the way compresses.
    let mut contents = vec![0u8; size];
    let mut state = 1u32;
    contents.fill_with(|| {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (state >> 24) as u8
    });
    std::fs::write(local.file("big"), &contents).unwrap();
    std::fs::create_dir(local.file("back")).unwrap();
    // Typing meanwhile shows what a transfer does to the terminal.
    let mut shell = Shell::open(plan, services.clone()).await;
    shell.run("stty raw -echo; echo rea''dy; cat").await;
    shell.sees("ready").await;
    let jobs = [
        ("upload", Side::Local, local.file("big"), remote.to_path_buf()),
        ("download", Side::Remote, remote.join("big"), local.file("back")),
    ];
    for (job, (name, from, source, target)) in jobs.into_iter().enumerate() {
        let started = Instant::now();
        let work = Work::Transfer { from, sources: vec![source], target };
        let _ = files.commands.send(sftp::Command::Start { job: job as u64, work });
        let mut echoes = Vec::new();
        let mut sent = VecDeque::new();
        let mut tick = tokio::time::interval(Duration::from_millis(250));
        let summary = loop {
            tokio::select! {
                event = files.events.recv() => match event.expect("event stream ended") {
                    sftp::Event::Finished { summary, .. } => break summary,
                    sftp::Event::Conflict { .. } => panic!("the folder should be empty"),
                    _ => {}
                },
                _ = tick.tick() => {
                    shell.input("k");
                    sent.push_back(Instant::now());
                }
                Some(event) = shell.session.events.recv() => if let Event::Data(bytes) = event {
                    for _ in bytes {
                        if let Some(at) = sent.pop_front() {
                            echoes.push(at.elapsed());
                        }
                    }
                }
            }
        };
        assert_eq!(summary.outcome, Outcome::Completed, "{summary:?}");
        assert_eq!(summary.files, 1, "{summary:?}");
        let speed = size as f64 / started.elapsed().as_secs_f64() / 1e6;
        println!("{name}: {speed:.2} MB/s; typing meanwhile: {}", spread(echoes));
    }
    assert!(std::fs::read(local.file("back/big")).unwrap() == contents);
}

/// Each part has a line of its own, so they can run at the same time.
async fn simulated(name: &str) -> Option<(impl Sized, TempDir, Plan, Arc<dyn Services>)> {
    let dir = TempDir::new(name);
    let server = "Subsystem sftp internal-sftp";
    let (sshd, port, services) = openssh(&dir, "", server, "StrictHostKeyChecking no").await?;
    Some((sshd, dir, plan(&[hotspot(port).await]), Arc::new(services)))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement"]
async fn over_a_hotspot_terminals() {
    let Some((_sshd, _dir, plan, services)) = simulated("hotspot-terminals").await else { return };
    measure_terminals(&plan, &services).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement"]
async fn over_a_hotspot_files() {
    let Some((_sshd, dir, plan, services)) = simulated("hotspot-files").await else { return };
    let remote = dir.file("remote");
    std::fs::create_dir(&remote).unwrap();
    measure_files(&plan, &services, &remote, 2_000_000).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a server"]
async fn over_a_real_link() {
    let target = std::env::var("MILLIWAYS_SERVER").expect("set MILLIWAYS_SERVER");
    let target = Target::parse(&target).unwrap();
    let ssh = |command: &str| {
        let user = target.user.as_ref().map_or(String::new(), |u| format!("{u}@"));
        let port = target.port.map_or(String::new(), |p| format!("-p{p}"));
        let mut ssh = std::process::Command::new("ssh");
        ssh.args(["-o", "BatchMode=yes"]).args(Some(port).filter(|p| !p.is_empty()));
        let output = ssh.arg(format!("{user}{}", target.address)).arg(command).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    let remote = ssh("mktemp -d /tmp/milliways-test.XXXXXXXX");
    assert!(remote.starts_with("/tmp/milliways-test."));
    // As a task of its own, so that the folder is removed even if it panics.
    let tasks = tokio::task::LocalSet::new();
    let work = tasks.spawn_local({
        let (plan, remote) = (Plan::from(target.clone()), PathBuf::from(&remote));
        async move {
            // One after the other: they share the line.
            let services: Arc<dyn Services> = Arc::new(Plain);
            measure_terminals(&plan, &services).await;
            measure_files(&plan, &services, &remote, 60_000_000).await;
        }
    });
    let result = tasks.run_until(work).await;
    ssh(&format!("rm -f {remote}/big && rmdir {remote}"));
    result.unwrap();
}
