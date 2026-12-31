//! File transfers over SFTP. Like terminals, they run in the background and talk to the UI
//! over channels.

mod fs;
mod job;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

pub use fs::{Entry, Kind, Meta, check_name};
pub use job::{Outcome, Progress, Summary};

use crate::core::ssh::{self, Connection, Keeper, LoginEvent, Lost, Plan, Services, runtime};
use fs::{Error, Fs, Remote};
use job::Job;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Local,
    Remote,
}

pub type Reply<T> = oneshot::Sender<Result<T, String>>;

/// Paths are absolute, also remote ones.
pub enum Command {
    /// Connect again after [`Event::Disconnected`].
    Connect,
    /// Sorted for display.
    List {
        side: Side,
        path: PathBuf,
        reply: Reply<Vec<Entry>>,
    },
    /// Describes a file on the server, following links.
    Stat {
        path: PathBuf,
        reply: Reply<Meta>,
    },
    MakeDir {
        side: Side,
        path: PathBuf,
        reply: Reply<()>,
    },
    /// Never overwrites. Check a typed name with [`check_name`] first.
    Rename {
        side: Side,
        from: PathBuf,
        to: PathBuf,
        reply: Reply<()>,
    },
    /// Queues work under an id chosen by the caller. It ends with [`Event::Finished`].
    Start {
        job: u64,
        work: Work,
    },
    Cancel {
        job: u64,
    },
}

pub enum Work {
    /// Copies files and folders into the folder `target` on the other side.
    Transfer { from: Side, sources: Vec<PathBuf>, target: PathBuf },
    /// Downloads one file or folder to exactly this path.
    Fetch { source: PathBuf, to: PathBuf },
    /// Puts an edited copy of a file back into the folder `target` on the server. Asks only if
    /// the file there is no longer as it was `expected`.
    Save { source: PathBuf, target: PathBuf, expected: Meta },
    /// Deletes files and whole folders for good; there is no trash.
    Delete { side: Side, paths: Vec<PathBuf> },
}

pub enum Event {
    Login(LoginEvent),
    /// Remote commands work from now on. `home` is the folder to start in.
    Connected {
        home: PathBuf,
    },
    /// Connecting failed or the connection was lost. Local commands still work. A lost
    /// connection is tried again by itself while `retrying`.
    Disconnected {
        reason: String,
        retrying: bool,
    },
    /// Sent up to ten times a second.
    Progress {
        job: u64,
        progress: Progress,
    },
    /// The file `target` exists. Dropping `reply` cancels the job.
    Conflict {
        job: u64,
        target: PathBuf,
        existing: Meta,
        incoming: Meta,
        reply: oneshot::Sender<Answer>,
    },
    Finished {
        job: u64,
        summary: Summary,
    },
}

impl From<LoginEvent> for Event {
    fn from(event: LoginEvent) -> Self {
        Self::Login(event)
    }
}

impl From<Lost> for Event {
    fn from(Lost { reason, retrying }: Lost) -> Self {
        Self::Disconnected { reason, retrying }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Answer {
    pub choice: Choice,
    /// Also for all later conflicts of the job.
    pub apply_to_all: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Overwrite,
    Skip,
    /// Cancels the whole job.
    Cancel,
}

/// Dropping it cancels all work, removes temporary files and disconnects.
pub struct Sftp {
    pub commands: mpsc::UnboundedSender<Command>,
    pub events: mpsc::Receiver<Event>,
}

/// All connections for files, so that they can be ended before the app quits.
#[derive(Default)]
struct Open {
    tasks: TaskTracker,
    closing: CancellationToken,
}

static OPEN: LazyLock<Open> = LazyLock::new(Open::default);

impl Open {
    fn start(&self, plan: Plan, services: Arc<dyn Services>) -> Sftp {
        let (event_tx, events) = mpsc::channel(64);
        let (commands, command_rx) = mpsc::unbounded_channel();
        let work = run(plan, services, event_tx, command_rx, self.closing.clone());
        self.tasks.spawn_on(work, runtime().handle());
        Sftp { commands, events }
    }

    async fn close(&self, limit: Duration) {
        self.closing.cancel();
        self.tasks.close();
        let _ = tokio::time::timeout(limit, self.tasks.wait()).await;
    }
}

/// Connects in the background.
pub fn start(plan: Plan, services: Arc<dyn Services>) -> Sftp {
    OPEN.start(plan, services)
}

/// Cancels all work and removes temporary files, for when the app quits. Blocks, but not longer
/// than `limit`.
pub fn close_all(limit: Duration) {
    runtime().block_on(OPEN.close(limit));
}

/// What the parts below share.
struct Shared {
    events: mpsc::Sender<Event>,
    remote: watch::Sender<Option<Arc<Remote>>>,
    /// Temporary files to remove once connected again.
    leftovers: Mutex<Vec<PathBuf>>,
}

impl Shared {
    /// Removes temporary files that were left on the server.
    async fn clean_up(&self, remote: &Fs) {
        let leftovers = std::mem::take(&mut *self.leftovers.lock().unwrap());
        for path in leftovers {
            if let Err(Error::Lost) = remote.remove_file(&path).await {
                self.leftovers.lock().unwrap().push(path);
            }
        }
    }

    fn fs(&self, side: Side) -> Result<Fs, Error> {
        match side {
            Side::Local => Ok(Fs::Local),
            Side::Remote => self.remote.borrow().clone().map(Fs::Remote).ok_or(Error::Lost),
        }
    }

    async fn send(&self, event: Event) {
        // Fails only when the tab is gone, which also ends everything here.
        let _ = self.events.send(event).await;
    }
}

/// How long a closed tab may take to remove its temporary files.
const CLEANING_UP: Duration = Duration::from_secs(20);

struct Queued {
    id: u64,
    work: Work,
    cancel: CancellationToken,
}

async fn run(
    plan: Plan,
    services: Arc<dyn Services>,
    events: mpsc::Sender<Event>,
    commands: mpsc::UnboundedReceiver<Command>,
    closing: CancellationToken,
) {
    let shared =
        Arc::new(Shared { events, remote: watch::Sender::new(None), leftovers: Mutex::default() });
    let (connect_tx, connect_rx) = watch::channel(());
    let keeper = Keeper::new(&plan, &*services, &shared.events, connect_rx);
    let (queue_tx, queue_rx) = mpsc::unbounded_channel();
    tokio::select! {
        () = keep_connected(keeper, &shared) => {}
        // Outlives the commands until the running job has cleaned up.
        _ = async {
            let working = work_through(&shared, queue_rx);
            tokio::pin!(working);
            tokio::select! {
                () = &mut working => return,
                () = obey(&shared, commands, connect_tx, queue_tx) => {}
                () = closing.cancelled() => {}
            }
            // Longer than this only if the server's disk hangs.
            let _ = tokio::time::timeout(CLEANING_UP, working).await;
        } => {}
    }
    if let Some(remote) = shared.remote.send_replace(None) {
        remote.connection.disconnect().await;
    }
}

async fn keep_connected(mut keeper: Keeper<'_, Event>, shared: &Shared) {
    while let Some(connection) = keeper.connect().await {
        let (remote, gone, home) = match open_session(connection).await {
            Ok(opened) => opened,
            Err(e) => {
                keeper.failed(e);
                continue;
            }
        };
        shared.clean_up(&Fs::Remote(remote.clone())).await;
        shared.remote.send_replace(Some(remote));
        shared.send(Event::Connected { home }).await;
        keeper.until_lost(&gone).await;
        shared.remote.send_replace(None);
    }
    // The UI is gone. The caller waits for the last job.
    std::future::pending().await
}

/// Also returns a token that is cancelled when the session ends, and the folder to start in.
async fn open_session(
    connection: Connection,
) -> Result<(Arc<Remote>, CancellationToken, PathBuf), ssh::Error> {
    let (remote, gone) = Remote::open(connection).await?;
    let home = remote.home().await.map_err(|e| match e {
        Error::Lost => ssh::Error::Unreachable(e.to_string()),
        e => anyhow::Error::from(e).into(),
    })?;
    Ok((Arc::new(remote), gone, home))
}

/// Handles commands until the UI is gone, then cancels all work.
async fn obey(
    shared: &Arc<Shared>,
    mut commands: mpsc::UnboundedReceiver<Command>,
    connect: watch::Sender<()>,
    queue: mpsc::UnboundedSender<Queued>,
) {
    let all = CancellationToken::new();
    let _guard = all.clone().drop_guard();
    let mut jobs: HashMap<u64, CancellationToken> = HashMap::new();
    let mut tasks = JoinSet::new();
    while let Some(command) = commands.recv().await {
        while tasks.try_join_next().is_some() {}
        let shared = shared.clone();
        match command {
            Command::Connect => {
                let _ = connect.send(());
            }
            Command::List { side, path, reply } => {
                tasks.spawn(async move {
                    let result = async { shared.fs(side)?.list(&path).await };
                    let _ = reply.send(result.await.map_err(|e| e.to_string()));
                });
            }
            Command::Stat { path, reply } => {
                tasks.spawn(async move {
                    let result = async { shared.fs(Side::Remote)?.stat(&path).await };
                    let _ = reply.send(result.await.map_err(|e| e.to_string()));
                });
            }
            Command::MakeDir { side, path, reply } => {
                tasks.spawn(async move {
                    let result = async { shared.fs(side)?.make_dir(&path).await };
                    let _ = reply.send(result.await.map_err(|e| e.to_string()));
                });
            }
            Command::Rename { side, from, to, reply } => {
                tasks.spawn(async move {
                    let result = async { shared.fs(side)?.rename(&from, &to).await };
                    let _ = reply.send(result.await.map_err(|e| e.to_string()));
                });
            }
            Command::Start { job, work } => {
                let cancel = all.child_token();
                // Finished jobs are cancelled too.
                jobs.retain(|_, token| !token.is_cancelled());
                jobs.insert(job, cancel.clone());
                let _ = queue.send(Queued { id: job, work, cancel });
            }
            Command::Cancel { job } => {
                if let Some(token) = jobs.remove(&job) {
                    token.cancel();
                }
            }
        }
    }
}

async fn work_through(shared: &Shared, mut queue: mpsc::UnboundedReceiver<Queued>) {
    while let Some(Queued { id, work, cancel }) = queue.recv().await {
        let mut job = Job::new(id, shared.events.clone(), cancel.clone());
        match &work {
            Work::Save { expected, .. } => job.expected = Some(*expected),
            Work::Fetch { to, .. } => job.rename = to.file_name().map(Into::into),
            _ => {}
        }
        let work = async {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            match work {
                Work::Transfer { from, sources, target } => {
                    let to = if from == Side::Local { Side::Remote } else { Side::Local };
                    job.transfer(&shared.fs(from)?, &shared.fs(to)?, sources, &target).await
                }
                Work::Fetch { source, to } => {
                    let folder = to.parent().unwrap_or(Path::new("/"));
                    job.transfer(&shared.fs(Side::Remote)?, &Fs::Local, vec![source], folder).await
                }
                Work::Save { source, target, .. } => {
                    job.transfer(&Fs::Local, &shared.fs(Side::Remote)?, vec![source], &target).await
                }
                Work::Delete { side, paths } => job.delete(&shared.fs(side)?, paths).await,
            }
        };
        let result = work.await;
        cancel.cancel();
        let (summary, leftovers) = job.finish(result);
        if !leftovers.is_empty() {
            shared.leftovers.lock().unwrap().extend(leftovers);
            // The connection may be back already.
            if let Ok(remote) = shared.fs(Side::Remote) {
                shared.clean_up(&remote).await;
            }
        }
        shared.send(Event::Finished { job: id, summary }).await;
    }
}
