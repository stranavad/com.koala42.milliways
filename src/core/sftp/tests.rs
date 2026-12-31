//! End-to-end tests against the system's sshd, on temporary folders of their own.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs::{self, Permissions};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};
use std::path::Path;
use std::time::{Duration, Instant, UNIX_EPOCH};

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::AbortHandle;

use super::*;
use crate::core::ssh::tests::{Sshd, TempDir, openssh, plan};

const TIMEOUT: Duration = Duration::from_secs(20);

/// Plays the UI: answers questions from a script and collects events.
struct Client {
    commands: mpsc::UnboundedSender<Command>,
    events: mpsc::Receiver<Event>,
    answers: Vec<Answer>,
    conflicts: Vec<PathBuf>,
    prompts: usize,
    _sshd: Sshd,
}

impl Client {
    /// `None` without an sshd.
    async fn connect(dir: &TempDir, subsystem: &str) -> Option<Self> {
        Self::connect_through(dir, subsystem, "", async |port| port).await
    }

    async fn connect_through(
        dir: &TempDir,
        subsystem: &str,
        passphrase: &str,
        proxy: impl AsyncFnOnce(u16) -> u16,
    ) -> Option<Self> {
        let server = format!("Subsystem sftp internal-sftp {subsystem}");
        let client = "StrictHostKeyChecking no";
        let (sshd, port, services) = openssh(dir, passphrase, &server, client).await?;
        let Sftp { commands, events } = start(plan(&[proxy(port).await]), Arc::new(services));
        let mut client =
            Self { commands, events, answers: vec![], conflicts: vec![], prompts: 0, _sshd: sshd };
        client.connected().await;
        Some(client)
    }

    /// The next event that is not a question or a status.
    async fn next(&mut self) -> Event {
        loop {
            let event = tokio::time::timeout(TIMEOUT, self.events.recv()).await;
            match event.expect("test timed out").expect("event stream ended") {
                Event::Login(LoginEvent::Prompt { reply, .. }) => {
                    self.prompts += 1;
                    let _ = reply.send("hunter2".into());
                }
                Event::Login(_) => {}
                Event::Conflict { target, reply, .. } => {
                    self.conflicts.push(target);
                    let _ = reply.send(self.answers.remove(0));
                }
                event => return event,
            }
        }
    }

    async fn connected(&mut self) -> PathBuf {
        match self.next().await {
            Event::Connected { home } => home,
            Event::Disconnected { reason, .. } => panic!("{reason}"),
            _ => panic!("unexpected event"),
        }
    }

    fn send(&self, command: Command) {
        self.commands.send(command).ok().unwrap();
    }

    async fn call<T>(&self, command: impl FnOnce(Reply<T>) -> Command) -> Result<T, String> {
        let (reply, result) = oneshot::channel();
        self.send(command(reply));
        tokio::time::timeout(TIMEOUT, result).await.unwrap().unwrap()
    }

    async fn list(&self, side: Side, path: &Path) -> Result<Vec<Entry>, String> {
        self.call(|reply| Command::List { side, path: path.into(), reply }).await
    }

    /// Waits for the summary, calling `on_progress` until then.
    async fn finished(&mut self, on_progress: impl Fn(&Self, &Progress)) -> Summary {
        loop {
            match self.next().await {
                Event::Progress { progress, .. } => on_progress(self, &progress),
                Event::Finished { summary, .. } => return summary,
                Event::Disconnected { .. } => {}
                _ => panic!("unexpected event"),
            }
        }
    }

    async fn copy(&mut self, from: Side, sources: &[PathBuf], target: &Path) -> Summary {
        let work = Work::Transfer { from, sources: sources.into(), target: target.into() };
        self.send(Command::Start { job: 1, work });
        self.finished(|_, _| {}).await
    }

    async fn delete(&mut self, side: Side, paths: &[PathBuf]) -> Summary {
        self.send(Command::Start { job: 1, work: Work::Delete { side, paths: paths.into() } });
        self.finished(|_, _| {}).await
    }
}

/// Forwards connections with a delay, until told to cut them.
struct Proxy(Arc<Mutex<Vec<AbortHandle>>>);

impl Proxy {
    async fn new(to: u16, delay: Duration) -> (Self, u16) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let links = Arc::new(Mutex::new(vec![]));
        let this = Self(links.clone());
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let server = TcpStream::connect(("127.0.0.1", to)).await.unwrap();
                let (client_read, client_write) = client.into_split();
                let (server_read, server_write) = server.into_split();
                let link = tokio::spawn(async move {
                    tokio::join!(
                        carry(client_read, server_write, delay),
                        carry(server_read, client_write, delay)
                    )
                });
                links.lock().unwrap().push(link.abort_handle());
            }
        });
        (this, port)
    }

    fn cut(&self) {
        self.0.lock().unwrap().drain(..).for_each(|link| link.abort());
    }
}

async fn carry(
    mut from: tokio::net::tcp::OwnedReadHalf,
    mut to: tokio::net::tcp::OwnedWriteHalf,
    delay: Duration,
) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let read = async move {
        loop {
            let mut data = vec![0; 64 * 1024];
            match from.read(&mut data).await {
                Ok(n) if n > 0 => data.truncate(n),
                _ => break,
            }
            let _ = tx.send((tokio::time::Instant::now() + delay, data));
        }
    };
    let write = async {
        while let Some((due, data)) = rx.recv().await {
            tokio::time::sleep_until(due).await;
            if to.write_all(&data).await.is_err() {
                break;
            }
        }
        let _ = to.shutdown().await;
    };
    tokio::join!(read, write);
}

fn write(path: &Path, contents: impl AsRef<[u8]>, mode: u32, modified: u64) {
    fs::write(path, contents).unwrap();
    fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
    // Opening for writing would fail on read-only files.
    let file = fs::File::open(path).unwrap();
    file.set_modified(UNIX_EPOCH + Duration::from_secs(modified)).unwrap();
}

fn make_dir(path: PathBuf) -> PathBuf {
    fs::create_dir(&path).unwrap();
    path
}

/// Everything below `dir`: mode, modification time and contents by path.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, (u32, i64, Option<Vec<u8>>)> {
    let mut found = BTreeMap::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(next) = dirs.pop() {
        for entry in fs::read_dir(next).unwrap() {
            let path = entry.unwrap().path();
            let meta = fs::symlink_metadata(&path).unwrap();
            let contents = meta.is_file().then(|| fs::read(&path).unwrap());
            if meta.is_dir() {
                dirs.push(path.clone());
            }
            let path = path.strip_prefix(dir).unwrap().to_path_buf();
            found.insert(path, (meta.mode() & 0o7777, meta.mtime(), contents));
        }
    }
    found
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn all(choice: Choice) -> Answer {
    Answer { choice, apply_to_all: true }
}

fn once(choice: Choice) -> Answer {
    Answer { choice, apply_to_all: false }
}

#[test]
fn refuses_names_leading_elsewhere() {
    for bad in ["", ".", "..", "/", "../x", "a/b", "/etc/passwd", "a\0b"] {
        assert!(check_name(bad.as_ref()).is_err(), "{bad:?}");
    }
    for good in ["...", ".a", "a b", "a\\b", "příliš", "-rf"] {
        assert!(check_name(good.as_ref()).is_ok(), "{good:?}");
    }
}

#[tokio::test]
async fn lists_and_edits_both_sides() {
    let dir = TempDir::new("sftp-list");
    let Some(client) = Client::connect(&dir, "").await else { return };
    let root = make_dir(dir.file("root"));
    write(&root.join("b.txt"), "hello", 0o640, 1_000_000);
    write(&root.join("A.txt"), "", 0o600, 1_000_000);
    make_dir(root.join("z"));
    symlink("z", root.join("Link")).unwrap();
    symlink("b.txt", root.join("c")).unwrap();
    symlink("nowhere", root.join("d")).unwrap();
    for side in [Side::Local, Side::Remote] {
        let entries = client.list(side, &root).await.unwrap();
        let found: Vec<_> =
            entries.iter().map(|e| (e.name.to_str().unwrap(), e.meta.kind)).collect();
        let expected = [
            ("Link", Kind::LinkToDir),
            ("z", Kind::Dir),
            ("A.txt", Kind::File),
            ("b.txt", Kind::File),
            ("c", Kind::LinkToFile),
            ("d", Kind::Link),
        ];
        assert_eq!(found, expected);
        let modified = Some(UNIX_EPOCH + Duration::from_secs(1_000_000));
        let owner = fs::metadata(dir.file("host")).map(|m| (m.uid(), m.gid())).ok();
        let meta = Meta { kind: Kind::File, size: 5, modified, mode: 0o640, owner };
        assert_eq!(entries[3].meta.owner.map(|o| o.0), owner.map(|o| o.0));
        assert_eq!(Meta { owner, ..entries[3].meta }, meta);

        let path = root.join("new");
        client.call(|reply| Command::MakeDir { side, path, reply }).await.unwrap();
        let rename = async |from: &str, to: &str| {
            let (from, to) = (root.join(from), root.join(to));
            client.call(|reply| Command::Rename { side, from, to, reply }).await
        };
        rename("new", "newer").await.unwrap();
        assert!(rename("newer", "z").await.is_err());
        assert!(rename("A.txt", "b.txt").await.is_err());
        assert_eq!(fs::read(root.join("b.txt")).unwrap(), b"hello");
        fs::remove_dir(root.join("newer")).unwrap();
        assert!(client.list(side, &root.join("missing")).await.is_err());
    }
}

#[tokio::test]
async fn copies_a_tree_there_and_back() {
    let dir = TempDir::new("sftp-tree");
    let Some(mut client) = Client::connect(&dir, "").await else { return };
    let tree = make_dir(dir.file("tree"));
    let big: Vec<u8> =
        (0..5_000_003_u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
    write(&tree.join("big"), &big, 0o644, 1_500_000_000);
    write(&tree.join("empty"), "", 0o600, 1_500_000_001);
    write(&tree.join("two  spaces & 'quotes\"\n"), "x", 0o755, 1_500_000_002);
    write(&tree.join("read-only"), "x", 0o400, 1_500_000_003);
    let nested = make_dir(make_dir(tree.join("Žluťoučký kůň 🐎")).join("-rf *"));
    write(&nested.join("a\\b"), "nested", 0o644, 1_500_000_004);
    make_dir(tree.join("empty dir"));
    for i in 0..100 {
        write(&nested.join(format!("small {i}")), i.to_string(), 0o644, 1_500_000_005);
    }
    let closed = make_dir(tree.join("closed"));
    write(&closed.join("inside"), "x", 0o644, 1_500_000_006);
    fs::set_permissions(&closed, Permissions::from_mode(0o500)).unwrap();
    let mut expected = snapshot(&tree);
    // Special bits are not copied.
    fs::set_permissions(tree.join("empty"), Permissions::from_mode(0o4755)).unwrap();
    expected.get_mut(Path::new("empty")).unwrap().0 = 0o755;

    let (there, back) = (make_dir(dir.file("there")), make_dir(dir.file("back")));
    for (from, source, target) in
        [(Side::Local, tree.clone(), &there), (Side::Remote, there.join("tree"), &back)]
    {
        let summary = client.copy(from, &[source], target).await;
        assert_eq!(summary.errors, []);
        assert_eq!((summary.outcome, summary.files), (Outcome::Completed, 106));
        assert!(snapshot(&target.join("tree")) == expected, "{target:?} differs");
    }

    for dir in [&tree, &there.join("tree"), &back.join("tree")] {
        fs::set_permissions(dir.join("closed"), Permissions::from_mode(0o700)).unwrap();
    }
    for (side, target) in [(Side::Remote, &there), (Side::Local, &back)] {
        let summary = client.delete(side, &[target.join("tree")]).await;
        assert_eq!((summary.errors, summary.files), (vec![], 106));
        assert!(names(target).is_empty());
    }
}

/// Also without `posix-rename@openssh.com`.
#[tokio::test]
async fn asks_before_overwriting() {
    for (name, subsystem) in [("sftp-ask", ""), ("sftp-ask-old", "-P posix-rename")] {
        let dir = TempDir::new(name);
        let Some(mut client) = Client::connect(&dir, subsystem).await else { return };
        let (source, target) = (make_dir(dir.file("source")), make_dir(dir.file("target")));
        let folders = [make_dir(source.join("d")), make_dir(target.join("d"))];
        for name in ["1", "2", "3"] {
            write(&folders[0].join(name), "new", 0o644, 1_000_000);
            write(&folders[1].join(name), "old", 0o750, 1_000_000);
        }
        write(&folders[0].join("4"), "new", 0o644, 1_000_000);
        write(&folders[1].join("other"), "old", 0o644, 1_000_000);
        let read = |name: &str| fs::read_to_string(target.join("d").join(name)).unwrap();
        let sources = [source.join("d")];

        for from in [Side::Local, Side::Remote] {
            client.answers = vec![all(Choice::Skip)];
            let summary = client.copy(from, &sources, &target).await;
            assert_eq!((summary.files, summary.skipped, summary.errors), (1, 3, vec![]));
            assert_eq!([read("1"), read("4"), read("other")], ["old", "new", "old"]);
            fs::remove_file(target.join("d/4")).unwrap();

            client.answers = vec![once(Choice::Overwrite), all(Choice::Skip)];
            let summary = client.copy(from, &sources, &target).await;
            assert_eq!((summary.files, summary.skipped, summary.errors), (2, 2, vec![]));
            assert_eq!(client.conflicts.len(), 3);

            client.answers = vec![all(Choice::Overwrite)];
            let summary = client.copy(from, &sources, &target).await;
            assert_eq!((summary.files, summary.errors), (4, vec![]));
            assert_eq!([read("1"), read("2"), read("3")], ["new", "new", "new"]);
            assert_eq!(fs::metadata(target.join("d/1")).unwrap().mode() & 0o777, 0o750);
            assert_eq!(names(&target.join("d")), ["1", "2", "3", "4", "other"]);

            client.answers = vec![once(Choice::Cancel)];
            let summary = client.copy(from, &[source.join("d/1")], &target.join("d")).await;
            assert_eq!(summary.outcome, Outcome::Cancelled);

            for name in ["1", "2", "3"] {
                write(&folders[1].join(name), "old", 0o750, 1_000_000);
            }
            fs::remove_file(target.join("d/4")).unwrap();
            client.conflicts.clear();
        }
    }
}

#[tokio::test]
async fn one_failure_does_not_stop_the_rest() {
    let dir = TempDir::new("sftp-errors");
    let Some(mut client) = Client::connect(&dir, "").await else { return };
    let (source, target) = (make_dir(dir.file("source")), make_dir(dir.file("target")));
    let tree = make_dir(source.join("tree"));
    make_dir(tree.join("a"));
    write(&tree.join("a/lost"), "x", 0o644, 1_000_000);
    write(&tree.join("b"), "x", 0o644, 1_000_000);
    write(&tree.join("c"), "x", 0o644, 1_000_000);
    write(&tree.join("secret"), "x", 0o644, 1_000_000);
    fs::set_permissions(tree.join("secret"), Permissions::from_mode(0o000)).unwrap();
    for from in [Side::Local, Side::Remote] {
        // A file in the way of a folder and the reverse.
        let there = make_dir(target.join("tree"));
        write(&there.join("a"), "keep", 0o644, 1_000_000);
        make_dir(there.join("b"));
        let summary = client.copy(from, &[tree.clone(), source.join("missing")], &target).await;
        let mut failed: Vec<_> = summary.errors.iter().map(|(path, _)| path.clone()).collect();
        failed.sort();
        let expected =
            [source.join("missing"), tree.join("a"), tree.join("b"), tree.join("secret")];
        assert_eq!(failed, expected, "{:?}", summary.errors);
        assert_eq!((summary.outcome, summary.files), (Outcome::Completed, 1));
        assert_eq!(names(&there), ["a", "b", "c"]);
        assert_eq!(fs::read(there.join("a")).unwrap(), b"keep");
        fs::remove_dir_all(there).unwrap();
    }
}

#[tokio::test]
async fn does_not_follow_links_inside_folders() {
    let dir = TempDir::new("sftp-links");
    let Some(mut client) = Client::connect(&dir, "").await else { return };
    let outside = make_dir(dir.file("outside"));
    write(&outside.join("precious"), "x", 0o644, 1_000_000);
    for (from, name) in [(Side::Local, "up"), (Side::Remote, "down")] {
        let (source, target) = (make_dir(dir.file(name)), make_dir(dir.file(&format!("{name}2"))));
        let tree = make_dir(source.join("tree"));
        write(&tree.join("file"), "x", 0o644, 1_000_000);
        symlink("..", tree.join("loop")).unwrap();
        symlink(&outside, tree.join("dir")).unwrap();
        symlink(outside.join("precious"), tree.join("link")).unwrap();
        let summary = client.copy(from, std::slice::from_ref(&tree), &target).await;
        assert_eq!((summary.files, summary.links_skipped, summary.errors), (1, 3, vec![]));
        assert_eq!(names(&target.join("tree")), ["file"]);

        // One that was picked by hand is followed, under its own name.
        let summary = client.copy(from, &[tree.join("link"), tree.join("dir")], &target).await;
        assert_eq!((summary.files, summary.errors), (2, vec![]));
        assert_eq!(fs::read(target.join("link")).unwrap(), b"x");
        assert!(target.join("dir/precious").is_file());

        // Overwriting a link writes to its target.
        write(&source.join("alias"), "new", 0o644, 1_000_000);
        write(&target.join("real"), "old", 0o644, 1_000_000);
        symlink("real", target.join("alias")).unwrap();
        client.answers = vec![once(Choice::Overwrite)];
        client.copy(from, &[source.join("alias")], &target).await;
        assert!(target.join("alias").is_symlink());
        assert_eq!(fs::read(target.join("real")).unwrap(), b"new");

        symlink(&outside, source.join("top")).unwrap();
        let summary = client.delete(from, &[tree, source.join("top")]).await;
        assert_eq!((summary.files, summary.errors), (5, vec![]));
        assert_eq!(names(&source), ["alias"]);
        assert_eq!(names(&outside), ["precious"]);
    }
}

/// A file that takes long to copy but no space at its source.
fn endless(path: PathBuf) -> PathBuf {
    fs::File::create(&path).unwrap().set_len(20 << 30).unwrap();
    path
}

#[tokio::test]
async fn cancelling_leaves_no_temporary_files() {
    let dir = TempDir::new("sftp-cancel");
    let Some(mut client) = Client::connect(&dir, "").await else { return };
    let (source, target) = (endless(dir.file("endless")), make_dir(dir.file("target")));
    write(&target.join("endless"), "old", 0o644, 1_000_000);
    for from in [Side::Local, Side::Remote] {
        client.answers = vec![once(Choice::Overwrite)];
        let start = |job| {
            let (sources, target) = (vec![source.clone()], target.clone());
            Command::Start { job, work: Work::Transfer { from, sources, target } }
        };
        client.send(start(1));
        client.send(start(2));
        client.send(Command::Cancel { job: 2 });
        // Reports still on their way when the job is cancelled come after its cleanup.
        let cancelled = Cell::new(false);
        let summary = client
            .finished(|client, progress| {
                if progress.bytes_done > 0 && !cancelled.replace(true) {
                    assert_eq!(names(&target).len(), 2);
                    client.send(Command::Cancel { job: 1 });
                }
            })
            .await;
        assert_eq!((summary.outcome, summary.files), (Outcome::Cancelled, 0));
        assert_eq!(names(&target), ["endless"]);
        assert_eq!(client.finished(|_, _| {}).await.outcome, Outcome::Cancelled);
        assert_eq!(fs::read(target.join("endless")).unwrap(), b"old");
    }

    // The same when the tab is closed.
    client.answers = vec![once(Choice::Overwrite)];
    let work = Work::Transfer { from: Side::Local, sources: vec![source], target: target.clone() };
    client.send(Command::Start { job: 3, work });
    while !matches!(client.next().await, Event::Progress { progress, .. } if progress.bytes_done > 0)
    {
    }
    let Client { commands, mut events, _sshd, .. } = client;
    drop(commands);
    while tokio::time::timeout(TIMEOUT, events.recv()).await.unwrap().is_some() {}
    assert_eq!(names(&target), ["endless"]);
}

#[tokio::test]
async fn quitting_leaves_no_temporary_files() {
    let dir = TempDir::new("sftp-quit");
    let subsystem = "Subsystem sftp internal-sftp";
    let ssh = openssh(&dir, "", subsystem, "StrictHostKeyChecking no").await;
    let Some((_sshd, port, services)) = ssh else { return };
    let open = Open::default();
    let Sftp { commands, mut events } = open.start(plan(&[port]), Arc::new(services));
    let (sources, target) = (vec![endless(dir.file("endless"))], make_dir(dir.file("target")));
    let to = target.clone();
    let mut work = Some(Work::Transfer { from: Side::Local, sources, target: to });
    loop {
        match tokio::time::timeout(TIMEOUT, events.recv()).await.unwrap().unwrap() {
            Event::Connected { .. } => {
                let work = work.take().unwrap();
                commands.send(Command::Start { job: 1, work }).ok().unwrap();
            }
            Event::Progress { progress, .. } if progress.bytes_done > 0 => break,
            _ => {}
        }
    }
    assert_eq!(names(&target).len(), 1);
    // The page is still open.
    open.close(TIMEOUT).await;
    assert!(names(&target).is_empty());
}

#[tokio::test]
async fn edited_files_go_back() {
    let dir = TempDir::new("sftp-edit");
    let Some(mut client) = Client::connect(&dir, "").await else { return };
    let server = make_dir(dir.file("server"));
    let copy = dir.file("other name");
    write(&server.join("app.conf"), "one", 0o640, 1_000_000);
    let source = server.join("app.conf");
    let fetch = Work::Fetch { source: source.clone(), to: copy.clone() };
    client.send(Command::Start { job: 1, work: fetch });
    assert_eq!(client.finished(|_, _| {}).await.files, 1);
    assert_eq!(fs::read(&copy).unwrap(), b"one");

    let stat = async |client: &Client| {
        client.call(|reply| Command::Stat { path: source.clone(), reply }).await.unwrap()
    };
    let expected = stat(&client).await;
    let edited = dir.file("app.conf");
    write(&edited, "two", 0o600, 2_000_000);
    let save = |job| {
        let (source, target) = (edited.clone(), server.clone());
        Command::Start { job, work: Work::Save { source, target, expected } }
    };
    client.send(save(2));
    let summary = client.finished(|_, _| {}).await;
    assert_eq!(summary.files, 1);
    let version = |meta: Meta| (meta.size, meta.modified);
    assert_eq!(summary.saved.map(version), Some(version(stat(&client).await)));
    assert!(client.conflicts.is_empty());
    assert_eq!(fs::read(&source).unwrap(), b"two");
    assert_eq!(fs::metadata(&source).unwrap().mode() & 0o777, 0o640);

    // Someone else changed it since.
    client.answers = vec![once(Choice::Skip)];
    client.send(save(3));
    assert_eq!(client.finished(|_, _| {}).await.skipped, 1);
    assert_eq!(client.conflicts, std::slice::from_ref(&source));
    assert_eq!(names(&server), ["app.conf"]);
}

#[tokio::test]
async fn reconnects_without_asking_again() {
    let dir = TempDir::new("sftp-reconnect");
    let mut proxy = None;
    let through = async |to| {
        let (new, port) = Proxy::new(to, Duration::ZERO).await;
        proxy = Some(new);
        port
    };
    let Some(mut client) = Client::connect_through(&dir, "", "hunter2", through).await else {
        return;
    };
    let proxy = proxy.unwrap();
    assert_eq!(client.prompts, 1);
    let target = make_dir(dir.file("target"));
    let sources = vec![endless(dir.file("endless"))];
    let work = Work::Transfer { from: Side::Local, sources, target: target.clone() };
    client.send(Command::Start { job: 1, work });
    let summary = client
        .finished(|_, progress| {
            if progress.bytes_done > 0 {
                proxy.cut();
            }
        })
        .await;
    assert_eq!(summary.outcome, Outcome::ConnectionLost);
    // Reported before or after the summary.
    while client.list(Side::Remote, &target).await.is_ok() {}
    assert_eq!(names(&target).len(), 1);
    client.list(Side::Local, &target).await.unwrap();

    // By itself, after a second.
    while !matches!(client.next().await, Event::Connected { .. }) {}
    assert_eq!(client.prompts, 1);
    assert!(client.list(Side::Remote, &target).await.unwrap().is_empty());
}

/// Run with `cargo test --release -- --ignored --nocapture sftp`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement"]
async fn throughput() {
    for round_trip in [0, 20, 100] {
        let dir = TempDir::new(&format!("sftp-speed-{round_trip}"));
        let delay = Duration::from_millis(round_trip / 2);
        let through = async |to| Proxy::new(to, delay).await.1;
        let Some(mut client) = Client::connect_through(&dir, "", "", through).await else { return };
        let size = 256 << 20;
        let big = dir.file("big");
        write(&big, vec![7; size], 0o644, 1_000_000);
        let many = make_dir(dir.file("many"));
        for i in 0..500 {
            write(&many.join(i.to_string()), [7; 2000], 0o644, 1_000_000);
        }
        for from in [Side::Local, Side::Remote] {
            let target = make_dir(dir.file(&format!("{from:?}")));
            let started = Instant::now();
            assert_eq!(client.copy(from, std::slice::from_ref(&big), &target).await.files, 1);
            let speed = (size >> 20) as f64 / started.elapsed().as_secs_f64();
            let started = Instant::now();
            assert_eq!(client.copy(from, std::slice::from_ref(&many), &target).await.files, 500);
            let small = started.elapsed();
            println!("{round_trip} ms, from {from:?}: {speed:.0} MiB/s; 500 files in {small:.2?}");
        }
    }
}
