//! Main window: the list of servers, and beside it what is open or one of the pages.

mod act;
mod draw;
mod modules;
mod search;
mod sessions;
mod sidebar;
#[cfg(test)]
#[path = "../ui_tests/mod.rs"]
mod ui_tests;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    App, Context, Entity, FocusHandle, Focusable, MouseDownEvent, ScrollHandle, SharedString,
    WeakEntity, Window, prelude::*,
};

use crate::app::Services;
use crate::core::hosts::{Data, Host};
use crate::core::ssh::{Plan, runtime};
use crate::core::tailscale::Leftover;
use crate::login::SavePassword;
use crate::module::{Loss, ServerPage, ServerView, Tool, ToolView};
use crate::pages::ports::{Ports, PortsEvent};
use crate::pages::server_form::ServerForm;
use crate::pages::start::{Start, StartEvent};
use crate::servers;
use crate::terminal::TerminalView;
use crate::terminal::panes::Panes;
use crate::ui::words;
use crate::workspace::search::Search;
use crate::workspace::sidebar::{Session, Sidebar};

/// What is shown while no session is.
enum Page {
    Start,
    Edit(Entity<ServerForm>),
    Tool(Tool, Rc<dyn ToolView>),
}

/// Something that stays open under its server in the list.
enum Content {
    /// Of any servers, as they are placed side by side.
    Terminals(Entity<Panes>),
    Page(OpenPage),
}

impl Content {
    /// What closing it now would lose.
    fn loss(&self, cx: &App) -> Option<Loss> {
        match self {
            Self::Terminals(_) => None,
            Self::Page(open) => open.view.loss(cx),
        }
    }
}

struct OpenPage {
    page: ServerPage,
    /// Of the server, see [`servers::key`].
    key: String,
    name: SharedString,
    plan: Plan,
    view: Rc<dyn ServerView>,
}

/// A server on which something is open.
struct OpenServer {
    key: String,
    name: SharedString,
    plan: Plan,
}

#[derive(Clone, PartialEq)]
struct Place {
    content: usize,
    terminal: Option<Entity<TerminalView>>,
}

/// The session that was left. Does not keep a terminal that is closed meanwhile.
struct Origin {
    content: usize,
    terminal: Option<WeakEntity<TerminalView>>,
}

/// Waits for the user, as something would be lost.
#[derive(Clone)]
enum Closing {
    Page(Rc<dyn ServerView>),
    /// Those in the way of the exit node that this terminal needs.
    Rivals(Entity<TerminalView>),
    Window,
}

pub struct Workspace {
    /// Receives keys when nothing more specific is focused.
    focus: FocusHandle,
    dialog_focus: FocusHandle,
    services: Arc<Services>,
    /// As in the store when it was last read.
    data: Data,
    /// Those that are not deleted, in the order of the list.
    hosts: Vec<Host>,
    ports: Entity<Ports>,
    open: Vec<Content>,
    /// `None` shows the page.
    active: Option<usize>,
    page: Page,
    start: Entity<Start>,
    list: Entity<Sidebar>,
    /// Those that are kept, see [`Tool::is_kept`].
    tools: HashMap<Tool, Rc<dyn ToolView>>,
    /// Servers being edited, as they were before. Kept while something else is looked at.
    forms: Vec<(Host, Entity<ServerForm>)>,
    /// The session that was left for a page.
    came_from: Option<Origin>,
    search: Option<Entity<Search>>,
    /// With what would be lost.
    closing: Option<(Closing, Loss)>,
    /// Exit node left on by a crash.
    leftover: Option<Leftover>,
    error: Option<SharedString>,
    list_focus: FocusHandle,
    list_scroll: ScrollHandle,
    /// Another session is shown, whose row has to come into sight.
    follow: Cell<bool>,
    /// Of the rows of servers. Also used while drawing.
    rows: RefCell<HashMap<String, FocusHandle>>,
    /// The user has hidden the list for now.
    list_hidden: bool,
    /// The list is shown over the contents.
    peek: bool,
    /// The pointer brought it, so it goes when the pointer leaves.
    peek_by_pointer: bool,
}

/// On macOS the window has no title bar, so what lies in its place moves it.
pub fn move_window(event: &MouseDownEvent, window: &mut Window, _: &mut App) {
    if cfg!(target_os = "macos") {
        if event.click_count == 2 {
            window.titlebar_double_click()
        } else {
            window.start_window_move()
        }
    }
}

impl Workspace {
    pub fn new(services: Arc<Services>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let start = cx.new(|cx| Start::new(services.clone(), cx));
        cx.subscribe_in(&start, window, |this, _, event, window, cx| match event {
            StartEvent::Do(what) => this.perform(what, false, window, cx),
            StartEvent::Imported => this.reload(cx),
        })
        .detach();
        let ports = cx.new(|_| Ports::new(services.clone()));
        cx.observe(&ports, |_, _, cx| cx.notify()).detach();
        cx.subscribe_in(&ports, window, |this, _, event, window, cx| match event {
            PortsEvent::Save(save) => this.save_password(save, cx),
            PortsEvent::Changed => this.reload(cx),
            PortsEvent::Cancelled(key) => match this.find_page(ServerPage::Ports, key) {
                Some(content) => this.close(&Place { content, terminal: None }, window, cx),
                None => this.ports.update(cx, |ports, cx| ports.close(key, cx)),
            },
        })
        .detach();
        // What had the keys is gone from the screen.
        cx.on_focus_lost(window, |this, window, cx| this.refocus(window, cx)).detach();
        // Another window may have changed the list.
        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.reload(cx);
            }
        })
        .detach();
        let this = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            this.update(cx, |this, cx| this.may_quit(window, cx)).unwrap_or(true)
        });
        let mut this = Self {
            focus: cx.focus_handle(),
            dialog_focus: cx.focus_handle(),
            services,
            data: Data::default(),
            hosts: vec![],
            ports,
            open: vec![],
            active: None,
            page: Page::Start,
            start,
            list: Sidebar::new(cx),
            tools: HashMap::new(),
            forms: vec![],
            came_from: None,
            search: None,
            closing: None,
            leftover: None,
            error: None,
            list_focus: cx.focus_handle(),
            list_scroll: ScrollHandle::new(),
            follow: Cell::new(false),
            rows: RefCell::default(),
            list_hidden: false,
            peek: false,
            peek_by_pointer: false,
        };
        this.reload(cx);
        this.find_leftover(cx);
        this.go(Page::Start, window, cx);
        this
    }

    fn fail(&mut self, error: &anyhow::Error, cx: &mut Context<Self>) {
        self.error = Some(words::error(error));
        cx.notify();
    }

    /// Reads the list of servers again.
    fn reload(&mut self, cx: &mut Context<Self>) {
        match self.services.store.load() {
            Ok(data) => {
                let hosts = data.visible_hosts();
                self.data = data;
                if self.hosts != hosts {
                    self.hosts = hosts;
                    let hosts = self.hosts.clone();
                    self.start.update(cx, |start, cx| {
                        start.hosts = hosts;
                        cx.notify();
                    });
                    cx.notify();
                }
            }
            Err(e) => self.fail(&e, cx),
        }
    }

    /// Runs work in the background and shows its error, if any.
    fn report(
        &self,
        cx: &mut Context<Self>,
        work: impl Future<Output = anyhow::Result<()>> + Send + 'static,
    ) {
        let work = runtime().spawn(work);
        cx.spawn(async move |this, cx| {
            let Ok(result) = work.await else { return };
            let _ = this.update(cx, |this, cx| {
                if let Err(e) = result {
                    this.fail(&e, cx);
                }
                this.reload(cx);
            });
        })
        .detach();
    }

    fn save_password(&mut self, save: &SavePassword, cx: &mut Context<Self>) {
        let SavePassword { host_id, password } = save.clone();
        let vault = self.services.vault.clone();
        self.report(cx, async move {
            // The keychain may ask the user something.
            tokio::task::spawn_blocking(move || vault.set_password(&host_id, &password)).await?
        });
    }

    fn find_leftover(&self, cx: &mut Context<Self>) {
        let nodes = self.services.exit_nodes.clone();
        let work = runtime().spawn(async move { nodes.leftover().await });
        cx.spawn(async move |this, cx| {
            let leftover = work.await.ok().flatten();
            let _ = this.update(cx, |this, cx| {
                this.leftover = leftover;
                cx.notify();
            });
        })
        .detach();
    }

    fn settle_leftover(&mut self, restore: bool, cx: &mut Context<Self>) {
        let Some(leftover) = self.leftover.take() else { return };
        self.report(cx, async move {
            if restore { leftover.restore().await } else { leftover.dismiss().await }
        });
        cx.notify();
    }
}

/// Going to places.
impl Workspace {
    fn go(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        self.set_page(page, cx);
        self.activate(None, window, cx);
    }

    fn set_page(&mut self, page: Page, cx: &mut Context<Self>) {
        if let Page::Tool(_, view) = std::mem::replace(&mut self.page, page) {
            view.left(cx);
        }
    }

    fn activate(&mut self, content: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if content.is_none()
            && let Some(content) = self.active
        {
            let terminal = self.panes().map(|panes| panes.read(cx).current().downgrade());
            self.came_from = Some(Origin { content, terminal });
        }
        self.active = content.filter(|&i| i < self.open.len());
        self.peek = false;
        self.search = None;
        self.follow.set(self.active.is_some());
        if self.active.is_some() {
            self.set_page(Page::Start, cx);
        }
        let title = match self.active.map(|i| &self.open[i]) {
            Some(Content::Page(open)) => {
                Some(format!("{} {}", open.name, open.page.name().to_lowercase()))
            }
            // The panes set their own.
            Some(Content::Terminals(_)) => None,
            None => Some("Milliways".into()),
        };
        if let Some(title) = title {
            window.set_window_title(&title);
        }
        self.refocus(window, cx);
        cx.notify();
    }

    fn refocus(&self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = match (&self.search, self.active.map(|i| &self.open[i])) {
            _ if self.closing.is_some() => self.dialog_focus.clone(),
            (Some(search), _) => search.focus_handle(cx),
            (_, Some(Content::Terminals(panes))) => panes.focus_handle(cx),
            (_, Some(Content::Page(open))) => open.view.focus(cx),
            (_, None) => match &self.page {
                Page::Start => self.start.focus_handle(cx),
                Page::Edit(form) => form.focus_handle(cx),
                Page::Tool(_, view) => view.focus(cx),
            },
        };
        focus.focus(window, cx);
    }

    fn is_shown(&self, place: &Place, cx: &App) -> bool {
        if self.active != Some(place.content) {
            return false;
        }
        match (&self.open[place.content], &place.terminal) {
            (Content::Terminals(panes), Some(terminal)) => panes.read(cx).current() == terminal,
            _ => true,
        }
    }

    fn go_to(&mut self, place: &Place, window: &mut Window, cx: &mut Context<Self>) {
        self.activate(Some(place.content), window, cx);
        if let (Some(Content::Terminals(panes)), Some(terminal)) =
            (self.open.get(place.content), &place.terminal)
            && panes.read(cx).contains(terminal)
        {
            panes.clone().update(cx, |panes, cx| panes.focus(terminal.clone(), window, cx));
        }
    }

    /// All that is open, in the order of the list.
    fn places(&self, cx: &App) -> Vec<Place> {
        let entries = self.groups(cx).into_iter().flat_map(|group| group.entries);
        entries.flat_map(|entry| entry.sessions).map(|Session { place, .. }| place).collect()
    }

    fn open_servers(&self, cx: &App) -> Vec<OpenServer> {
        let mut all = Vec::new();
        for content in &self.open {
            match content {
                Content::Terminals(panes) => {
                    let terminals = panes.read(cx).terminals();
                    all.extend(terminals.iter().map(|terminal| server_of(terminal, cx)));
                }
                Content::Page(open) => all.push(open.server()),
            }
        }
        all
    }

    fn panes(&self) -> Option<&Entity<Panes>> {
        match self.open.get(self.active?)? {
            Content::Terminals(panes) => Some(panes),
            _ => None,
        }
    }

    /// The server that is shown.
    fn current(&self, cx: &App) -> Option<OpenServer> {
        Some(match self.open.get(self.active?)? {
            Content::Terminals(panes) => server_of(panes.read(cx).current(), cx),
            Content::Page(open) => open.server(),
        })
    }

    fn find_page(&self, page: ServerPage, key: &str) -> Option<usize> {
        let is_it = |c: &Content| matches!(c, Content::Page(o) if o.page == page && o.key == key);
        self.open.iter().position(is_it)
    }

    /// Back to what is open, or to the start.
    fn leave_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_page(Page::Start, cx);
        match self.came_from.take() {
            Some(Origin { content, terminal }) => {
                let terminal = terminal.and_then(|terminal| terminal.upgrade());
                self.go_to(&Place { content, terminal }, window, cx)
            }
            None => self.activate(self.open.len().checked_sub(1), window, cx),
        }
    }
}

impl OpenPage {
    fn server(&self) -> OpenServer {
        let Self { key, name, plan, .. } = self;
        OpenServer { key: key.clone(), name: name.clone(), plan: plan.clone() }
    }
}

fn server_of(terminal: &Entity<TerminalView>, cx: &App) -> OpenServer {
    let view = terminal.read(cx);
    let plan = view.plan().clone();
    OpenServer { key: servers::key(&plan), name: view.name(), plan }
}
