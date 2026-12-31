//! The files page, on the system's own sshd. No program is started for an opened file.

use std::fs;
use std::path::PathBuf;

use gpui::{ExternalPaths, FileDropEvent};

use super::*;
use crate::core::ssh::tests::{Sshd, openssh};
use crate::core::tailscale::tests::Fake;

/// A user and a server, each with a folder of files.
struct Pair {
    home: Home,
    host: Host,
    _sshd: Sshd,
}

impl Pair {
    /// `None` without an sshd, if that is allowed.
    fn new() -> Option<Self> {
        Self::with(Setup::default(), |_| {})
    }

    fn with(setup: Setup, change: impl FnOnce(&mut Host)) -> Option<Self> {
        let home = Home::with(setup);
        for folder in ["home", "remote"] {
            fs::create_dir(home.folder.file(folder)).unwrap();
        }
        let sftp =
            format!("Subsystem sftp internal-sftp -d {}", home.folder.file("remote").display());
        let running = openssh(&home.folder, "", &sftp, "StrictHostKeyChecking no");
        let (sshd, port, _) = runtime().block_on(running)?;
        let host = home.save_with("web", port, change);
        Some(Self { home, host, _sshd: sshd })
    }

    fn here(&self, name: &str) -> PathBuf {
        self.home.folder.file("home").join(name)
    }

    fn there(&self, name: &str) -> PathBuf {
        self.home.folder.file("remote").join(name)
    }

    /// The copy of the only server file that was opened.
    fn copy(&self) -> Option<PathBuf> {
        let folder = fs::read_dir(self.home.folder.file("opened")).ok()?.next()?.unwrap().path();
        Some(fs::read_dir(folder).ok()?.next()?.unwrap().path())
    }

    /// Opens the page and waits for the files of the server.
    fn open<'a>(&self, cx: &'a mut TestAppContext) -> App<'a> {
        let mut app = self.home.open(cx);
        app.open_files(&self.host);
        app
    }

    /// Opens the server's only file and changes the copy, as another program would.
    fn edit<'a>(&self, cx: &'a mut TestAppContext) -> App<'a> {
        let mut app = self.open(cx);
        app.edit_the_only_file(self);
        app
    }
}

fn read(file: PathBuf) -> String {
    fs::read_to_string(file).unwrap_or_default()
}

const UPDATE: &str = "Update on web";

impl App<'_> {
    fn open_files(&mut self, host: &Host) {
        self.perform(Do::Page(ServerPage::Files, host.id.clone()));
        self.until("listed the files", |app| {
            app.page_status() == Status::Connected && app.folder_is_listed()
        });
    }

    /// The list of servers names the folder once the server has answered.
    fn folder_is_listed(&self) -> bool {
        self.read(|w, cx| match &w.open[w.active.unwrap()] {
            Content::Page(open) => match open.view.state(cx).fact {
                crate::module::Fact::Path(path) => !path.is_empty(),
                _ => false,
            },
            _ => false,
        })
    }

    fn edit_the_only_file(&mut self, pair: &Pair) {
        self.press("tab");
        // Until the first answer there is nothing to choose.
        self.until("opened the file", |app| {
            if pair.copy().is_none() {
                app.press("down enter");
            }
            pair.copy().is_some_and(|copy| !read(copy).is_empty())
        });
        // Downloading ends with noting how the copy looks.
        self.until("finished the download", |app| app.loss().is_none());
        fs::write(pair.copy().unwrap(), "changed here").unwrap();
        self.until("noticed the change", |app| app.sees(UPDATE));
    }

    fn loss(&self) -> Option<crate::module::Loss> {
        self.read(|w, cx| w.open.iter().filter_map(|content| content.loss(cx)).max())
    }
}

#[gpui::test]
fn files_are_copied_both_ways(cx: &mut TestAppContext) {
    let Some(pair) = Pair::new() else { return };
    fs::write(pair.here("a.txt"), "from here").unwrap();
    fs::write(pair.there("0.txt"), "from there").unwrap();
    let mut app = pair.open(cx);
    app.press("down f5");
    app.until("uploaded", |_| read(pair.there("a.txt")) == "from here");
    app.press("tab home f5");
    app.until("downloaded", |_| read(pair.here("0.txt")) == "from there");
}

#[gpui::test]
fn one_answer_can_count_for_all_files(cx: &mut TestAppContext) {
    let Some(pair) = Pair::new() else { return };
    for name in ["a", "b", "c"] {
        fs::write(pair.here(name), "mine").unwrap();
        fs::write(pair.there(name), "theirs, longer").unwrap();
    }
    let all = |text: &str| ["a", "b", "c"].iter().all(|name| read(pair.there(name)) == text);
    let mut app = pair.open(cx);
    app.press("secondary-a f5");
    app.until("asks", |app| app.sees("Keep the server’s"));
    app.click("all");
    app.click("Keep the server’s");
    app.until("finished", |app| app.loss().is_none());
    assert!(all("theirs, longer"));

    app.press("f5");
    app.until("asks", |app| app.sees("Replace with yours"));
    // Enter chooses nothing here.
    app.press("enter");
    assert!(app.sees("Replace with yours") && all("theirs, longer"));
    app.click("all");
    app.click("Replace with yours");
    app.until("replaced all", |_| all("mine"));
}

#[gpui::test]
fn each_file_is_asked_about_without_that(cx: &mut TestAppContext) {
    let Some(pair) = Pair::new() else { return };
    for name in ["a", "b"] {
        fs::write(pair.here(name), "mine").unwrap();
        fs::write(pair.there(name), "theirs, longer").unwrap();
    }
    let mut app = pair.open(cx);
    app.press("secondary-a f5");
    app.until("asks", |app| app.sees("Replace with yours"));
    app.click("Replace with yours");
    app.until("replaced one and asks about the other", |app| {
        let replaced = ["a", "b"].iter().filter(|name| read(pair.there(name)) == "mine").count();
        replaced == 1 && app.sees("Replace with yours")
    });
    app.press("escape");
    app.until("stopped", |app| app.loss().is_none());
    let kept = ["a", "b"].iter().filter(|name| read(pair.there(name)) != "mine").count();
    assert_eq!(kept, 1);
}

#[gpui::test]
fn deleting_takes_more_than_enter(cx: &mut TestAppContext) {
    let Some(pair) = Pair::new() else { return };
    fs::write(pair.here("a.txt"), "x").unwrap();
    let mut app = pair.open(cx);
    app.press("down delete");
    assert!(app.sees("Delete a.txt"));
    app.press("enter escape");
    assert!(!app.sees("Delete a.txt") && pair.here("a.txt").exists() && app.loss().is_none());
    app.press("delete");
    app.click("Delete a.txt");
    app.until("deleted it", |_| !pair.here("a.txt").exists());
}

#[gpui::test]
fn names_are_changed_in_place(cx: &mut TestAppContext) {
    let Some(pair) = Pair::new() else { return };
    fs::write(pair.here("old"), "x").unwrap();
    let mut app = pair.open(cx);
    app.press("down f2 home shift-end backspace");
    app.write("a/b");
    app.press("enter");
    assert!(app.sees("Rename") && pair.here("old").exists(), "a name is no path");
    app.press("home shift-end backspace");
    app.write("new");
    app.press("enter");
    app.until("renamed it", |_| pair.here("new").exists());
}

#[gpui::test]
fn an_edited_file_is_uploaded_only_after_a_click(cx: &mut TestAppContext) {
    let Some(pair) = Pair::new() else { return };
    fs::write(pair.there("app.conf"), "original").unwrap();
    let mut app = pair.edit(cx);
    assert_eq!(read(pair.there("app.conf")), "original");
    app.click(UPDATE);
    app.until("uploaded", |app| {
        read(pair.there("app.conf")) == "changed here" && app.loss().is_none()
    });
    // Nothing is lost any more, so nothing is asked.
    app.command("w");
    assert!(app.open().is_empty());
}

#[gpui::test]
fn a_file_changed_on_both_sides_is_asked_about(cx: &mut TestAppContext) {
    let Some(pair) = Pair::new() else { return };
    fs::write(pair.there("app.conf"), "original").unwrap();
    let mut app = pair.edit(cx);
    fs::write(pair.there("app.conf"), "changed there meanwhile").unwrap();
    app.click(UPDATE);
    app.until("asks", |app| app.sees("Keep the server’s"));
    app.click("Keep the server’s");
    app.until("offers it again", |app| app.sees(UPDATE));
    assert_eq!(read(pair.there("app.conf")), "changed there meanwhile");

    app.click(UPDATE);
    app.until("asks", |app| app.sees("Replace with yours"));
    app.click("Replace with yours");
    app.until("uploaded", |_| read(pair.there("app.conf")) == "changed here");
}

#[gpui::test]
fn closing_with_unsaved_edits_asks_first(cx: &mut TestAppContext) {
    let Some(pair) = Pair::new() else { return };
    fs::write(pair.there("app.conf"), "original").unwrap();
    let mut app = pair.edit(cx);
    let lose = "Close and lose the changes";
    app.command("w");
    assert!(app.sees(lose));
    app.press("enter");
    assert_eq!(app.open(), ["web Files"]);
    app.click("Keep open");
    assert!(!app.sees(lose) && app.sees(UPDATE));

    assert!(!app.cx.simulate_close(), "the window has to stay as well");
    assert!(app.sees("Quit and lose the changes"));
    app.press("escape");
    app.command("w");
    app.click(lose);
    assert!(app.open().is_empty());
    assert_eq!(read(pair.there("app.conf")), "original");
}

#[gpui::test]
fn closing_while_files_are_copied_asks_first(cx: &mut TestAppContext) {
    let Some(pair) = Pair::new() else { return };
    fs::write(pair.here("a"), "mine").unwrap();
    fs::write(pair.there("a"), "theirs, longer").unwrap();
    let mut app = pair.open(cx);
    // Waits for an answer, so it is certainly not finished.
    app.press("down f5");
    app.until("asks", |app| app.sees("Replace with yours"));
    let stop = "Close and stop the work";
    app.command("w");
    assert!(app.sees(stop));
    app.press("escape");
    assert_eq!(app.open(), ["web Files"]);
    assert!(app.sees("Replace with yours"));
    app.command("w");
    app.click(stop);
    assert!(app.open().is_empty());
    assert_eq!(read(pair.there("a")), "theirs, longer");
}

#[gpui::test]
fn taking_an_exit_node_over_asks_about_unsaved_edits(cx: &mut TestAppContext) {
    let tailscale = Fake::new("edits", "", true);
    let setup = Setup { tailscale: Some(Cli(tailscale.cli())), ..Setup::default() };
    let Some(pair) = Pair::with(setup, |host| host.exit_node = Some("one".into())) else { return };
    fs::write(pair.there("app.conf"), "original").unwrap();
    let other = pair.home.server_with("other", |host| host.exit_node = Some("two".into()));
    let mut app = pair.edit(cx);
    app.open_terminal(&other);
    app.until("says what is in the way", |app| app.sees("Close web and connect"));
    app.click("Close web and connect");
    assert!(app.sees("Close and lose the changes"));
    app.click("Keep open");
    assert_eq!(app.open(), ["web Files", "other"]);

    app.click("Close web and connect");
    app.click("Close and lose the changes");
    app.connected();
    assert_eq!(app.open(), ["other"]);
}

#[gpui::test]
fn files_dropped_on_a_terminal_wait_for_a_folder(cx: &mut TestAppContext) {
    let Some(pair) = Pair::new() else { return };
    fs::write(pair.here("a.txt"), "dropped").unwrap();
    let mut app = pair.home.open(cx);
    app.connect(&pair.host);
    let position = point(px(700.), px(400.));
    let paths = ExternalPaths(vec![pair.here("a.txt")].into());
    app.cx.simulate_event(FileDropEvent::Entered { position, paths });
    app.cx.simulate_event(FileDropEvent::Pending { position });
    app.cx.simulate_event(FileDropEvent::Submit { position });
    assert_eq!(app.shown(), "web Files");
    app.until("listed the files", |app| app.folder_is_listed());
    assert!(!pair.there("a.txt").exists());
    app.until("uploaded", |app| {
        if app.sees("Upload here") {
            app.click("Upload here");
        }
        read(pair.there("a.txt")) == "dropped"
    });
}
