//! Transfers and recursive deletes.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use futures::stream::{self, StreamExt as _};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::fs::{CONCURRENCY, Error, Fs, Kind, Meta};
use super::{Answer, Choice, Event};
use crate::core::ssh::sanitize;

const REPORT_EVERY: Duration = Duration::from_millis(100);
const BUFFER: usize = 256 * 1024;
/// Total size of files copied at the same time. Larger ones go alone, as they fill the line.
const COPYING_KIB: u32 = 2048;
/// Ends the endless tree of a server that passes off links as folders.
const MAX_DEPTH: usize = 100;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Progress {
    /// Still finding out what there is to do, so the totals grow.
    pub scanning: bool,
    pub bytes_done: u64,
    pub bytes_total: u64,
    /// Files that need no more work, whether copied, skipped or failed.
    pub files_done: usize,
    pub files_total: usize,
    pub current: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Did all it could; see the errors.
    Completed,
    Cancelled,
    ConnectionLost,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Summary {
    pub outcome: Outcome,
    /// Copied or deleted.
    pub files: usize,
    /// Copied.
    pub bytes: u64,
    /// Left alone because the target exists and the user chose so.
    pub skipped: usize,
    /// Symlinks inside folders, which are not copied.
    pub links_skipped: usize,
    /// Path at the source, and what went wrong.
    pub errors: Vec<(PathBuf, String)>,
    /// How the server describes the file that [`Work::Save`](super::Work::Save) put there.
    pub saved: Option<Meta>,
}

pub struct Job {
    pub id: u64,
    pub events: mpsc::Sender<Event>,
    pub cancel: CancellationToken,
    /// Replaced without asking if it is still like this.
    pub expected: Option<Meta>,
    /// Name for the copy, instead of that of the source.
    pub rename: Option<PathBuf>,
    /// "Apply to all". Locked while asking, so there is one question at a time.
    policy: tokio::sync::Mutex<Option<Choice>>,
    copying: Semaphore,
    state: Mutex<State>,
}

struct State {
    progress: Progress,
    reported: Option<Instant>,
    summary: Summary,
    /// Temporary files that could not be removed as the connection was lost.
    leftovers: Vec<PathBuf>,
}

/// Something found while scanning.
#[derive(Clone)]
struct Item {
    source: PathBuf,
    /// Path below the target folder.
    relative: PathBuf,
    meta: Meta,
    /// Part of the size already reported as done.
    counted: u64,
}

#[derive(Default)]
struct Tree {
    /// Parents before children.
    dirs: Vec<Item>,
    others: Vec<Item>,
}

/// Splits folders, sorted from the top, by how deep they lie.
fn levels(dirs: Vec<Item>) -> Vec<Vec<Item>> {
    let depth = |dir: &Item| dir.relative.components().count();
    let mut levels: Vec<Vec<Item>> = Vec::new();
    for dir in dirs {
        match levels.last_mut() {
            Some(level) if depth(&level[0]) == depth(&dir) => level.push(dir),
            _ => levels.push(vec![dir]),
        }
    }
    levels
}

impl Job {
    pub fn new(id: u64, events: mpsc::Sender<Event>, cancel: CancellationToken) -> Self {
        let summary = Summary {
            outcome: Outcome::Completed,
            files: 0,
            bytes: 0,
            skipped: 0,
            links_skipped: 0,
            errors: vec![],
            saved: None,
        };
        let state =
            State { progress: Progress::default(), reported: None, summary, leftovers: vec![] };
        Self {
            id,
            events,
            cancel,
            expected: None,
            rename: None,
            policy: Default::default(),
            copying: Semaphore::new(COPYING_KIB as usize),
            state: Mutex::new(state),
        }
    }

    /// Returns the summary and the temporary files left on the server.
    pub fn finish(self, result: Result<(), Error>) -> (Summary, Vec<PathBuf>) {
        let State { mut summary, leftovers, .. } = self.state.into_inner().unwrap();
        summary.outcome = match result {
            Err(Error::Lost) => Outcome::ConnectionLost,
            Err(Error::Cancelled) => Outcome::Cancelled,
            Ok(()) | Err(Error::Failed(_)) => Outcome::Completed,
        };
        (summary, leftovers)
    }

    pub async fn transfer(
        &self,
        from: &Fs,
        to: &Fs,
        sources: Vec<PathBuf>,
        target: &Path,
    ) -> Result<(), Error> {
        let tree = self.scan(from, sources, true).await?;
        let (created, refused) = self.make_dirs(to, tree.dirs, target).await?;
        let refused = &refused;
        self.each(tree.others.into_iter().map(|mut item| async move {
            let copied = match item.relative.parent() {
                Some(parent) if refused.contains(parent) => Ok(()),
                _ => self.copy(from, to, &mut item, target).await,
            };
            self.settle(&item, copied)
        }))
        .await?;

        // Last, as adding files changes the time and a read-only folder would not take them.
        for level in levels(created).into_iter().rev() {
            self.for_dirs(level.into_iter().map(|dir| async move {
                let Meta { mode, modified, .. } = dir.meta;
                let path = target.join(&dir.relative);
                let set = self.or_cancel(to.set_attributes(&path, mode & 0o777, modified)).await;
                (dir.source, set)
            }))
            .await?;
        }
        Ok(())
    }

    /// Creates folders that are not there yet. Returns them, and the paths of those that failed.
    async fn make_dirs(
        &self,
        to: &Fs,
        dirs: Vec<Item>,
        target: &Path,
    ) -> Result<(Vec<Item>, HashSet<PathBuf>), Error> {
        let (mut created, mut refused) = (Vec::new(), HashSet::new());
        for level in levels(dirs) {
            let (below_refused, open): (Vec<_>, Vec<_>) = level
                .into_iter()
                .partition(|dir| dir.relative.parent().is_some_and(|p| refused.contains(p)));
            refused.extend(below_refused.into_iter().map(|dir| dir.relative));
            let making = open.into_iter().map(|dir| async move {
                let made = self.make_dir(to, &target.join(&dir.relative), &dir.meta).await;
                (dir, made)
            });
            let mut making = stream::iter(making).buffered(CONCURRENCY);
            while let Some((dir, made)) = making.next().await {
                match made {
                    Ok(true) => created.push(dir),
                    Ok(false) => {}
                    Err(e) => {
                        self.note(&dir.source, e)?;
                        refused.insert(dir.relative);
                    }
                }
            }
        }
        Ok((created, refused))
    }

    /// Works on several folders at once, none of which may lie in another, and notes the failures.
    async fn for_dirs<F: Future<Output = (PathBuf, Result<(), Error>)>>(
        &self,
        work: impl Iterator<Item = F>,
    ) -> Result<(), Error> {
        let mut results = stream::iter(work).buffered(CONCURRENCY);
        while let Some((source, result)) = results.next().await {
            if let Err(e) = result {
                self.note(&source, e)?;
            }
        }
        Ok(())
    }

    pub async fn delete(&self, fs: &Fs, paths: Vec<PathBuf>) -> Result<(), Error> {
        let tree = self.scan(fs, paths, false).await?;
        self.each(tree.others.into_iter().map(|item| async move {
            self.begin(&item);
            let removed = self.or_cancel(fs.remove_file(&item.source)).await;
            if removed.is_ok() {
                self.state.lock().unwrap().summary.files += 1;
            }
            self.settle(&item, removed)
        }))
        .await?;
        // Folders that keep something need no errors of their own.
        let mut kept = HashSet::new();
        for (path, _) in &self.state.lock().unwrap().summary.errors {
            kept.extend(path.ancestors().map(Path::to_path_buf));
        }
        for mut level in levels(tree.dirs).into_iter().rev() {
            level.retain(|dir| !kept.contains(&dir.source));
            self.for_dirs(level.into_iter().map(|dir| async move {
                let removed = self.or_cancel(fs.remove_dir(&dir.source)).await;
                (dir.source, removed)
            }))
            .await?;
        }
        Ok(())
    }

    /// Runs several at once. An error ends the job, but only after all had the chance to
    /// clean up.
    async fn each<F: Future<Output = Result<(), Error>>>(
        &self,
        work: impl Iterator<Item = F>,
    ) -> Result<(), Error> {
        let mut results = stream::iter(work).buffer_unordered(CONCURRENCY);
        let mut outcome = Ok(());
        while let Some(result) = results.next().await {
            if outcome.is_ok() && result.is_err() {
                outcome = result;
                self.cancel.cancel();
            }
        }
        outcome
    }

    /// Lists everything below `paths`. Only `paths` themselves may be links to follow.
    async fn scan(&self, fs: &Fs, paths: Vec<PathBuf>, follow: bool) -> Result<Tree, Error> {
        self.update(|p| p.scanning = true);
        let mut tree = Tree::default();
        let mut level = Vec::new();
        for source in paths {
            let meta = async {
                if follow {
                    return fs.stat(&source).await;
                }
                fs.lstat(&source).await?.ok_or(Error::failed("no such file or folder"))
            };
            let found = match (self.or_cancel(meta).await, source.file_name()) {
                (Ok(meta), Some(name)) => {
                    let relative = self.rename.clone().unwrap_or_else(|| name.into());
                    Ok(Item { relative, source, meta, counted: 0 })
                }
                (Ok(_), None) => Err((source, Error::failed("not a file or folder by itself"))),
                (Err(e), _) => Err((source, e)),
            };
            match found {
                Ok(item) => self.sort_in(item, &mut tree, &mut level),
                Err((source, e)) => self.note(&source, e)?,
            }
        }
        let mut depth = 0;
        while !level.is_empty() {
            depth += 1;
            tree.dirs.extend(level.iter().cloned());
            let listings = level.into_iter().map(|dir| async move {
                let listing = if depth > MAX_DEPTH {
                    Err(Error::failed("folders are nested too deeply"))
                } else {
                    self.or_cancel(fs.read_dir(&dir.source)).await
                };
                (dir, listing)
            });
            let mut listings = stream::iter(listings).buffer_unordered(CONCURRENCY);
            let mut next = Vec::new();
            while let Some((dir, listing)) = listings.next().await {
                let (entries, bad_names) = match listing {
                    Ok(listing) => listing,
                    Err(e) => {
                        self.note(&dir.source, e)?;
                        continue;
                    }
                };
                for name in bad_names {
                    let text = format!("the server sent an unsafe file name: {name:?}");
                    self.note(&dir.source, Error::Failed(text))?;
                }
                for entry in entries {
                    let item = Item {
                        source: dir.source.join(&entry.name),
                        relative: dir.relative.join(&entry.name),
                        meta: entry.meta,
                        counted: 0,
                    };
                    match item.meta.kind {
                        Kind::Link if follow => {
                            self.state.lock().unwrap().summary.links_skipped += 1;
                        }
                        Kind::Other if follow => {
                            self.note(&item.source, Error::failed("not a regular file"))?;
                        }
                        _ => self.sort_in(item, &mut tree, &mut next),
                    }
                }
            }
            level = next;
        }
        self.update(|p| p.scanning = false);
        Ok(tree)
    }

    fn sort_in(&self, item: Item, tree: &mut Tree, dirs: &mut Vec<Item>) {
        if item.meta.kind == Kind::Dir {
            dirs.push(item);
        } else {
            self.update(|p| {
                p.files_total += 1;
                p.bytes_total += item.meta.size;
            });
            tree.others.push(item);
        }
    }

    /// Returns false if the folder was there already.
    async fn make_dir(&self, to: &Fs, path: &Path, source: &Meta) -> Result<bool, Error> {
        match self.or_cancel(to.make_dir(path)).await {
            Ok(()) => {
                // Stays writable until filled.
                let mode = source.mode & 0o777 | 0o700;
                match self.or_cancel(to.set_attributes(path, mode, None)).await {
                    // Reported when it fails again at the end.
                    Ok(()) | Err(Error::Failed(_)) => Ok(true),
                    Err(e) => Err(e),
                }
            }
            Err(Error::Failed(e)) => match self.or_cancel(to.stat(path)).await {
                Ok(meta) if meta.kind == Kind::Dir => Ok(false),
                Ok(_) => Err(Error::failed("a file with this name is in the way")),
                Err(Error::Failed(_)) => Err(Error::Failed(e)),
                Err(e) => Err(e),
            },
            Err(e) => Err(e),
        }
    }

    async fn copy(&self, from: &Fs, to: &Fs, item: &mut Item, target: &Path) -> Result<(), Error> {
        if item.meta.kind != Kind::File {
            return Err(Error::failed("not a regular file"));
        }
        let mut target = target.join(&item.relative);
        let mut mode = item.meta.mode & 0o777;
        let mut existing = self.or_cancel(to.lstat(&target)).await?;
        if let Some(Meta { kind: Kind::Link, .. }) = existing {
            match self.or_cancel(to.stat(&target)).await {
                Ok(meta) => {
                    // Write through the link instead of replacing it.
                    target = self.or_cancel(to.canonicalize(&target)).await?;
                    existing = Some(meta);
                }
                // Leads nowhere.
                Err(Error::Failed(_)) => {}
                Err(e) => return Err(e),
            }
        }
        if let Some(existing) = existing {
            match existing.kind {
                Kind::Dir => return Err(Error::failed("a folder with this name is in the way")),
                Kind::Other => return Err(Error::failed("a special file is in the way")),
                Kind::File => mode = existing.mode & 0o777,
                // Broken.
                _ => {}
            }
            let known = self.expected.is_some_and(|expected| {
                (expected.size, expected.modified) == (existing.size, existing.modified)
            });
            if !known && self.ask(&target, existing, item.meta).await? == Choice::Skip {
                self.state.lock().unwrap().summary.skipped += 1;
                return Ok(());
            }
        }

        let share = item.meta.size.div_ceil(1024).clamp(32, COPYING_KIB.into()) as u32;
        let permit = async { Ok(self.copying.acquire_many(share).await.expect("never closed")) };
        let _permit = self.or_cancel(permit).await?;
        self.begin(item);
        let dir = target.parent().unwrap_or(Path::new("/"));
        let temporary = || dir.join(format!(".milliways-{}.part", Uuid::new_v4().simple()));
        let temp = temporary();
        let placed = async {
            let bytes = self.fill(from, to, item, &temp).await?;
            // Before the mode, which it may reset.
            let owner = match existing.and_then(|existing| existing.owner) {
                Some(owner) => to.keep_owner(&temp, owner).await,
                None => Ok(()),
            };
            let attributes = to.set_attributes(&temp, mode, item.meta.modified).await.and(owner);
            let mut saved = None;
            if self.expected.is_some() {
                // The upload may have taken long enough for somebody else to write the file.
                let now = self.or_cancel(to.lstat(&target)).await?;
                let version = |meta: Option<Meta>| meta.map(|m| (m.size, m.modified));
                if version(now) != version(existing) {
                    return Err(Error::failed("it was changed on the server meanwhile; try again"));
                }
                // Asked before anyone else can get to it.
                saved = Some(self.or_cancel(to.stat(&temp)).await?);
            }
            // Not cancelled halfway, as it may take several steps.
            if existing.is_some() {
                let spare = temporary();
                if to.replace(&temp, &target, &spare).await? {
                    self.state.lock().unwrap().leftovers.push(spare);
                }
            } else {
                to.rename(&temp, &target).await?;
            }
            Ok((bytes, attributes, saved))
        };
        match placed.await {
            Ok((bytes, attributes, saved)) => {
                let mut state = self.state.lock().unwrap();
                state.summary.files += 1;
                state.summary.bytes += bytes;
                state.summary.saved = saved;
                drop(state);
                attributes.map_err(|e| match e {
                    Error::Failed(e) => Error::Failed(format!(
                        "copied, but not its owner, time and permissions: {e}"
                    )),
                    e => e,
                })
            }
            Err(e) => {
                if let Err(Error::Lost) = to.remove_file(&temp).await {
                    self.state.lock().unwrap().leftovers.push(temp);
                }
                Err(e)
            }
        }
    }

    /// Copies the contents and returns their length.
    async fn fill(&self, from: &Fs, to: &Fs, item: &mut Item, temp: &Path) -> Result<u64, Error> {
        let mut reader = self.or_cancel(from.open(&item.source)).await?;
        // Waits for the answer even if cancelled: a file created later would be left behind.
        let mut writer = to.create(temp).await?;
        let mut buffer = vec![0; BUFFER];
        let mut copied = 0;
        loop {
            let n = self.or_cancel(async { Ok(reader.read(&mut buffer).await?) }).await?;
            if n == 0 {
                break;
            }
            self.or_cancel(async { Ok(writer.write_all(&buffer[..n]).await?) }).await?;
            copied += n as u64;
            // The file may have grown since the scan.
            let counted = (n as u64).min(item.meta.size - item.counted);
            item.counted += counted;
            self.update(|p| p.bytes_done += counted);
        }
        // Waits until everything is written.
        self.or_cancel(async { Ok(writer.shutdown().await?) }).await?;
        Ok(copied)
    }

    async fn ask(&self, target: &Path, existing: Meta, incoming: Meta) -> Result<Choice, Error> {
        self.or_cancel(async {
            let mut policy = self.policy.lock().await;
            if let Some(choice) = *policy {
                return Ok(choice);
            }
            let (reply, answer) = oneshot::channel();
            let (job, target) = (self.id, target.to_path_buf());
            let _ =
                self.events.send(Event::Conflict { job, target, existing, incoming, reply }).await;
            let Ok(Answer { choice, apply_to_all }) = answer.await else {
                return Err(Error::Cancelled);
            };
            if choice == Choice::Cancel {
                return Err(Error::Cancelled);
            }
            if apply_to_all {
                *policy = Some(choice);
            }
            Ok(choice)
        })
        .await
    }

    async fn or_cancel<T>(&self, work: impl Future<Output = Result<T, Error>>) -> Result<T, Error> {
        self.cancel.run_until_cancelled(work).await.unwrap_or(Err(Error::Cancelled))
    }

    /// Notes a failure of one item; passes on what concerns the whole job.
    fn note(&self, source: &Path, e: Error) -> Result<(), Error> {
        let Error::Failed(text) = e else { return Err(e) };
        self.state.lock().unwrap().summary.errors.push((source.to_path_buf(), text));
        Ok(())
    }

    fn begin(&self, item: &Item) {
        self.update(|p| p.current = sanitize(&item.relative.to_string_lossy()));
    }

    /// Marks an item as needing no more work.
    fn settle(&self, item: &Item, result: Result<(), Error>) -> Result<(), Error> {
        self.update(|p| {
            p.files_done += 1;
            p.bytes_done += item.meta.size - item.counted;
        });
        result.or_else(|e| self.note(&item.source, e))
    }

    fn update(&self, change: impl FnOnce(&mut Progress)) {
        let mut state = self.state.lock().unwrap();
        change(&mut state.progress);
        if state.reported.is_none_or(|at| at.elapsed() >= REPORT_EVERY) {
            state.reported = Some(Instant::now());
            // A busy UI can do without.
            let progress = state.progress.clone();
            let _ = self.events.try_send(Event::Progress { job: self.id, progress });
        }
    }
}
