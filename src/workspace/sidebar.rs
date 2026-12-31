//! The list of servers with what is open on each, and the tools below it.

use gpui::{
    AnyElement, App, ClickEvent, Context, Div, DragMoveEvent, Entity, FocusHandle, FontWeight,
    KeyDownEvent, MouseButton, SharedString, WeakEntity, Window, div, prelude::*, px,
};

use crate::actions::{Action, Do};
use crate::connection::Status;
use crate::core::hosts::Host;
use crate::core::ssh::Plan;
use crate::module::{Fact, ServerPage, ServerState, Tool};
use crate::servers;
use crate::settings;
use crate::terminal::panes::Dragged;
use crate::ui::icons::{Icon, koala};
use crate::ui::theme;
use crate::ui::widgets::{DETAIL, DragLabel, Mark, Shorten as _, clickable, detail, tile, tooltip};
use crate::workspace::{Content, OpenServer, Page, Place, Workspace};

pub(super) const WIDTH: f32 = 272.;

/// Something open, as one row.
pub(super) struct Session {
    pub(super) place: Place,
    icon: Icon,
    label: SharedString,
    state: ServerState,
    /// What it is when dragged onto a terminal.
    dragged: Option<Dragged>,
}

/// A server with its sessions.
pub(super) struct Entry {
    key: String,
    /// `None` if it is not saved.
    host: Option<Host>,
    name: SharedString,
    about: SharedString,
    plan: Option<Plan>,
    pub(super) sessions: Vec<Session>,
}

impl Entry {
    /// The worst state of what is open, or none.
    fn status(&self) -> Option<Status> {
        let needs_you = self.sessions.iter().any(|session| session.state.needs_you);
        let worst = self.sessions.iter().map(|session| session.state.status).max();
        if needs_you { Some(Status::Waiting) } else { worst }
    }
}

pub(super) struct Group {
    /// `None` for servers without one, which come first.
    name: Option<SharedString>,
    pub(super) entries: Vec<Entry>,
    folded: bool,
    /// Of servers that are not saved. It cannot be folded.
    unsaved: bool,
    count: usize,
}

const UNSAVED: &str = "Not in your list";

/// Draws the list for the window. A view of its own, so that GPUI can keep what it drew.
pub(super) struct Sidebar {
    workspace: WeakEntity<Workspace>,
}

impl Sidebar {
    pub(super) fn new(cx: &mut Context<Workspace>) -> Entity<Self> {
        let workspace = cx.entity();
        cx.new(|cx| {
            cx.observe(&workspace, |_, _, cx| cx.notify()).detach();
            Self { workspace: workspace.downgrade() }
        })
    }
}

impl Render for Sidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list = self.workspace.update(cx, |workspace, cx| workspace.sidebar(window, cx));
        list.unwrap_or_else(|_| div())
    }
}

impl Workspace {
    fn row_focus(&self, key: &str, cx: &App) -> FocusHandle {
        let mut rows = self.rows.borrow_mut();
        let handle = || cx.focus_handle().tab_stop(true).tab_index(0);
        rows.entry(key.into()).or_insert_with(handle).clone()
    }

    /// What is open on a server.
    fn sessions(&self, key: &str, cx: &App) -> Vec<Session> {
        let mut terminals = Vec::new();
        let mut others = Vec::new();
        for (i, content) in self.open.iter().enumerate() {
            match content {
                Content::Terminals(panes) => {
                    let all = panes.read(cx).terminals();
                    let first = all.first().map(|terminal| terminal.read(cx).name());
                    for (n, terminal) in all.iter().enumerate() {
                        let view = terminal.read(cx);
                        if servers::key(view.plan()) != key {
                            continue;
                        }
                        let beside = first.clone().filter(|_| n > 0);
                        let fact = beside.map_or(String::new(), |name| format!("beside {name}"));
                        let state = ServerState {
                            status: view.status(),
                            needs_you: view.needs_you(cx),
                            fact: Fact::Text(fact.into()),
                        };
                        terminals.push(Session {
                            place: Place { content: i, terminal: Some(terminal.clone()) },
                            icon: Icon::Terminal,
                            label: "Terminal".into(),
                            state,
                            dragged: Some(Dragged::Terminal {
                                from: panes.clone(),
                                terminal: terminal.clone(),
                            }),
                        });
                    }
                }
                Content::Page(open) if open.key == key => others.push(Session {
                    place: Place { content: i, terminal: None },
                    icon: open.page.icon(),
                    label: open.page.name().into(),
                    state: open.view.state(cx),
                    dragged: None,
                }),
                Content::Page(_) => {}
            }
        }
        if terminals.len() > 1 {
            for (n, terminal) in terminals.iter_mut().enumerate().skip(1) {
                terminal.label = format!("Terminal {}", n + 1).into();
            }
        }
        terminals.append(&mut others);
        terminals
    }

    /// The whole list as shown, from which also the order of sessions follows.
    pub(super) fn groups(&self, cx: &App) -> Vec<Group> {
        let folded = &settings::get(cx).folded;
        let mut groups: Vec<Group> = Vec::new();
        for host in &self.hosts {
            let name = host.group.clone().map(SharedString::from);
            if groups.last().is_none_or(|group| group.name != name) {
                let folded = name.as_ref().is_some_and(|name| folded.iter().any(|f| f == name));
                groups.push(Group { name, entries: vec![], folded, unsaved: false, count: 0 });
            }
            let Some(group) = groups.last_mut() else { continue };
            group.count += 1;
            let sessions = self.sessions(&host.id, cx);
            // What is open stays in sight.
            if !group.folded || !sessions.is_empty() {
                group.entries.push(Entry {
                    key: host.id.clone(),
                    name: host.name.clone().into(),
                    about: servers::describe(host, &self.hosts).into(),
                    plan: None,
                    host: Some(host.clone()),
                    sessions,
                });
            }
        }
        let mut unsaved = Group {
            name: Some(UNSAVED.into()),
            entries: vec![],
            folded: false,
            unsaved: true,
            count: 0,
        };
        for OpenServer { key, name, plan } in self.open_servers(cx) {
            let is_saved = self.hosts.iter().any(|host| host.id == key);
            if is_saved || unsaved.entries.iter().any(|entry| entry.key == key) {
                continue;
            }
            unsaved.entries.push(Entry {
                host: None,
                name,
                about: servers::describe_plan(&plan).into(),
                plan: Some(plan),
                sessions: self.sessions(&key, cx),
                key,
            });
        }
        if !unsaved.entries.is_empty() {
            groups.push(unsaved);
        }
        groups
    }

    pub(super) fn sidebar(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let groups = self.groups(cx);
        let mut rows: Vec<AnyElement> = Vec::new();
        for (g, group) in groups.iter().enumerate() {
            if let Some(name) = &group.name {
                rows.push(self.group_heading(g, group, name, cx).into_any_element());
            }
            for entry in &group.entries {
                rows.push(self.server_row(entry, window, cx).into_any_element());
                if !entry.sessions.is_empty() {
                    // Also when it was chosen elsewhere, such as in the search.
                    if self.follow.get()
                        && entry.sessions.iter().any(|session| self.is_shown(&session.place, cx))
                    {
                        self.follow.set(false);
                        self.list_scroll.scroll_to_item(rows.len());
                    }
                    let sessions = entry.sessions.iter().enumerate();
                    let sessions: Vec<_> = sessions
                        .map(|(i, session)| self.session_row(&entry.key, i, session, cx))
                        .collect();
                    rows.push(
                        div()
                            .flex()
                            .flex_none()
                            .flex_col()
                            .gap(px(1.))
                            .pl(px(30.))
                            .children(sessions)
                            .into_any_element(),
                    );
                }
            }
        }
        let is_title_bar = cfg!(target_os = "macos");
        let search_tip = format!("Search  {}", Action::Search.keys());
        let top = div().flex_none().h(px(if is_title_bar { 44. } else { 10. }));
        let top = top.on_mouse_down(MouseButton::Left, crate::workspace::move_window);
        let control = |id: &'static str| {
            clickable(id)
                .flex()
                .items_center()
                .h(px(34.))
                .rounded(px(8.))
                .bg(theme::control_dim())
                .hover(|d| d.bg(theme::selected()))
        };
        let head = div()
            .flex()
            .flex_none()
            .gap(px(6.))
            .px(px(10.))
            .pb(px(10.))
            .child(
                control("search")
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .px(px(10.))
                    .text_color(theme::text_soft())
                    .child(Icon::Search.draw(16., theme::text_soft()))
                    .child(div().flex_1().min_w_0().truncate().child("Search, connect"))
                    .when(is_title_bar, |d| {
                        d.child(
                            detail(Action::Search.keys())
                                .flex_none()
                                .text_color(theme::text_soft()),
                        )
                    })
                    .tooltip(tooltip(search_tip))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.act(&Action::Search, window, cx)),
                    ),
            )
            .child(
                control("new")
                    .flex_none()
                    .gap(px(5.))
                    .pl(px(9.))
                    .pr(px(11.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(Icon::Plus.draw(16., theme::text()))
                    .child("New")
                    .on_click(
                        cx.listener(|this, _, window, cx| this.act(&Action::NewServer, window, cx)),
                    ),
            );
        div()
            .flex()
            .flex_none()
            .flex_col()
            .w(px(WIDTH))
            .h_full()
            .bg(theme::window())
            .track_focus(&self.list_focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    _ if event.keystroke.modifiers.modified() => return,
                    "down" => window.focus_next(cx),
                    "up" => window.focus_prev(cx),
                    "escape" => {
                        this.peek = false;
                        this.refocus(window, cx)
                    }
                    _ => return,
                }
                cx.stop_propagation();
                cx.notify();
            }))
            .child(top)
            .child(head)
            .child(
                div()
                    .id("servers")
                    .flex()
                    .flex_1()
                    .flex_col()
                    .min_h_0()
                    .gap(px(2.))
                    .px(px(10.))
                    .pb_2()
                    .overflow_y_scroll()
                    .track_scroll(&self.list_scroll)
                    .children(rows)
                    // Gives a terminal of a split a place of its own.
                    .can_drop(|dragged, _, cx| match dragged.downcast_ref::<Dragged>() {
                        Some(Dragged::Terminal { from, .. }) => from.read(cx).is_split(),
                        _ => false,
                    })
                    .drag_over::<Dragged>(|style, _, _, _| {
                        style.bg(theme::accent_soft()).rounded(px(8.))
                    })
                    .on_drop(cx.listener(|this, dragged: &Dragged, window, cx| {
                        this.detach(dragged, window, cx)
                    })),
            )
            .child(self.tools(cx))
            .child(
                div()
                    .debug_selector(|| "koala42".into())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(10.))
                    .px(px(20.))
                    .pb(px(14.))
                    .child(koala(16.))
                    .child(detail("koala42")),
            )
    }

    fn group_heading(
        &self,
        g: usize,
        group: &Group,
        name: &SharedString,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let row = clickable(("group", g))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .h(px(28.))
            .px(px(10.))
            .rounded(px(6.))
            .when(g > 0, |d| d.mt(px(8.)))
            .child(
                detail(name.clone()).flex_1().min_w_0().truncate().font_weight(FontWeight::MEDIUM),
            );
        if group.unsaved {
            return row;
        }
        let icon = if group.folded { Icon::ChevronRight } else { Icon::Down };
        let name = name.to_string();
        row.when(group.folded, |d| d.child(detail(group.count.to_string()).flex_none()))
            .child(icon.draw(14., theme::text_quiet()))
            .on_click(cx.listener(move |this, _, _, cx| {
                let changed = settings::change(cx, |settings| {
                    let before = settings.folded.len();
                    settings.folded.retain(|folded| *folded != name);
                    if settings.folded.len() == before {
                        settings.folded.push(name.clone());
                    }
                });
                if let Err(e) = changed {
                    this.fail(&e, cx);
                }
            }))
    }

    fn server_row(
        &self,
        entry: &Entry,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let key = entry.key.clone();
        let id = SharedString::from(format!("server-{key}"));
        let show_address = settings::get(cx).show_addresses;
        // Its handle is kept, as the actions appear also while it or one of them has the focus.
        let focus = self.row_focus(&key, cx);
        let focused = focus.contains_focused(window, cx) && window.last_input_was_keyboard();
        let act = |label: &'static str, what: Do| {
            clickable(SharedString::from(format!("{label}-{key}")))
                .rounded(px(3.))
                .child(label)
                .hover(|d| d.text_color(theme::accent()))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.perform(&what, false, window, cx)
                }))
        };
        let actions = match &entry.host {
            Some(_) => {
                let pages = ServerPage::ALL.map(|page| (page.name(), Do::Page(page, key.clone())));
                let edit = ("Edit", Do::Action(Action::Edit(key.clone())));
                pages.into_iter().chain([edit]).map(|(label, what)| act(label, what)).collect()
            }
            None => {
                let plan = entry.plan.clone();
                let add = clickable(SharedString::from(format!("add-{key}")))
                    .child("Add to list")
                    .hover(|d| d.text_color(theme::accent()))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        if let Some(plan) = &plan {
                            this.add_to_list(plan, window, cx)
                        }
                    }));
                vec![add]
            }
        };
        let group = id.clone();
        let actions = div()
            .flex()
            .text_size(px(DETAIL.0))
            .line_height(px(DETAIL.1))
            .gap(px(14.))
            .text_color(theme::text_soft())
            .children(actions)
            // Not `hidden`: GPUI crashes if the pointer comes between layout and painting.
            .when(!focused, |d| d.invisible().group_hover(group.clone(), |d| d.visible()));
        let name = div().font_weight(FontWeight::MEDIUM).shorten().child(entry.name.clone());
        let text = div().relative().flex_1().min_w_0();
        let text = if show_address {
            text.child(name).child(
                div()
                    .relative()
                    .child(
                        detail(entry.about.clone())
                            .truncate()
                            .when(focused, |d| d.invisible())
                            .group_hover(group, |d| d.invisible()),
                    )
                    .child(div().absolute().top_0().left_0().child(actions)),
            )
        } else {
            text.child(name).child(
                div()
                    .absolute()
                    .top(px(1.))
                    .right_0()
                    .pl_2()
                    .child(actions.bg(theme::control_dim()).pl_2()),
            )
        };
        let status = entry.status().map(|status| {
            // A ring in the color of what is around keeps it apart from the tile.
            div()
                .absolute()
                .right(px(-5.))
                .bottom(px(-5.))
                .size(px(12.))
                .rounded_full()
                .border_2()
                .border_color(theme::window())
                .bg(status.color())
        });
        let (label, name) = (entry.name.clone(), entry.name.clone());
        let plan = match &entry.host {
            Some(host) => Plan::for_host(&self.data, &host.id).ok(),
            None => entry.plan.clone(),
        };
        let open = entry.host.as_ref().map(|_| Do::Terminal(key.clone()));
        let first = entry.sessions.first().map(|session| session.place.clone());
        clickable(id.clone())
            .group(id)
            .track_focus(&focus)
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.))
            .h(px(if show_address { 48. } else { 40. }))
            .px(px(10.))
            .rounded(px(8.))
            .when(focused, |d| d.bg(theme::control_dim()))
            .hover(|d| d.bg(theme::control_dim()))
            .child(tile(&entry.name, 30.).children(status))
            .child(text)
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| match (&open, &first) {
                (Some(open), _) => this.perform(open, false, window, cx),
                (None, Some(place)) => this.go_to(place, window, cx),
                (None, None) => {}
            }))
            .when_some(plan, |d, plan| {
                d.on_drag(Dragged::Server { name, plan }, move |_, offset, _, cx| {
                    let (mark, text) = (Mark::Tile(label.clone()), label.clone());
                    cx.new(|_| DragLabel { mark, text, offset })
                })
            })
    }

    fn session_row(
        &self,
        key: &str,
        i: usize,
        session: &Session,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let id = SharedString::from(format!("session-{key}-{i}"));
        let selected = self.is_shown(&session.place, cx);
        let (go, close, over) =
            (session.place.clone(), session.place.clone(), session.place.clone());
        let (fact, is_path) = match session.state.fact.clone() {
            _ if session.state.needs_you => ("needs you".into(), false),
            Fact::Text(text) => (text, false),
            Fact::Path(path) => (path, true),
        };
        let fact = detail(fact)
            .overflow_hidden()
            .whitespace_nowrap()
            // The end of a path says more than its start.
            .map(|d| if is_path { d.text_ellipsis_start() } else { d.text_ellipsis() })
            .when(session.state.needs_you, |d| d.text_color(theme::attention()))
            .group_hover(id.clone(), |d| d.invisible());
        let color = if selected { theme::accent() } else { theme::text_soft() };
        let close = clickable(SharedString::from(format!("close-{key}-{i}")))
            .absolute()
            .right(px(-4.))
            .top(px(-2.))
            .flex()
            .items_center()
            .justify_center()
            .size(px(20.))
            .rounded(px(5.))
            .hover(|d| d.bg(theme::control_hover()))
            .invisible()
            .group_hover(id.clone(), |d| d.visible())
            .tooltip(tooltip("Close"))
            .child(Icon::Close.draw(14., theme::text_soft()))
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.close(&close, window, cx)
            }));
        let middle = session.place.clone();
        let dragged = session.dragged.clone();
        clickable(id.clone())
            .group(id)
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.))
            .h(px(30.))
            .px(px(10.))
            .rounded(px(7.))
            .text_color(if selected { theme::text() } else { theme::text_soft() })
            .when(selected, |d| d.bg(theme::selected()))
            .when(!selected, |d| d.hover(|d| d.bg(theme::control_dim()).text_color(theme::text())))
            .child(session.icon.draw(16., color))
            .child(div().flex_none().child(session.label.clone()))
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_1()
                    .justify_end()
                    .min_w_0()
                    .h(px(16.))
                    .child(fact)
                    .child(close),
            )
            .on_click(cx.listener(move |this, _, window, cx| this.go_to(&go, window, cx)))
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, _, window, cx| this.close(&middle, window, cx)),
            )
            // Shows a terminal under a dragged thing, to drop it there.
            .on_drag_move(cx.listener(move |this, event: &DragMoveEvent<Dragged>, window, cx| {
                let itself = match event.drag(cx) {
                    Dragged::Terminal { terminal, .. } => over.terminal.as_ref() == Some(terminal),
                    Dragged::Server { .. } => false,
                };
                if event.bounds.contains(&event.event.position)
                    && !itself
                    && over.terminal.is_some()
                    && !this.is_shown(&over, cx)
                {
                    this.go_to(&over, window, cx)
                }
            }))
            .when_some(dragged, |d, dragged| {
                d.on_drag(dragged, move |dragged, offset, _, cx| {
                    let text = dragged.name(cx);
                    cx.new(|_| DragLabel { mark: Mark::Tile(text.clone()), text, offset })
                })
            })
    }

    fn tools(&self, cx: &mut Context<Self>) -> Div {
        let shown = match &self.page {
            Page::Tool(tool, _) if self.active.is_none() => Some(*tool),
            _ => None,
        };
        let count = self.ports.read(cx).count(None);
        let row =
            |tool: Tool| {
                let active = shown == Some(tool);
                let color = if active { theme::accent() } else { theme::text_soft() };
                clickable(tool.name())
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .h(px(30.))
                    .px(px(10.))
                    .rounded(px(7.))
                    .text_color(if active { theme::text() } else { theme::text_soft() })
                    .when(active, |d| d.bg(theme::selected()))
                    .when(!active, |d| {
                        d.hover(|d| d.bg(theme::control_dim()).text_color(theme::text()))
                    })
                    .child(tool.icon().draw(16., color))
                    .child(div().flex_1().child(tool.name()))
                    .when(tool == Tool::Ports && count > 0, |d| {
                        d.child(
                            detail(count.to_string())
                                .debug_selector(|| format!("{count} ports"))
                                .flex_none(),
                        )
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.act(&Action::Tool(tool), window, cx)
                    }))
            };
        div().flex().flex_none().flex_col().gap(px(1.)).p(px(10.)).children(Tool::ALL.map(row))
    }
}
