//! Files: this computer on the left, the server on the right.

mod drag;
#[cfg(target_os = "macos")]
mod drag_out;
mod edits;
mod jobs;
mod pane;
mod questions;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    AnyElement, App, ClickEvent, Context, Div, Entity, EntityId, EventEmitter, FocusHandle,
    Focusable, KeyDownEvent, SharedString, Window, div, prelude::*, px,
};
use tokio::sync::mpsc;

use crate::app::Services;
use crate::connection::{Link, LostWords, lost_message};
use crate::core::sftp::{self, Choice, Command, Event, Kind, Side};
use crate::core::ssh::{self, Plan, runtime};
use crate::login::{Login, LoginEvent, SavePassword};
use crate::module::{Fact, Loss, PageView, Room, ServerState, ServerView};
use crate::tasks;
use crate::ui::widgets::GAP;

use self::edits::Edit;
use self::jobs::Job;
use self::pane::Pane;
use self::questions::{Conflict, Dialog};

pub struct FilesView {
    focus: FocusHandle,
    /// Of a question over the files.
    dialog_focus: FocusHandle,
    /// Of the server.
    name: SharedString,
    services: Arc<Services>,
    login: Entity<Login>,
    commands: mpsc::UnboundedSender<Command>,
    link: Link,
    local: Pane,
    remote: Pane,
    active: Side,
    dialog: Option<Dialog>,
    /// Counts dialogs, to tell apart answers for an earlier one.
    dialogs: u64,
    /// The dialog's work was sent and is not finished.
    working: bool,
    conflicts: VecDeque<Conflict>,
    /// The answer counts for all other files as well.
    for_all: bool,
    jobs: Vec<Job>,
    next_job: u64,
    edits: Vec<Edit>,
    /// Checks the copies for changes.
    watching: Option<gpui::Task<()>>,
    /// Dropped on a terminal: waits for the user to choose a folder.
    waiting: Vec<PathBuf>,
    /// Downloads that another program waits for.
    #[cfg(target_os = "macos")]
    promises: Vec<(u64, drag_out::Done)>,
    error: Option<SharedString>,
    /// Concerns no dialog.
    problem: Option<SharedString>,
    /// Where something dragged would go: into the folder shown on that side, or the one in a row.
    landing: Option<(Side, Option<usize>)>,
    /// All bars are shown.
    unfolded: bool,
    /// Width of the page.
    room: f32,
    /// The window's buttons lie over the first header.
    lead: bool,
}

pub enum FilesEvent {
    Save(SavePassword),
    /// The user does not want to connect any more.
    Close,
}

impl EventEmitter<FilesEvent> for FilesView {}

impl Focusable for FilesView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.dialog {
            _ if self.login.read(cx).has_question()
                || self.login.read(cx).has_failed() && !self.remote.loaded =>
            {
                self.login.focus_handle(cx)
            }
            // It hides the dialog.
            _ if !self.conflicts.is_empty() => self.dialog_focus.clone(),
            Some(Dialog::Delete(..)) => self.dialog_focus.clone(),
            Some(Dialog::NewFolder(_, field) | Dialog::Rename(_, _, field)) => {
                field.focus_handle(cx)
            }
            _ => self.focus.clone(),
        }
    }
}

impl FilesView {
    pub fn new(
        name: String,
        plan: Plan,
        services: Arc<Services>,
        upload: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let login = cx.new(|cx| Login::new(name.clone(), plan.clone(), cx));
        cx.observe(&login, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&login, |this, _, event, cx| match event {
            LoginEvent::Retry => this.connect(cx),
            // The attempt has ended already; what is shown stays.
            LoginEvent::Cancel if this.remote.loaded => {}
            LoginEvent::Cancel => cx.emit(FilesEvent::Close),
        })
        .detach();
        let sftp::Sftp { commands, events } = sftp::start(plan, services.clone());
        tasks::for_each(events, window, cx, Self::handle).detach();
        let mut this = Self {
            focus: cx.focus_handle(),
            dialog_focus: cx.focus_handle(),
            commands,
            name: name.into(),
            services: services.clone(),
            login,
            link: Link::Connecting,
            local: Pane::new(),
            remote: Pane::new(),
            active: Side::Local,
            dialog: None,
            dialogs: 0,
            working: false,
            conflicts: VecDeque::new(),
            for_all: false,
            jobs: vec![],
            next_job: 0,
            edits: vec![],
            watching: None,
            waiting: upload,
            #[cfg(target_os = "macos")]
            promises: vec![],
            error: None,
            problem: None,
            landing: None,
            unfolded: false,
            room: 1000.,
            lead: false,
        };
        let opened = services.opened.clone();
        runtime().spawn_blocking(move || edits::clean_up(&opened));
        this.go(Side::Local, services.home.clone(), cx);
        this
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        self.link = Link::Connecting;
        self.login.update(cx, |login, cx| login.start(cx));
        let _ = self.commands.send(Command::Connect);
        cx.notify();
    }

    fn pane(&self, side: Side) -> &Pane {
        match side {
            Side::Local => &self.local,
            Side::Remote => &self.remote,
        }
    }

    fn pane_mut(&mut self, side: Side) -> &mut Pane {
        match side {
            Side::Local => &mut self.local,
            Side::Remote => &mut self.remote,
        }
    }

    fn handle(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            Event::Login(event) => {
                let was_here = self.contains_focus(window, cx);
                let save = self.login.update(cx, |login, cx| login.handle(event, window, cx));
                if let Some(save) = save {
                    cx.emit(FilesEvent::Save(save));
                }
                if was_here && self.login.read(cx).has_question() {
                    self.focus_handle(cx).focus(window, cx);
                }
            }
            Event::Connected { home } => {
                self.link = Link::Connected;
                self.end_login(window, cx);
                let path = self.remote.path.clone();
                let path = if path.as_os_str().is_empty() { home } else { path };
                self.go(Side::Remote, path, cx);
            }
            Event::Disconnected { reason, retrying } => {
                self.link = Link::lost(&reason, retrying);
                self.end_login(window, cx);
            }
            Event::Progress { job, progress } => self.show_progress(job, progress),
            Event::Conflict { job, target, existing, incoming, reply } => {
                let was_here = self.contains_focus(window, cx);
                self.for_all &= !self.conflicts.is_empty();
                self.conflicts.push_back(Conflict { job, target, existing, incoming, reply });
                if was_here {
                    self.focus_handle(cx).focus(window, cx);
                }
            }
            Event::Finished { job, summary } => {
                let before = self.conflicts.len();
                self.conflicts.retain(|c| c.job != job);
                if self.conflicts.len() != before {
                    self.after_conflict(window, cx);
                }
                self.edit_finished(job, &summary, cx);
                #[cfg(target_os = "macos")]
                self.keep_promise(job, &summary);
                self.job_finished(job, summary, cx);
            }
        }
    }

    /// After connecting, or after that failed.
    fn end_login(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let was_here = self.contains_focus(window, cx);
        let (link, loaded) = (&self.link, self.remote.loaded);
        self.login.update(cx, |login, cx| login.ended(link, loaded, cx));
        if was_here {
            self.focus_handle(cx).focus(window, cx);
        }
    }

    /// Whether the steps or a question take the place of the server's files.
    fn shows_login(&self, cx: &App) -> bool {
        let login = self.login.read(cx);
        login.shows_question() || !self.remote.loaded && login.is_visible()
    }

    fn contains_focus(&self, window: &Window, cx: &Context<Self>) -> bool {
        self.focus_handle(cx).is_focused(window) || self.focus.contains_focused(window, cx)
    }

    /// Enters a folder, or opens a file in the program the user has for it.
    fn open(&mut self, side: Side, index: usize, cx: &mut Context<Self>) {
        let pane = self.pane(side);
        let Some(entry) = pane.entries.get(index) else { return };
        let path = pane.path.join(&entry.name);
        match entry.meta.kind {
            Kind::Dir | Kind::LinkToDir => self.go(side, path, cx),
            Kind::File | Kind::LinkToFile if side == Side::Local => {
                self.launch(move || edits::open(&path), cx)
            }
            Kind::File | Kind::LinkToFile => self.edit(path, cx),
            Kind::Link | Kind::Other => {}
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &event.keystroke;
        let m = &ks.modifiers;
        let side = self.active;
        let in_list = self.focus.is_focused(window);
        let command = m.secondary(cx);
        match ks.key.as_str() {
            _ if self.login.read(cx).has_question() => return,
            // In the order in which `render_question` shows them.
            "escape" if !self.conflicts.is_empty() => {
                self.resolve(Choice::Cancel, false, window, cx)
            }
            _ if !self.conflicts.is_empty() => return,
            "escape" if self.dialog.is_some() => self.close_dialog(window, cx),
            _ if self.dialog.is_some() => return,
            "escape" => self.focus.focus(window, cx),
            _ if !in_list || m.alt => return,
            "tab" if !m.control => self.active = other(side),
            // What is shown of the server may be outdated.
            "backspace" | "delete" | "f2" | "f5" | "r" | "enter" if !self.is_usable(side) => {}
            "backspace" if command => self.ask_delete(side, window, cx),
            "delete" => self.ask_delete(side, window, cx),
            "backspace" => self.go_up(side, cx),
            "f2" => self.ask_rename(side, window, cx),
            "f5" => self.transfer(side, cx),
            "a" if command && !m.shift => self.pane_mut(side).select_all(),
            "r" if command && !m.shift => self.refresh(side, cx),
            _ if command || m.control => return,
            "enter" => {
                if let Some(index) = self.pane(side).at_cursor() {
                    self.open(side, index, cx)
                }
            }
            key @ ("up" | "down" | "home" | "end" | "pageup" | "pagedown") => {
                self.pane_mut(side).step(key, m.shift)
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn is_usable(&self, side: Side) -> bool {
        side == Side::Local || self.link.is_connected()
    }

    /// What is wrong with a connection that has worked before.
    fn lost(&self, cx: &Context<Self>) -> Option<Div> {
        let Link::Lost { reason, .. } = &self.link else { return None };
        let more = format!("{reason}. Transfers in progress have to be started again.");
        let words = LostWords {
            lost: "Connection lost. Trying again ...".into(),
            meanwhile: more.into(),
            given_up: "Not connected".into(),
        };
        let again = cx.listener(|this, _: &ClickEvent, _, cx| this.connect_again(cx));
        lost_message("again", &self.link, words, again)
    }

    fn connect_again(&mut self, cx: &mut Context<Self>) {
        if self.link.has_given_up() {
            self.connect(cx);
        } else {
            let _ = self.commands.send(Command::Connect);
        }
    }
}

impl Render for FilesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !cx.has_active_drag() {
            self.landing = None;
        }
        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .gap(px(GAP))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .map(|d| {
                #[cfg(target_os = "macos")]
                let d = d.on_drag_move(cx.listener(Self::drag_covered));
                d
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .gap(px(GAP))
                    .child(self.render_pane(Side::Local, window, cx))
                    .child(self.render_pane(Side::Remote, window, cx)),
            )
            .children(self.bars(cx))
            .children(self.render_question(cx))
    }
}

fn other(side: Side) -> Side {
    match side {
        Side::Local => Side::Remote,
        Side::Remote => Side::Local,
    }
}

impl PageView for Entity<FilesView> {
    fn focus(&self, cx: &App) -> FocusHandle {
        self.focus_handle(cx)
    }

    fn draw(&self, room: Room, cx: &mut App) -> AnyElement {
        self.update(cx, |view, _| (view.room, view.lead) = (room.size.width.into(), room.lead));
        self.clone().into_any_element()
    }
}

impl ServerView for Entity<FilesView> {
    fn id(&self) -> EntityId {
        self.entity_id()
    }

    fn state(&self, cx: &App) -> ServerState {
        let view = self.read(cx);
        let folder = ssh::sanitize(&view.remote.path.to_string_lossy());
        ServerState {
            status: view.link.status(),
            needs_you: view.login.read(cx).has_question() || !view.conflicts.is_empty(),
            fact: Fact::Path(folder.into()),
        }
    }

    fn loss(&self, cx: &App) -> Option<Loss> {
        let view = self.read(cx);
        if view.has_unsaved() { Some(Loss::Edits) } else { view.is_working().then_some(Loss::Work) }
    }
}
