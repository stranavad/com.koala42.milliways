//! Opening, moving and closing what is open on servers.

use std::cmp::{Ordering, Reverse};
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{App, Axis, Context, Entity, EntityId, SharedString, Window, prelude::*};

use crate::connection::Status;
use crate::core::ssh::Plan;
use crate::module::{Loss, ServerPage, ServerView};
use crate::terminal::panes::{Direction, Dragged, Panes, PanesEvent};
use crate::terminal::{TerminalEvent, TerminalView};
use crate::workspace::{Closing, Content, OpenPage, OpenServer, Origin, Page, Place, Workspace};
use crate::{servers, settings};

/// Something that keeps an exit node on.
enum Rival {
    Session(Place),
    /// Ports without a page of their own, by the key of their server.
    Ports(String),
}

impl Workspace {
    fn terminal(
        &mut self,
        name: String,
        plan: Plan,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TerminalView> {
        self.note_use(&plan, cx);
        let services = self.services.clone();
        let terminal = cx.new(|cx| {
            let mut view = TerminalView::new(name, plan, services, window, cx);
            view.connect(window, cx);
            view
        });
        cx.subscribe_in(&terminal, window, |this, terminal, event, window, cx| match event {
            TerminalEvent::Save(save) => this.save_password(save, cx),
            TerminalEvent::Close => this.close_terminal(terminal, window, cx),
            TerminalEvent::FindRivals => {
                let rivals = this.rivals(terminal, cx);
                let mut names: Vec<SharedString> = Vec::new();
                for (_, name) in rivals {
                    if !names.contains(&name) {
                        names.push(name);
                    }
                }
                terminal.update(cx, |terminal, cx| terminal.set_rivals(names, cx));
            }
            TerminalEvent::CloseRivals => {
                let rivals = this.rivals(terminal, cx).into_iter();
                let loss = rivals.filter_map(|(rival, _)| match rival {
                    Rival::Session(place) => this.open.get(place.content)?.loss(cx),
                    Rival::Ports(_) => None,
                });
                match loss.max() {
                    Some(loss) => {
                        this.ask_closing(Closing::Rivals(terminal.clone()), loss, window, cx)
                    }
                    None => this.take_over(terminal, window, cx),
                }
            }
        })
        .detach();
        // Its state shows in the list also while something else is open.
        let mut last = None;
        cx.observe(&terminal, move |_, terminal, cx| {
            let view = terminal.read(cx);
            let state = Some((view.status(), view.needs_you(cx)));
            if std::mem::replace(&mut last, state) != state {
                cx.notify();
            }
        })
        .detach();
        terminal
    }

    /// What keeps another exit node on than the one a terminal needs.
    fn rivals(&self, terminal: &Entity<TerminalView>, cx: &App) -> Vec<(Rival, SharedString)> {
        let wanted = servers::exit_node(terminal.read(cx).plan());
        let is_other = |node: Option<&String>| node.is_some() && node != wanted;
        let mut rivals = Vec::new();
        for (content, open) in self.open.iter().enumerate() {
            match open {
                Content::Terminals(panes) => {
                    for other in panes.read(cx).terminals() {
                        if is_other(other.read(cx).exit_node()) {
                            let name = other.read(cx).name();
                            let place = Place { content, terminal: Some(other) };
                            rivals.push((Rival::Session(place), name));
                        }
                    }
                }
                Content::Page(open) => {
                    let is_on = open.view.state(cx).status != Status::Closed;
                    if is_on && is_other(servers::exit_node(&open.plan)) {
                        let place = Place { content, terminal: None };
                        rivals.push((Rival::Session(place), open.name.clone()));
                    }
                }
            }
        }
        for (key, name, node) in self.ports.read(cx).exit_nodes() {
            if is_other(Some(&node)) && self.find_page(ServerPage::Ports, &key).is_none() {
                rivals.push((Rival::Ports(key), name));
            }
        }
        rivals
    }

    /// Closes what is in the way of a terminal's exit node, and connects it.
    pub(super) fn take_over(
        &mut self,
        terminal: &Entity<TerminalView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (mut sessions, mut ports) = (Vec::new(), Vec::new());
        for (rival, _) in self.rivals(terminal, cx) {
            match rival {
                Rival::Session(place) => sessions.push(place),
                Rival::Ports(key) => ports.push(key),
            }
        }
        // From the last one, as closing moves those after it.
        sessions.sort_by_key(|place| Reverse(place.content));
        for place in sessions {
            self.remove(&place, window, cx);
        }
        for key in ports {
            self.ports.update(cx, |ports, cx| ports.close(&key, cx));
        }
        self.reveal(terminal, window, cx);
        terminal.update(cx, |terminal, cx| terminal.take_over(window, cx));
    }

    pub(super) fn ask_closing(
        &mut self,
        closing: Closing,
        loss: Loss,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.closing = Some((closing, loss));
        self.dialog_focus.focus(window, cx);
        cx.notify();
    }

    fn note_use(&mut self, plan: &Plan, cx: &mut Context<Self>) {
        // Only a convenience, so a failure to save it is not worth a message.
        let _ = settings::change(cx, |settings| settings.used(&servers::key(plan)));
    }

    pub fn open_terminal(
        &mut self,
        name: String,
        plan: Plan,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let terminal = self.terminal(name, plan, window, cx);
        self.add_terminal(terminal, window, cx);
    }

    fn add_terminal(
        &mut self,
        terminal: Entity<TerminalView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let services = self.services.clone();
        let panes = cx.new(|cx| Panes::new(services, terminal, window, cx));
        cx.subscribe_in(&panes, window, Self::panes_event).detach();
        // The selected row in the list follows the current pane.
        cx.observe(&panes, |_, _, cx| cx.notify()).detach();
        self.add(Content::Terminals(panes), window, cx);
    }

    fn add(&mut self, content: Content, window: &mut Window, cx: &mut Context<Self>) {
        self.open.push(content);
        self.activate(Some(self.open.len() - 1), window, cx);
    }

    fn panes_event(
        &mut self,
        panes: &Entity<Panes>,
        event: &PanesEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            PanesEvent::Act(action) => self.act(action, window, cx),
            PanesEvent::Drop(paths) => {
                if let Some(OpenServer { name, plan, .. }) = self.current(cx) {
                    self.upload(name.into(), plan, paths.clone(), window, cx);
                }
            }
            PanesEvent::Open { name, plan, axis } => {
                let terminal = self.terminal(name.clone(), plan.clone(), window, cx);
                panes.update(cx, |panes, cx| panes.split(*axis, terminal, window, cx));
            }
            PanesEvent::Failed(e) => self.fail(e, cx),
            PanesEvent::Close => {
                let current = panes.read(cx).current().clone();
                self.close_terminal(&current, window, cx)
            }
            PanesEvent::Join { dragged, target, side } => {
                self.join(panes, dragged, target, *side, window, cx)
            }
        }
    }

    /// Opens or moves something dragged beside a terminal.
    fn join(
        &mut self,
        panes: &Entity<Panes>,
        dragged: &Dragged,
        target: &Entity<TerminalView>,
        side: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !panes.read(cx).contains(target) {
            return;
        }
        let terminal = match dragged {
            Dragged::Server { name, plan } => {
                self.terminal(name.to_string(), plan.clone(), window, cx)
            }
            Dragged::Terminal { from, terminal } if from == panes => {
                return panes
                    .update(cx, |panes, cx| panes.rearrange(terminal, target, side, window, cx));
            }
            Dragged::Terminal { from, terminal } => {
                if !from.read(cx).contains(terminal) {
                    return;
                }
                if !from.update(cx, |from, cx| from.remove(terminal, window, cx)) {
                    let is_it = |c: &Content| matches!(c, Content::Terminals(p) if p == from);
                    if let Some(content) = self.open.iter().position(is_it) {
                        self.forget(content);
                    }
                }
                terminal.clone()
            }
        };
        panes.update(cx, |panes, cx| panes.place(terminal.clone(), target, side, window, cx));
        self.reveal(&terminal, window, cx);
    }

    fn place_of(&self, terminal: &Entity<TerminalView>, cx: &App) -> Option<Place> {
        let content = self.open.iter().position(
            |c| matches!(c, Content::Terminals(panes) if panes.read(cx).contains(terminal)),
        )?;
        Some(Place { content, terminal: Some(terminal.clone()) })
    }

    fn reveal(
        &mut self,
        terminal: &Entity<TerminalView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(place) = self.place_of(terminal, cx) {
            self.go_to(&place, window, cx);
        }
    }

    /// Takes a terminal out of a split.
    pub(super) fn detach(
        &mut self,
        dragged: &Dragged,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Dragged::Terminal { from, terminal } = dragged else { return };
        if !from.read(cx).is_split() || !from.read(cx).contains(terminal) {
            return;
        }
        from.update(cx, |panes, cx| panes.remove(terminal, window, cx));
        self.add_terminal(terminal.clone(), window, cx);
    }

    /// Goes to the page if it is open already.
    pub(super) fn open_page(
        &mut self,
        page: ServerPage,
        name: String,
        plan: Plan,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(content) = self.find_page(page, &servers::key(&plan)) {
            self.note_use(&plan, cx);
            return self.activate(Some(content), window, cx);
        }
        let view = self.create_page(page, &name, &plan, window, cx);
        self.add_page(page, name, plan, view, window, cx);
    }

    /// The files wait on a page of their own for the user to choose a folder.
    fn upload(
        &mut self,
        name: String,
        plan: Plan,
        files: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = self.create_files(&name, &plan, files, window, cx);
        self.add_page(ServerPage::Files, name, plan, view, window, cx);
    }

    fn add_page(
        &mut self,
        page: ServerPage,
        name: String,
        plan: Plan,
        view: Rc<dyn ServerView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.note_use(&plan, cx);
        let open = OpenPage { page, key: servers::key(&plan), name: name.into(), plan, view };
        self.add(Content::Page(open), window, cx);
    }

    pub(super) fn close_page(&mut self, id: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(place) = self.place_of_page(id) {
            self.close(&place, window, cx);
        }
    }

    pub(super) fn place_of_page(&self, id: EntityId) -> Option<Place> {
        let is_it = |c: &Content| matches!(c, Content::Page(open) if open.view.id() == id);
        let content = self.open.iter().position(is_it)?;
        Some(Place { content, terminal: None })
    }

    fn close_terminal(
        &mut self,
        terminal: &Entity<TerminalView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(place) = self.place_of(terminal, cx) {
            self.close(&place, window, cx);
        }
    }

    /// Asks first if something would be lost.
    pub(super) fn close(&mut self, place: &Place, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Content::Page(open)) = self.open.get(place.content)
            && let Some(loss) = open.view.loss(cx)
        {
            let closing = Closing::Page(open.view.clone());
            self.activate(Some(place.content), window, cx);
            return self.ask_closing(closing, loss, window, cx);
        }
        self.remove(place, window, cx);
    }

    /// Drops the views, which ends their connections.
    pub(super) fn remove(&mut self, place: &Place, window: &mut Window, cx: &mut Context<Self>) {
        let was_shown = self.is_shown(place, cx);
        let next = self.next_to(place, cx);
        match self.open.get(place.content) {
            None => return,
            Some(Content::Terminals(panes)) => {
                let Some(terminal) = &place.terminal else { return };
                let panes = panes.clone();
                if panes.update(cx, |panes, cx| panes.remove(terminal, window, cx)) {
                    if was_shown {
                        self.refocus(window, cx);
                    }
                    return cx.notify();
                }
            }
            Some(Content::Page(open)) => open.view.clone().closed(cx),
        }
        if self.forget(place.content) {
            match next {
                Some(mut next) => {
                    if next.content > place.content {
                        next.content -= 1;
                    }
                    self.go_to(&next, window, cx)
                }
                None => self.go(Page::Start, window, cx),
            }
        }
        cx.notify();
    }

    /// What is shown once this is closed.
    fn next_to(&self, place: &Place, cx: &App) -> Option<Place> {
        let places = self.places(cx);
        let at = places.iter().position(|p| p == place)?;
        places.get(at + 1).or_else(|| places.get(at.checked_sub(1)?)).cloned()
    }

    /// Takes it out of all that is open. Whether it was shown, so that something else has to be.
    fn forget(&mut self, content: usize) -> bool {
        self.open.remove(content);
        let moved = |at: usize| match at.cmp(&content) {
            Ordering::Less => Some(at),
            Ordering::Equal => None,
            Ordering::Greater => Some(at - 1),
        };
        self.came_from = self
            .came_from
            .take()
            .and_then(|from| Some(Origin { content: moved(from.content)?, ..from }));
        let was_shown = self.active == Some(content);
        self.active = self.active.and_then(moved);
        was_shown
    }

    /// Asks first if something would be lost.
    pub(super) fn may_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(loss) = self.open.iter().filter_map(|content| content.loss(cx)).max() else {
            return true;
        };
        self.ask_closing(Closing::Window, loss, window, cx);
        false
    }

    pub(super) fn close_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.active {
            Some(content) => {
                let terminal = self.panes().map(|panes| panes.read(cx).current().clone());
                self.close(&Place { content, terminal }, window, cx)
            }
            None => match &self.page {
                Page::Start => {
                    if self.may_quit(window, cx) {
                        window.remove_window()
                    }
                }
                _ => self.leave_page(window, cx),
            },
        }
    }

    pub(super) fn open_beside(
        &mut self,
        name: String,
        plan: Plan,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panes) = self.panes().cloned() else {
            return self.open_terminal(name, plan, window, cx);
        };
        let terminal = self.terminal(name, plan, window, cx);
        panes.update(cx, |panes, cx| panes.split(Axis::Horizontal, terminal, window, cx));
    }
}
