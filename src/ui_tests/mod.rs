//! Tests of the window: what the user presses, and what comes of it. The window is never shown, and
//! everything outside of it is invented: SSH servers in this process, a program instead of
//! `tailscale`, a keychain and a clipboard in memory, files in a folder of the test.
//!
//! A test makes a [`Home`], opens it as an [`App`], and uses that like a person would. Work on the
//! network takes real time, so wait for what should happen with [`App::until`], never for a while.

mod cloud;
mod exit_nodes;
mod files;
mod form;
mod list;
mod login;
mod pages;
mod ports;
mod sessions;
mod terminal;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};

use gpui::{
    Entity, EntityInputHandler as _, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, Pixels,
    Point, TestAppContext, VisualTestContext, point, px, size,
};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

use super::{Content, OpenPage, Page, Workspace};
use crate::actions::{Action, Do};
use crate::app::Services;
use crate::connection::Status;
use crate::core::gcloud::Gcloud;
use crate::core::hosts::{Data, Host, HostStore};
use crate::core::secrets::Vault;
use crate::core::ssh::tests::{Server, TempDir, serve, server};
use crate::core::ssh::{Target, runtime};
use crate::core::tailscale::{Cli, ExitNodes};
use crate::module::{ServerPage, Tool};
use crate::settings;
use crate::terminal::TerminalView;

/// The only password that [`Server`] accepts.
const PASSWORD: &str = "secret";

/// What belongs to the user: saved servers, passwords and settings.
struct Home {
    services: Arc<Services>,
    folder: TempDir,
}

impl Home {
    /// Keys of servers are accepted without asking.
    fn new() -> Self {
        Self::with(Setup::default())
    }

    fn with(setup: Setup) -> Self {
        static CLEANED: Once = Once::new();
        CLEANED.call_once(clean_up);
        let folder = TempDir::new("window");
        let config = format!(
            "Host *\nUser me\nIdentityAgent none\nIdentityFile {}\nUserKnownHostsFile {}\n{}",
            folder.file("id").display(),
            folder.file("known_hosts").display(),
            if setup.asks_about_keys { "" } else { "StrictHostKeyChecking no\n" },
        );
        std::fs::write(folder.file("ssh_config"), config).unwrap();
        let store = HostStore::new(folder.file("hosts.json"));
        let keychain = keyring_core::mock::Store::new().unwrap();
        let has_keychain = !setup.without_keychain;
        let open = move || match has_keychain {
            true => Ok(keychain.clone() as Arc<keyring_core::CredentialStore>),
            false => Err(keyring_core::Error::NoStorageAccess("it is locked".into())),
        };
        let tailscale = setup.tailscale.unwrap_or_else(|| Cli(folder.file("tailscale")));
        let services = Services {
            vault: Vault::with_store(store.clone(), open),
            exit_nodes: ExitNodes::new(tailscale.clone(), store.dir()),
            tailscale,
            store,
            gcloud: Gcloud::new(folder.file("gcloud"), folder.file(""), None),
            ssh_config: Some(folder.file("ssh_config")),
            home: folder.file("home"),
            opened: folder.file("opened"),
        };
        Self { services: Arc::new(services), folder }
    }

    fn data(&self) -> Data {
        self.services.store.load().unwrap()
    }

    fn password(&self, id: &str) -> Option<String> {
        self.services.vault.password(id).unwrap().map(|password| password.to_string())
    }

    /// Saves a server, reached at this port of this computer.
    fn save(&self, name: &str, port: u16) -> Host {
        self.save_with(name, port, |_| {})
    }

    fn save_with(&self, name: &str, port: u16, change: impl FnOnce(&mut Host)) -> Host {
        let mut host = Host {
            name: name.into(),
            addresses: vec!["127.0.0.1".into()],
            port: Some(port),
            ..Host::default()
        };
        change(&mut host);
        self.services.store.save_host(host).unwrap()
    }

    /// Saves a running server along with its password, so that connecting asks nothing.
    fn server(&self, name: &str) -> Host {
        self.server_with(name, |_| {})
    }

    fn server_with(&self, name: &str, change: impl FnOnce(&mut Host)) -> Host {
        let host = self.save_with(name, start(server(false)), change);
        self.services.vault.set_password(&host.id, PASSWORD).unwrap();
        host
    }

    fn open<'a>(&self, cx: &'a mut TestAppContext) -> App<'a> {
        // The network wakes the window from other threads.
        cx.executor().allow_parking();
        cx.update(|cx| settings::init(self.services.store.dir(), cx));
        let services = self.services.clone();
        let (workspace, cx) = cx.add_window_view(|window, cx| Workspace::new(services, window, cx));
        let mut app = App { workspace, cx };
        app.resize(1240., 800.);
        app
    }
}

/// A connection that a test did not wait for may write to its folder after that was removed. What
/// earlier runs left this way goes now.
fn clean_up() {
    for entry in std::fs::read_dir(std::env::temp_dir()).into_iter().flatten().flatten() {
        let is_ours = entry.file_name().to_string_lossy().starts_with("milliways-window-");
        let modified = entry.metadata().and_then(|meta| meta.modified());
        let age = modified.ok().and_then(|time| time.elapsed().ok());
        if is_ours && age.is_some_and(|age| age > Duration::from_secs(600)) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

#[derive(Default)]
struct Setup {
    asks_about_keys: bool,
    without_keychain: bool,
    tailscale: Option<Cli>,
}

/// Runs an SSH server and returns its port.
fn start(server: Server) -> u16 {
    runtime().block_on(serve(server))
}

/// For comparing with what is open.
fn vec_of<const N: usize>(names: [&str; N]) -> Vec<String> {
    names.map(String::from).into()
}

struct App<'a> {
    workspace: Entity<Workspace>,
    cx: &'a mut VisualTestContext,
}

/// What the user does.
impl App<'_> {
    /// Names of keys, with a space between presses.
    fn press(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
    }

    /// The app's own keys: with Cmd on macOS, and Ctrl+Shift elsewhere.
    fn command(&mut self, key: &str) {
        let held = if cfg!(target_os = "macos") { "cmd" } else { "ctrl-shift" };
        self.press(&format!("{held}-{key}"));
    }

    fn write(&mut self, text: &str) {
        self.cx.simulate_input(text);
    }

    /// Clicks a button by its words, or something else by its id.
    #[track_caller]
    fn click(&mut self, what: &str) {
        let at = self.middle_of(what);
        self.cx.simulate_click(at, Modifiers::none());
    }

    fn hover(&mut self, what: &str) {
        let at = self.middle_of(what);
        self.cx.simulate_mouse_move(at, None, Modifiers::none());
    }

    fn click_middle(&mut self, what: &str) {
        let at = self.middle_of(what);
        self.cx.simulate_mouse_down(at, MouseButton::Middle, Modifiers::none());
        self.cx.simulate_mouse_up(at, MouseButton::Middle, Modifiers::none());
    }

    fn double_click(&mut self, at: Point<Pixels>) {
        let (button, modifiers) = (MouseButton::Left, Modifiers::none());
        for click_count in [1, 2] {
            let first_mouse = false;
            let position = at;
            let down = MouseDownEvent { button, position, modifiers, click_count, first_mouse };
            self.cx.simulate_event(down);
            self.cx.simulate_event(MouseUpEvent { button, position, modifiers, click_count });
        }
    }

    fn drag(&mut self, from: Point<Pixels>, to: Point<Pixels>) {
        let (left, none) = (MouseButton::Left, Modifiers::none());
        self.cx.simulate_mouse_down(from, left, none);
        // It starts after a few pixels, and what lies under it notices with the next move.
        for at in [from + (to - from) * 0.5, to, to] {
            self.cx.simulate_mouse_move(at, left, none);
        }
        self.cx.simulate_mouse_up(to, left, none);
    }

    fn resize(&mut self, width: f32, height: f32) {
        self.cx.simulate_resize(size(px(width), px(height)));
        self.cx.run_until_parked();
    }

    fn act(&mut self, action: Action) {
        self.with(|workspace, window, cx| workspace.act(&action, window, cx));
    }

    fn open_terminal(&mut self, host: &Host) {
        self.perform(Do::Terminal(host.id.clone()));
    }

    /// Opens a terminal and waits until it is connected.
    #[track_caller]
    fn connect(&mut self, host: &Host) -> Entity<TerminalView> {
        self.open_terminal(host);
        self.connected()
    }

    /// The same for a server that is not saved. It asks for the password.
    #[track_caller]
    fn connect_to(&mut self, port: u16) -> Entity<TerminalView> {
        self.perform(Do::Connect(Target::parse(&format!("127.0.0.1:{port}")).unwrap()));
        self.until("asks for the password", |app| app.sees("Log in"));
        self.write(PASSWORD);
        self.press("enter");
        self.connected()
    }

    fn perform(&mut self, what: Do) {
        self.with(|workspace, window, cx| workspace.perform(&what, false, window, cx));
    }

    fn with<T>(
        &mut self,
        act: impl FnOnce(&mut Workspace, &mut gpui::Window, &mut gpui::Context<Workspace>) -> T,
    ) -> T {
        let workspace = self.workspace.clone();
        let result =
            self.cx.update(|window, cx| workspace.update(cx, |this, cx| act(this, window, cx)));
        self.cx.run_until_parked();
        result
    }
}

/// What the user sees.
impl App<'_> {
    /// Whether a button with these words, or something with this id, is on the screen.
    fn sees(&mut self, what: &str) -> bool {
        self.bounds_of(what).is_some()
    }

    fn bounds_of(&mut self, what: &str) -> Option<gpui::Bounds<Pixels>> {
        // GPUI takes only constants. There are few, and the tests end soon.
        self.cx.debug_bounds(what.to_string().leak())
    }

    #[track_caller]
    fn middle_of(&mut self, what: &str) -> Point<Pixels> {
        self.bounds_of(what).unwrap_or_else(|| panic!("{what:?} is not on the screen")).center()
    }

    /// Whether the current terminal has a question.
    fn asks(&self) -> bool {
        let terminal = self.terminal();
        terminal.read_with(self.cx, |terminal, cx| terminal.needs_you(cx))
    }

    /// Waits for the network and other programs. `what` completes "it never ...".
    #[track_caller]
    fn until(&mut self, what: &str, mut done: impl FnMut(&mut Self) -> bool) {
        const STEP: Duration = Duration::from_millis(5);
        let started = Instant::now();
        loop {
            self.cx.run_until_parked();
            if done(self) {
                return;
            }
            assert!(started.elapsed() < Duration::from_secs(20), "it never {what}");
            std::thread::sleep(STEP);
            // GPUI's timers go by a clock of their own.
            self.cx.executor().advance_clock(STEP);
        }
    }

    fn read<T>(&self, read: impl FnOnce(&Workspace, &gpui::App) -> T) -> T {
        self.workspace.read_with(self.cx, read)
    }

    /// The terminal that is shown, or the current one of a split.
    #[track_caller]
    fn terminal(&self) -> Entity<TerminalView> {
        self.read(|w, cx| w.panes().map(|panes| panes.read(cx).current().clone()))
            .expect("no terminal is shown")
    }

    fn status(&self, terminal: &Entity<TerminalView>) -> Status {
        terminal.read_with(self.cx, |terminal, _| terminal.status())
    }

    /// Waits for the terminal that is shown.
    #[track_caller]
    fn connected(&mut self) -> Entity<TerminalView> {
        let terminal = self.terminal();
        self.until("connected", |app| app.status(&terminal) == Status::Connected);
        terminal
    }

    /// Of the page about a server that is shown.
    #[track_caller]
    fn page_status(&self) -> Status {
        self.read(|w, cx| match w.active.map(|i| &w.open[i]) {
            Some(Content::Page(open)) => open.view.state(cx).status,
            _ => panic!("no page of a server is shown"),
        })
    }

    fn text(&self, terminal: &Entity<TerminalView>) -> String {
        terminal.read_with(self.cx, |terminal, _| terminal.screen_text())
    }

    /// Name of what is shown: a page, or the server of the current terminal.
    fn shown(&self) -> String {
        self.read(|w, cx| match w.active.map(|i| &w.open[i]) {
            Some(Content::Terminals(panes)) => panes.read(cx).current().read(cx).name().to_string(),
            Some(Content::Page(OpenPage { page, name, .. })) => format!("{name} {}", page.name()),
            None => match &w.page {
                Page::Start => "Start".into(),
                Page::Edit(_) => "Form".into(),
                Page::Tool(tool, _) => tool.name().into(),
            },
        })
    }

    /// Everything that is open. Terminals side by side are joined by `|`.
    fn open(&self) -> Vec<String> {
        self.read(|w, cx| {
            let name = |content: &Content| match content {
                Content::Page(OpenPage { page, name, .. }) => format!("{name} {}", page.name()),
                Content::Terminals(panes) => {
                    let terminals = panes.read(cx).terminals();
                    let names: Vec<_> =
                        terminals.iter().map(|t| t.read(cx).name().to_string()).collect();
                    names.join("|")
                }
            };
            w.open.iter().map(name).collect()
        })
    }

    /// Where a character of the current terminal is drawn, counted from the cursor.
    fn cell_before_cursor(&mut self, distance: usize) -> gpui::Bounds<Pixels> {
        let terminal = self.terminal();
        self.cx.update(|window, cx| {
            terminal.update(cx, |terminal, cx| {
                let all = gpui::Bounds::default();
                let mut cell = terminal.bounds_for_range(0..0, all, window, cx).unwrap();
                cell.origin.x -= cell.size.width * distance as f32;
                cell
            })
        })
    }
}

/// The way to a server, which can be cut as when the server restarts.
struct Line {
    port: u16,
    /// Off, whoever connects is turned away.
    works: Arc<AtomicBool>,
    attempts: Arc<AtomicUsize>,
    cut: Arc<Notify>,
}

impl Line {
    fn to(server: u16) -> Self {
        let listener = runtime().block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (works, attempts, cut) =
            (Arc::new(AtomicBool::new(true)), Arc::default(), Arc::default());
        let line = Self {
            port,
            works: Arc::clone(&works),
            attempts: Arc::clone(&attempts),
            cut: Arc::clone(&cut),
        };
        runtime().spawn(async move {
            while let Ok((mut here, _)) = listener.accept().await {
                attempts.fetch_add(1, Ordering::SeqCst);
                if !works.load(Ordering::SeqCst) {
                    continue;
                }
                let cut: Arc<Notify> = Arc::clone(&cut);
                runtime().spawn(async move {
                    let mut there = TcpStream::connect(("127.0.0.1", server)).await.unwrap();
                    tokio::select! {
                        _ = tokio::io::copy_bidirectional(&mut here, &mut there) => {}
                        () = cut.notified() => {}
                    }
                });
            }
        });
        line
    }

    fn cut(&self) {
        self.works.store(false, Ordering::SeqCst);
        self.cut.notify_waiters();
    }

    fn mend(&self) {
        self.works.store(true, Ordering::SeqCst);
    }

    fn attempts(&self) -> usize {
        self.attempts.load(Ordering::SeqCst)
    }
}
