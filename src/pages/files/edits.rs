//! Copies of server files that are open in other programs of this computer.

use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use gpui::Context;
use tokio::sync::oneshot;

use super::FilesView;
use super::jobs::{Verb, name_of};
use crate::core::sftp::{self, Meta, Side, Summary, Work};
use crate::core::ssh::runtime;
use crate::tasks;

/// Copies are kept after closing the app, as a program may still have them open.
const KEEP: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Tells whether a file was written since.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stamp(SystemTime, u64);

impl Stamp {
    /// `None` while there is no file; some programs replace it when saving.
    pub fn of(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        Some(Self(meta.modified().ok()?, meta.len()))
    }
}

/// A file of the server that is open in another program of this computer.
pub(super) struct Edit {
    /// On the server.
    pub(super) path: PathBuf,
    pub(super) copy: PathBuf,
    /// The server's file as it was last seen here.
    pub(super) expected: Meta,
    /// Of the copy when it was last the same as on the server. `None` until it is downloaded.
    pub(super) same: Option<Stamp>,
    /// The copy differs.
    pub(super) changed: bool,
    /// Download, or else upload along with the copy's stamp at its start.
    pub(super) job: Option<(u64, Option<Stamp>)>,
}

impl Edit {
    /// Looks at the copy, which may have been written after the last check.
    pub(super) fn is_changed(&self) -> bool {
        self.changed
            || match (self.same, Stamp::of(&self.copy)) {
                (Some(same), Some(now)) => same != now,
                _ => false,
            }
    }
}

impl FilesView {
    /// Whether files were edited here that the server does not have yet.
    pub(super) fn has_unsaved(&self) -> bool {
        self.edits.iter().any(|edit| edit.is_changed() || matches!(edit.job, Some((_, Some(_)))))
    }

    pub(super) fn launch(
        &self,
        open: impl FnOnce() -> Result<(), String> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        tasks::when_done(runtime().spawn_blocking(open), cx, |this, opened, cx| {
            if let Err(e) = opened {
                this.problem = Some(e.into());
                cx.notify();
            }
        })
        .detach();
    }

    /// Downloads a copy of a server's file and opens it.
    pub(super) fn edit(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.problem = None;
        if self.reopen(&path, None, cx) {
            return;
        }
        let (reply, answer) = oneshot::channel();
        let _ = self.commands.send(sftp::Command::Stat { path: path.clone(), reply });
        tasks::when_done(answer, cx, move |this, result, cx| {
            let fetched = result.and_then(|now| {
                // It may have been opened twice in a row, before the first answer.
                if this.reopen(&path, Some(&now), cx) { Ok(()) } else { this.fetch(path, now) }
            });
            if let Err(e) = fetched {
                this.problem = Some(e.into());
            }
            cx.notify();
        })
        .detach();
    }

    /// Opens the copy that is here already, if it has changes or the server's file is still as it
    /// was. Returns whether there is nothing more to do.
    fn reopen(&self, path: &Path, now: Option<&Meta>, cx: &mut Context<Self>) -> bool {
        // Older copies stay watched, as they may still be open.
        let Some(edit) = self.edits.iter().rfind(|edit| edit.path == path) else { return false };
        let Meta { size, modified, .. } = edit.expected;
        let is_same = now.is_some_and(|now| (now.size, now.modified) == (size, modified));
        if edit.job.is_none() {
            // A fresh download would hide the changes.
            if !edit.is_changed() && !(is_same && edit.copy.exists()) {
                return false;
            }
            let copy = edit.copy.clone();
            self.launch(move || open_copy(&copy), cx);
        }
        true
    }

    fn fetch(&mut self, path: PathBuf, expected: Meta) -> Result<(), String> {
        let folder =
            new_folder(&self.services.opened).map_err(|e| format!("cannot open it: {e}"))?;
        let copy = folder.join(path.file_name().ok_or("cannot open it")?);
        let work = Work::Fetch { source: path.clone(), to: copy.clone() };
        let job = self.start(Verb::Open, name_of(&path), Side::Local, work);
        let job = Some((job, None));
        self.edits.push(Edit { path, copy, expected, same: None, changed: false, job });
        Ok(())
    }

    pub(super) fn save_edit(&mut self, copy: &Path, cx: &mut Context<Self>) {
        let Some(i) = self.edits.iter().position(|e| e.copy == copy && e.job.is_none()) else {
            return;
        };
        let edit = &self.edits[i];
        let (Some(stamp), Some(target)) = (Stamp::of(&edit.copy), edit.path.parent()) else {
            return;
        };
        let what = name_of(&edit.path);
        let (source, target, expected) = (edit.copy.clone(), target.to_path_buf(), edit.expected);
        let job =
            self.start(Verb::Upload, what, Side::Remote, Work::Save { source, target, expected });
        self.edits[i].job = Some((job, Some(stamp)));
        cx.notify();
    }

    pub(super) fn edit_finished(&mut self, job: u64, summary: &Summary, cx: &mut Context<Self>) {
        let is_it = |edit: &Edit| edit.job.is_some_and(|(id, _)| id == job);
        let Some(i) = self.edits.iter().position(is_it) else { return };
        let edit = &mut self.edits[i];
        let uploaded = edit.job.take().and_then(|(_, stamp)| stamp);
        let done = summary.files == 1;
        match uploaded {
            None if done => {
                let copy = edit.copy.clone();
                if let Err(e) = protect(&copy) {
                    self.problem = Some(e.to_string().into());
                    self.edits.remove(i);
                    return;
                }
                edit.same = Stamp::of(&copy);
                // Its progress is no news once the file is open.
                self.jobs.retain(|j| j.id != job);
                self.launch(move || open_copy(&copy), cx);
                self.watch(cx);
            }
            None => drop(self.edits.remove(i)),
            Some(stamp) if done => {
                edit.same = Some(stamp);
                edit.changed = Stamp::of(&edit.copy).is_some_and(|now| now != stamp);
                if let Some(saved) = summary.saved {
                    edit.expected = saved;
                }
            }
            // Still changed, so it can be tried again.
            Some(_) => {}
        }
    }

    fn watch(&mut self, cx: &mut Context<Self>) {
        if self.watching.is_some() {
            return;
        }
        self.watching = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let checked = this.update(cx, |this, cx| {
                    for edit in this.edits.iter_mut().filter(|e| e.job.is_none() && !e.changed) {
                        if edit.is_changed() {
                            edit.changed = true;
                            cx.notify();
                        }
                    }
                });
                if checked.is_err() {
                    break;
                }
            }
        }));
    }

    pub(super) fn discard_edit(&mut self, copy: &Path, cx: &mut Context<Self>) {
        for edit in self.edits.iter_mut().filter(|e| e.copy == copy) {
            // While a program replaces the copy there is none. Then the next check finds it.
            edit.same = Stamp::of(&edit.copy).or(edit.same);
            edit.changed = false;
        }
        cx.notify();
    }
}

/// A new folder that only the user can read.
fn new_folder(opened: &Path) -> io::Result<PathBuf> {
    let folder = opened.join(uuid::Uuid::new_v4().simple().to_string());
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&folder)?;
    Ok(folder)
}

/// Removes copies nobody has touched for a week.
pub fn clean_up(opened: &Path) {
    clean_up_in(opened, SystemTime::now() - KEEP);
}

fn clean_up_in(root: &Path, before: SystemTime) {
    for folder in fs::read_dir(root).into_iter().flatten().flatten() {
        // Only what `new_folder` made.
        let name = folder.file_name();
        if uuid::Uuid::try_parse(&name.to_string_lossy()).is_err() {
            continue;
        }
        let times = fs::read_dir(folder.path()).into_iter().flatten().flatten();
        let times = times.map(|file| file.path()).chain([folder.path()]);
        // Copies carry the server's time, but the folder's own is that of opening.
        let last = times.filter_map(|path| fs::metadata(path).ok()?.modified().ok()).max();
        if last.is_some_and(|last| last < before) {
            let _ = fs::remove_dir_all(folder.path());
        }
    }
}

/// Makes a fresh copy private and writable, and never executable: opening a file must not run it.
pub fn protect(copy: &Path) -> io::Result<()> {
    fs::set_permissions(copy, fs::Permissions::from_mode(0o600))
}

/// Opens a file of this computer in the program the user has for it.
/// Blocks until that has started.
pub fn open(path: &Path) -> Result<(), String> {
    if cfg!(target_os = "macos") { start("open", &[], path) } else { start("xdg-open", &[], path) }
}

/// Opens a copy of a server's file, but never in a program that would run it.
pub fn open_copy(path: &Path) -> Result<(), String> {
    let active = is_active(path);
    if cfg!(target_os = "macos") {
        // Many settings files have no program of their own; a text editor always helps.
        return if active { Err(String::new()) } else { open(path) }
            .or_else(|_| start("open", &["-t"], path));
    }
    if active {
        return Err("this kind of file could run a program here; download it instead".into());
    }
    open(path)
}

fn start(program: &str, args: &[&str], path: &Path) -> Result<(), String> {
    if cfg!(test) {
        // Nothing of the user's may start because of a test.
        return Ok(());
    }
    let mut command = Command::new(program);
    command.args(args).arg(path);
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    match command.status() {
        Ok(status) if status.success() => Ok(()),
        Ok(_) => Err("no program can open this file".into()),
        Err(e) => Err(format!("cannot run {program}: {e}")),
    }
}

/// Files whose usual program runs, installs or mounts them, or follows an address in them.
fn is_active(path: &Path) -> bool {
    const ANYWHERE: [&str; 14] = [
        "jar",
        "jnlp",
        "desktop",
        "exe",
        "msi",
        "bat",
        "cmd",
        "ps1",
        "vbs",
        "run",
        "appimage",
        "flatpakref",
        "url",
        "iso",
    ];
    const MACOS: [&str; 28] = [
        "command",
        "tool",
        "sh",
        "bash",
        "zsh",
        "csh",
        "ksh",
        "fish",
        "terminal",
        "app",
        "pkg",
        "mpkg",
        "dmg",
        "workflow",
        "action",
        "scpt",
        "scptd",
        "applescript",
        "py",
        "pyw",
        "pyc",
        "inetloc",
        "webloc",
        "fileloc",
        "ftploc",
        "mobileconfig",
        "prefpane",
        "shortcut",
    ];
    let extension = path.extension().unwrap_or_default().to_string_lossy().to_lowercase();
    ANYWHERE.contains(&&*extension) || cfg!(target_os = "macos") && MACOS.contains(&&*extension)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ssh::tests::TempDir;

    #[test]
    fn cleans_up_only_old_copies() {
        let dir = TempDir::new("edits");
        let root = dir.file("opened");
        let (copy, other) = (new_folder(&root).unwrap(), root.join("x"));
        assert_eq!(fs::metadata(&copy).unwrap().permissions().mode() & 0o777, 0o700);
        fs::create_dir(&other).unwrap();
        for folder in [&copy, &other] {
            fs::write(folder.join("file"), "x").unwrap();
        }
        let hour = Duration::from_secs(3600);
        clean_up_in(&root, SystemTime::now() - hour);
        assert!(copy.exists());
        clean_up_in(&root, SystemTime::now() + hour);
        assert!(!copy.exists() && other.exists());
    }

    #[test]
    fn notices_that_a_copy_was_edited() {
        let dir = TempDir::new("edited");
        let copy = dir.file("app.conf");
        let kind = sftp::Kind::File;
        let expected = Meta { kind, size: 3, modified: None, mode: 0o600, owner: None };
        let path = "/etc/app.conf".into();
        let mut edit =
            Edit { path, copy: copy.clone(), expected, same: None, changed: false, job: None };
        fs::write(&copy, "one").unwrap();
        assert!(!edit.is_changed(), "it is not downloaded yet");
        edit.same = Stamp::of(&copy);
        assert!(!edit.is_changed());
        fs::write(&copy, "three").unwrap();
        assert!(edit.is_changed());
        fs::remove_file(&copy).unwrap();
        assert!(!edit.is_changed(), "a program may be replacing it");
        edit.changed = true;
        assert!(edit.is_changed());
    }

    #[test]
    fn notices_changes_and_protects() {
        let dir = TempDir::new("stamps");
        let file = dir.file("run.command");
        assert_eq!(Stamp::of(&file), None);
        fs::write(&file, "one").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        let before = Stamp::of(&file);
        protect(&file).unwrap();
        assert_eq!(Stamp::of(&file), before);
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        fs::write(&file, "three").unwrap();
        assert_ne!(Stamp::of(&file), before);
        assert!(is_active(Path::new("tool.JAR")) && !is_active(Path::new("app.conf")));
    }
}
