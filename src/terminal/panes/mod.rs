//! Terminals side by side or above each other, not necessarily of the same server.

mod draw;
mod tree;

use std::sync::Arc;

use gpui::{
    Axis, Bounds, Context, Entity, EventEmitter, FocusHandle, Focusable, MouseButton,
    MouseDownEvent, MouseMoveEvent, Pixels, SharedString, Size, Window, prelude::*, px,
};

use crate::actions::Action;
use crate::app::Services;
use crate::connection::Status;
use crate::core::ssh::Plan;
use crate::module::ServerPage;
use crate::terminal::TerminalView;
use crate::ui::icons::Icon;
use crate::ui::menu::{Item, Menu, MenuEvent};
use crate::ui::widgets::Mark;
use crate::ui::words;

/// Panes are not made smaller than this, if there is room.
const SMALLEST: f32 = 180.;

pub use tree::Direction;
use tree::{Area, Divider, Node, WHOLE, neighbor};

/// Something that can be dropped on a terminal.
#[derive(Clone)]
pub enum Dragged {
    Terminal { from: Entity<Panes>, terminal: Entity<TerminalView> },
    Server { name: SharedString, plan: Plan },
}

impl Dragged {
    pub fn name(&self, cx: &gpui::App) -> SharedString {
        match self {
            Self::Terminal { terminal, .. } => terminal.read(cx).name(),
            Self::Server { name, .. } => name.clone(),
        }
    }
}

/// What the buttons in a pane's header ask for, always about the current pane.
pub enum PanesEvent {
    Act(Action),
    /// Upload these.
    Drop(Vec<std::path::PathBuf>),
    /// Open a server beside the current terminal.
    Open {
        name: String,
        plan: Plan,
        axis: Axis,
    },
    Close,
    /// A server cannot be opened.
    Failed(anyhow::Error),
    /// Something was dropped on that side of a terminal.
    Join {
        dragged: Dragged,
        target: Entity<TerminalView>,
        side: Direction,
    },
}

impl EventEmitter<PanesEvent> for Panes {}

fn page_here(page: ServerPage) -> PanesEvent {
    PanesEvent::Act(Action::PageHere(page))
}

/// Hangs from a button in the header of the current pane.
enum Popup {
    Split { axis: Axis, menu: Entity<Menu> },
    Snippets(Entity<Menu>),
    More(Entity<Menu>),
}

/// What a dragged thing would do here.
#[derive(Clone, PartialEq)]
enum Landing {
    /// Open on that side of a terminal.
    Side(Entity<TerminalView>, Direction, SharedString),
    /// Upload files to its server.
    Files(Entity<TerminalView>, usize),
}

struct Dragging {
    divider: Divider,
    /// From the middle of the gap to where it was grabbed, so that it does not jump.
    grabbed: Pixels,
}

pub struct Panes {
    services: Arc<Services>,
    /// Taken only while it is being changed.
    root: Option<Node<Entity<TerminalView>>>,
    current: Entity<TerminalView>,
    dragging: Option<Dragging>,
    bounds: Bounds<Pixels>,
    landing: Option<Landing>,
    popup: Option<Popup>,
    /// The space it will be drawn in, known before layout. Set by the owner.
    pub room: Size<Pixels>,
    /// The window's buttons lie over the first header. Set by the owner.
    pub lead: bool,
}

impl Focusable for Panes {
    fn focus_handle(&self, cx: &gpui::App) -> FocusHandle {
        match &self.popup {
            Some(Popup::Split { menu, .. } | Popup::Snippets(menu) | Popup::More(menu)) => {
                menu.focus_handle(cx)
            }
            None => self.current.focus_handle(cx),
        }
    }
}

impl Panes {
    pub fn new(
        services: Arc<Services>,
        terminal: Entity<TerminalView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::follow(&terminal, window, cx);
        terminal.update(cx, |terminal, cx| terminal.set_dimmed(false, cx));
        Self {
            services,
            root: Some(Node::Leaf(terminal.clone())),
            current: terminal,
            dragging: None,
            bounds: Bounds::default(),
            landing: None,
            popup: None,
            room: Size::default(),
            lead: false,
        }
    }

    fn follow(terminal: &Entity<TerminalView>, window: &mut Window, cx: &mut Context<Self>) {
        let area = terminal.read(cx).area();
        let weak = terminal.downgrade();
        cx.on_focus_in(&area, window, move |this, _, cx| {
            // It may have been moved elsewhere since.
            if let Some(terminal) = weak.upgrade().filter(|t| this.contains(t))
                && this.current != terminal
            {
                this.make_current(terminal, cx);
            }
        })
        .detach();
    }

    pub fn is_split(&self) -> bool {
        matches!(self.root, Some(Node::Split { .. }))
    }

    pub fn contains(&self, terminal: &Entity<TerminalView>) -> bool {
        self.leaves().iter().any(|(leaf, _)| leaf == terminal)
    }

    pub fn current(&self) -> &Entity<TerminalView> {
        &self.current
    }

    pub fn terminals(&self) -> Vec<Entity<TerminalView>> {
        self.leaves().into_iter().map(|(terminal, _)| terminal).collect()
    }

    fn leaves(&self) -> Vec<(Entity<TerminalView>, Area)> {
        let mut leaves = Vec::new();
        if let Some(root) = &self.root {
            root.leaves(WHOLE, &mut leaves);
        }
        leaves
    }

    pub fn split(
        &mut self,
        axis: Axis,
        new: Entity<TerminalView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let side = match axis {
            Axis::Horizontal => Direction::Right,
            Axis::Vertical => Direction::Down,
        };
        self.place(new, &self.current.clone(), side, window, cx);
    }

    /// Adds a terminal on that side of another one.
    pub fn place(
        &mut self,
        terminal: Entity<TerminalView>,
        target: &Entity<TerminalView>,
        side: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        Self::follow(&terminal, window, cx);
        self.insert(target, side, Node::Leaf(terminal.clone()));
        self.focus(terminal, window, cx);
    }

    fn insert(
        &mut self,
        target: &Entity<TerminalView>,
        side: Direction,
        new: Node<Entity<TerminalView>>,
    ) {
        let mut new = Some(new);
        self.root = self.root.take().map(|root| root.insert(target, side, &mut new));
    }

    /// Moves a terminal to another place.
    pub fn rearrange(
        &mut self,
        terminal: &Entity<TerminalView>,
        target: &Entity<TerminalView>,
        side: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if terminal == target || !self.contains(terminal) || !self.contains(target) {
            return;
        }
        self.root = self.root.take().and_then(|root| root.remove(terminal));
        self.insert(target, side, Node::Leaf(terminal.clone()));
        self.focus(terminal.clone(), window, cx);
    }

    /// Takes a terminal out. Returns false if it was the last one.
    pub fn remove(
        &mut self,
        terminal: &Entity<TerminalView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // They would keep the terminal alive.
        (self.landing, self.popup, self.dragging) = (None, None, None);
        let had_focus = terminal.read(cx).has_focus(window, cx);
        self.root = self.root.take().and_then(|root| root.remove(terminal));
        cx.notify();
        let Some((next, _)) = self.leaves().into_iter().next() else { return false };
        if self.current == *terminal {
            self.make_current(next, cx);
            if had_focus {
                self.current.focus_handle(cx).focus(window, cx);
            }
        }
        true
    }

    pub fn move_focus(
        &mut self,
        direction: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(next) = neighbor(&self.leaves(), &self.current, direction) {
            self.focus(next, window, cx);
        }
    }

    pub fn focus(
        &mut self,
        terminal: Entity<TerminalView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.popup = None;
        terminal.focus_handle(cx).focus(window, cx);
        self.make_current(terminal, cx);
    }

    /// The others are dimmed.
    fn make_current(&mut self, terminal: Entity<TerminalView>, cx: &mut Context<Self>) {
        self.current = terminal;
        for terminal in self.terminals() {
            let dimmed = terminal != self.current;
            terminal.update(cx, |terminal, cx| terminal.set_dimmed(dimmed, cx));
        }
        cx.notify();
    }

    pub fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.popup.take().is_some() {
            self.current.focus_handle(cx).focus(window, cx);
            cx.notify();
        }
    }

    /// Whether the header of the current pane has the buttons that menus hang from.
    fn has_tools(&self, cx: &gpui::App) -> bool {
        let current = self.current.read(cx);
        current.status() == Status::Connected || current.is_quick(cx)
    }

    fn show(&mut self, popup: Popup, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_tools(cx) {
            return;
        }
        self.popup = Some(popup);
        self.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Offers this and other servers to open beside the current terminal.
    pub fn offer_split(&mut self, axis: Axis, window: &mut Window, cx: &mut Context<Self>) {
        let (name, plan) = {
            let current = self.current.read(cx);
            (current.name().to_string(), current.plan().clone())
        };
        let (hosts, empty) = match self.services.store.load() {
            Ok(data) => (
                data.visible_hosts(),
                "No such server. Search with an address to connect to a new one.".into(),
            ),
            Err(e) => (vec![], words::error(&e)),
        };
        let mut servers = vec![(name, Some(plan.clone()), String::new())];
        for host in hosts {
            if plan.host_id.as_ref() != Some(&host.id) {
                servers.push((host.name.clone(), None, host.id));
            }
        }
        let items = servers.iter().enumerate().map(|(i, (name, ..))| {
            let label = if i == 0 { format!("{name} again") } else { name.clone() };
            Item::new(label).mark(Mark::Tile(name.clone().into()))
        });
        let items: Vec<_> = items.collect();
        let menu = cx.new(|cx| {
            Menu::new(items, window, cx).searchable("Search a server", window, cx).empty(empty)
        });
        cx.subscribe_in(&menu, window, move |this, _, event, window, cx| {
            let axis = match &this.popup {
                Some(Popup::Split { axis, .. }) => *axis,
                _ => axis,
            };
            this.dismiss(window, cx);
            let MenuEvent::Picked(item) = event else { return };
            let (name, plan, id) = &servers[*item];
            let plan = match plan {
                Some(plan) => Ok(plan.clone()),
                None => this.services.store.load().and_then(|data| Plan::for_host(&data, id)),
            };
            cx.emit(match plan {
                Ok(plan) => PanesEvent::Open { name: name.clone(), plan, axis },
                Err(e) => PanesEvent::Failed(e),
            });
        })
        .detach();
        self.show(Popup::Split { axis, menu }, window, cx);
    }

    pub fn offer_snippets(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (snippets, error) = match self.services.store.load() {
            Ok(data) => (data.visible_snippets(), None),
            Err(e) => (vec![], Some(words::error(&e))),
        };
        // A command of several lines still takes one line here.
        let one_line = |command: &str| command.split_whitespace().collect::<Vec<_>>().join(" ");
        let items = snippets.iter().map(|s| Item::new(s.name.clone()).about(one_line(&s.command)));
        let items: Vec<_> = items.collect();
        let empty = error.unwrap_or_else(|| match items.is_empty() {
            true => "Save commands you type often, to put them at the prompt from here.".into(),
            false => "No match.".into(),
        });
        let menu = cx.new(|cx| {
            Menu::new(items, window, cx)
                .searchable("Search snippets", window, cx)
                .two_lines("Put at prompt ↵")
                .empty(empty)
        });
        cx.subscribe_in(&menu, window, move |this, _, event, window, cx| {
            this.dismiss(window, cx);
            if let MenuEvent::Picked(item) = event {
                let command = &snippets[*item].command;
                this.current.update(cx, |terminal, cx| terminal.insert(command, cx));
            }
        })
        .detach();
        self.show(Popup::Snippets(menu), window, cx);
    }

    pub fn shows_snippets(&self) -> bool {
        matches!(self.popup, Some(Popup::Snippets(_)))
    }

    fn offer_more(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pages = ServerPage::ALL.map(|page| (page.name(), page.icon()));
        let items = pages.into_iter().chain([("Snippets", Icon::Snippets)]);
        let items = items.map(|(label, icon)| Item::new(label).mark(Mark::Icon(icon))).collect();
        let menu = cx.new(|cx| Menu::new(items, window, cx));
        cx.subscribe_in(&menu, window, |this, _, event, window, cx| {
            this.dismiss(window, cx);
            match event {
                MenuEvent::Picked(i) => match ServerPage::ALL.get(*i) {
                    Some(page) => cx.emit(page_here(*page)),
                    None => this.offer_snippets(window, cx),
                },
                MenuEvent::Dismissed => {}
            }
        })
        .detach();
        self.show(Popup::More(menu), window, cx);
    }

    fn drag(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(Dragging { divider, grabbed }) = &self.dragging else { return };
        cx.notify();
        if event.pressed_button != Some(MouseButton::Left) {
            self.dragging = None;
            return;
        }
        let area = divider.area;
        let at = event.position - self.bounds.origin;
        let (at, whole, start, share) = match divider.axis {
            Axis::Horizontal => (at.x, self.bounds.size.width, area.x, area.w),
            Axis::Vertical => (at.y, self.bounds.size.height, area.y, area.h),
        };
        let ratio = ((at - *grabbed) / whole - start) / share;
        let smallest = (px(SMALLEST) / (whole * share)).min(0.5);
        let ratio = ratio.clamp(smallest, 1. - smallest);
        if let Some(root) = &mut self.root {
            root.set_ratio(&divider.path, ratio);
        }
    }

    fn grab(&mut self, divider: Divider, event: &MouseDownEvent, cx: &mut Context<Self>) {
        cx.notify();
        if event.click_count == 2 {
            if let Some(root) = &mut self.root {
                root.set_ratio(&divider.path, 0.5);
            }
            return;
        }
        let Divider { axis, ratio, area, .. } = divider;
        let at = event.position - self.bounds.origin;
        let grabbed = match axis {
            Axis::Horizontal => at.x - self.bounds.size.width * (area.x + area.w * ratio),
            Axis::Vertical => at.y - self.bounds.size.height * (area.y + area.h * ratio),
        };
        self.dragging = Some(Dragging { divider, grabbed });
    }
}
