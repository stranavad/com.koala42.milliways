//! The page of one server's ports, or of all that are or were open.

use gpui::{
    AnyElement, App, ClickEvent, ClipboardItem, Context, Div, Entity, EntityId, EventEmitter,
    FocusHandle, Focusable, FontWeight, KeyDownEvent, SharedString, Stateful, Window, div,
    prelude::*, px,
};

use super::port::Port;
use super::{Ports, Server};
use crate::connection::{Link, LostWords, lost_message};
use crate::core::hosts::{Forward, Host, parse_port};
use crate::login::Login;
use crate::module::{Fact, PageView, Room, ServerState, ServerView, ToolView, in_panel};
use crate::ui::icons::Icon;
use crate::ui::menu::{Item, Menu, MenuEvent, hanging};
use crate::ui::text_field::{Changed, Submitted, TextField};
use crate::ui::theme;
use crate::ui::widgets::{
    Button, MARGIN, MONO, Mark, button, cell, detail, dialog, dialog_page, empty_message,
    error_text, page_body, page_header, popover, quiet, quiet_text, section, switch, table_header,
    table_row, tile,
};
use crate::{servers, tasks};

/// Shares of the width of a table.
const COLUMNS: [f32; 4] = [0.08, 0.34, 0.12, 0.46];

/// Shows [`Ports`]: those of one server, or all that are or were open.
pub struct PortsView {
    focus: FocusHandle,
    ports: Entity<Ports>,
    only: Option<String>,
    /// To choose from on the page of all.
    hosts: Vec<Host>,
    servers: Option<Entity<Menu>>,
    /// Of the page of one server: to search and to add.
    field: Entity<TextField>,
    error: Option<SharedString>,
    /// Rows that were on when the page was opened or since: they stay where they are.
    now: Vec<(String, Forward)>,
    /// The server whose question is being answered on the page of all.
    asking: Option<String>,
    /// The port whose place on this computer is being typed.
    changing: Option<Changing>,
    /// Long enough to say that the server is being asked.
    slow: bool,
}

struct Changing {
    key: String,
    forward: Forward,
    field: Entity<TextField>,
}

pub enum PortsViewEvent {
    /// Show the page of this server.
    Open(Host),
}

impl EventEmitter<PortsViewEvent> for PortsView {}

impl Focusable for PortsView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        if let Some(menu) = &self.servers {
            return menu.focus_handle(cx);
        }
        match self.shown_login(cx) {
            Some(login) => login.focus_handle(cx),
            None if let Some(changing) = &self.changing => changing.field.focus_handle(cx),
            None if self.only.is_some() => self.field.focus_handle(cx),
            None => self.focus.clone(),
        }
    }
}

impl PortsView {
    pub fn new(
        ports: Entity<Ports>,
        only: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let hosts = ports.update(cx, |ports, cx| {
            if only.is_none() {
                ports.list_used(window, cx);
            }
            ports.hosts()
        });
        cx.observe_in(&ports, window, |this, _, window, cx| {
            this.follow(window, cx);
            cx.notify();
        })
        .detach();
        let field = cx.new(|cx| {
            TextField::new("Search, or type a port that is not listed, such as 3000", cx)
        });
        cx.subscribe_in(&field, window, |this, _, _: &Submitted, window, cx| this.add(window, cx))
            .detach();
        cx.subscribe(&field, |this, _, _: &Changed, cx| {
            // The row may not match any more.
            (this.error, this.changing) = (None, None);
            cx.notify();
        })
        .detach();
        tasks::after(tasks::SLOW, cx, |this: &mut Self, cx| {
            this.slow = true;
            cx.notify();
        })
        .detach();
        let mut this = Self {
            focus: cx.focus_handle(),
            ports,
            only,
            hosts,
            servers: None,
            field,
            error: None,
            now: vec![],
            asking: None,
            changing: None,
            slow: false,
        };
        this.note_open(cx);
        this
    }

    fn note_open(&mut self, cx: &Context<Self>) {
        // Those that were off when the page was opened stay below, even once they are on.
        if self.only.is_none() && self.now.is_empty() {
            for server in &self.ports.read(cx).servers {
                for port in server.ports.iter().filter(|port| port.on) {
                    self.now.push((server.key.clone(), port.forward.clone()));
                }
            }
        }
    }

    /// The steps or a question of a login, if they take the place of the ports.
    fn shown_login(&self, cx: &App) -> Option<Entity<Login>> {
        let ports = self.ports.read(cx);
        let key = self.only.as_ref().or(self.asking.as_ref())?;
        let server = ports.server(key)?;
        let login = server.login.read(cx);
        let first = !server.listed && matches!(server.link, Link::Connecting);
        let shown = login.shows_question()
            || login.has_failed() && !server.listed
            || first && login.is_visible() && self.only.is_some();
        shown.then(|| server.login.clone())
    }

    /// Gives the keys to a question that has come up, and back.
    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.only.is_none() {
            let servers = &self.ports.read(cx).servers;
            let asked = servers.iter().find(|s| s.login.read(cx).has_question());
            let asked = asked.map(|s| s.key.clone());
            if self.asking.is_none() || asked.is_some() || self.shown_login(cx).is_none() {
                self.asking = asked;
            }
        }
        let is_listed = |changing: &Changing| {
            let server = self.ports.read(cx).server(&changing.key);
            server.is_some_and(|s| {
                s.ports.iter().any(|p| p.forward.destination() == changing.forward.destination())
            })
        };
        if self.shown_login(cx).is_some() || !self.changing.as_ref().is_none_or(is_listed) {
            self.changing = None;
        }
        let here = self.focus.contains_focused(window, cx);
        let wanted = self.focus_handle(cx);
        if here && self.shown_login(cx).is_some() && !wanted.contains_focused(window, cx) {
            wanted.focus(window, cx);
        }
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.only.clone() else { return };
        let text = self.field.read(cx).text().trim().to_string();
        let Some(forward) = Forward::parse(&text) else {
            self.error = Some(
                "Type a port, such as 3000. For another address or another port here, type \
                 8080:address:80."
                    .into(),
            );
            return cx.notify();
        };
        self.field.update(cx, |field, cx| field.set_text("", cx));
        (self.error, self.changing) = (None, None);
        self.ports.update(cx, |ports, cx| {
            let Some(server) = ports.server_mut(&key) else { return };
            server.ports.add(forward.clone());
            // Without a port for this computer, the one chosen earlier stays.
            if text.starts_with(&format!("{}:", forward.local_port)) {
                ports.set_local(&key, &forward, forward.local_port, cx);
            }
            ports.open(&key, &forward, window, cx)
        });
    }

    /// Lets the user type where a port is on this computer.
    fn change(
        &mut self,
        key: String,
        forward: Forward,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (usual, now) = (forward.remote_port.to_string(), forward.local_port.to_string());
        let field = cx.new(|cx| {
            let mut field = TextField::with_text(usual, now, cx).mono().height(28.);
            field.select_all(cx);
            field
        });
        cx.subscribe_in(&field, window, |this, _, _: &Submitted, window, cx| {
            this.finish_change(window, cx)
        })
        .detach();
        cx.subscribe(&field, |this, field, _: &Changed, cx| {
            field.update(cx, |field, _| field.invalid = false);
            this.error = None;
            cx.notify();
        })
        .detach();
        field.focus_handle(cx).focus(window, cx);
        self.error = None;
        self.changing = Some(Changing { key, forward, field });
        cx.notify();
    }

    fn finish_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Changing { key, forward, field }) = &self.changing else { return };
        let text = field.read(cx).text().trim().to_string();
        // An empty field stands for the same port as on the server.
        let local = if text.is_empty() { Some(forward.remote_port) } else { parse_port(&text) };
        let Some(local) = local else {
            field.update(cx, |field, _| field.invalid = true);
            self.error = Some("Type a number from 1 to 65535.".into());
            return cx.notify();
        };
        self.hosts = self.ports.update(cx, |ports, cx| {
            ports.set_local(key, forward, local, cx);
            ports.hosts()
        });
        self.stop_change(window, cx);
    }

    fn stop_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        (self.changing, self.error) = (None, None);
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn offer_servers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let items = self.hosts.iter().map(|host| {
            Item::new(host.name.clone())
                .mark(Mark::Tile(host.name.clone().into()))
                .about(servers::describe(host, &self.hosts))
        });
        let items: Vec<_> = items.collect();
        let menu = cx.new(|cx| Menu::new(items, window, cx).empty("Add a server first."));
        cx.subscribe_in(&menu, window, |this, _, event, window, cx| {
            this.servers = None;
            this.focus.focus(window, cx);
            if let MenuEvent::Picked(item) = event {
                cx.emit(PortsViewEvent::Open(this.hosts[*item].clone()));
            }
            cx.notify();
        })
        .detach();
        menu.focus_handle(cx).focus(window, cx);
        self.changing = None;
        self.servers = Some(menu);
        cx.notify();
    }
}

/// Drawing.
impl PortsView {
    fn row(&self, server: &Server, port: &Port, last: bool, cx: &Context<Self>) -> AnyElement {
        let (key, forward) = (server.key.clone(), port.forward.clone());
        let toggle = cx.listener(move |this, _: &ClickEvent, window, cx| {
            this.ports.update(cx, |ports, cx| ports.toggle(&key, &forward, window, cx))
        });
        let all = self.only.is_none();
        let about = port.about(server.listed);
        let about = match (all, about.is_empty()) {
            (false, _) => about,
            (true, true) => server.name.to_string(),
            (true, false) => format!("{}, {about}", server.name),
        };
        let [on, what, there, _] = COLUMNS.map(cell);
        let id = row_id("row", server, port);
        table_row(id.clone(), last, None)
            .debug_selector(|| id.to_string())
            .group(id)
            .child(on.child(switch(row_id("switch", server, port), port.on, toggle)))
            .child(
                what.flex()
                    .items_center()
                    .gap(px(10.))
                    .when(all, |d| d.child(tile(&server.name, 22.)))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(port.name()),
                    )
                    .child(detail(about).flex_1().min_w(px(0.)).truncate()),
            )
            .child(there.font_family(MONO).child(port.forward.remote_port.to_string()))
            .child(self.here(server, port, cx))
            .into_any_element()
    }

    /// Where a port is on this computer, and what can be done with it.
    fn here(&self, server: &Server, port: &Port, cx: &Context<Self>) -> Div {
        let here = cell(COLUMNS[3]).flex().items_center().gap(px(2.));
        if let Some(changing) = self.changing.as_ref().filter(|changing| {
            changing.key == server.key
                && changing.forward.destination() == port.forward.destination()
        }) {
            let save = quiet("save-port", Icon::Check, "Save")
                .on_click(cx.listener(|this, _, window, cx| this.finish_change(window, cx)));
            let cancel = quiet("keep-port", Icon::Close, "Cancel")
                .on_click(cx.listener(|this, _, window, cx| this.stop_change(window, cx)));
            return here
                .child(quiet_text("localhost:").flex_none().font_family(MONO))
                .child(div().flex_none().w(px(76.)).mr(px(6.)).child(changing.field.clone()))
                .child(save)
                .child(cancel);
        }
        let change = {
            let (key, forward) = (server.key.clone(), port.forward.clone());
            quiet(row_id("change", server, port), Icon::Edit, "Change").on_click(cx.listener(
                move |this, _, window, cx| this.change(key.clone(), forward.clone(), window, cx),
            ))
        };
        match &port.local {
            Some(Ok(local)) if port.on => {
                let address = format!("localhost:{local}");
                let (copy, open) = (address.clone(), format!("http://{address}"));
                let copy = quiet(row_id("copy", server, port), Icon::Copy, "Copy").on_click(
                    move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy.clone())),
                );
                let open = quiet(row_id("open", server, port), Icon::External, "Open")
                    .on_click(move |_, _, cx| cx.open_url(&open));
                let address = div().flex_none().mr(px(6.)).child(address);
                here.child(address.font_family(MONO).text_color(theme::accent())).child(
                    // What does not fit is left out rather than cut.
                    div()
                        .flex()
                        .flex_1()
                        .flex_wrap()
                        .min_w_0()
                        .h(px(28.))
                        .overflow_hidden()
                        .gap_x(px(2.))
                        .child(copy)
                        .when(port.is_page(), |d| d.child(open))
                        .child(change),
                )
            }
            Some(Err(e)) => {
                let error = error_text(format!("Cannot be opened: {e}")).min_w_0().truncate();
                here.child(error).child(change)
            }
            _ if port.on => here.child(quiet_text(if server.link.is_connected() {
                "Opening ..."
            } else {
                "Connecting ..."
            })),
            _ => {
                let is_saved = !port.found || self.only.is_none();
                let Forward { local_port, remote_port, .. } = port.forward;
                let off = if local_port == remote_port {
                    "Off".to_string()
                } else {
                    format!("Off, will use {local_port}")
                };
                let row = row_id("row", server, port);
                here.child(quiet_text(off).flex_1().min_w_0().truncate())
                    .child(div().invisible().group_hover(row, |d| d.visible()).child(change))
                    .when(is_saved, |d| d.child(self.forget(server, port, cx)))
            }
        }
    }

    fn forget(&self, server: &Server, port: &Port, cx: &Context<Self>) -> Button {
        let (key, forward) = (server.key.clone(), port.forward.clone());
        let id = row_id("forget", server, port);
        quiet(id, Icon::Close, "Forget").on_click(cx.listener(move |this, _, _, cx| {
            this.hosts = this.ports.update(cx, |ports, cx| {
                ports.forget(&key, &forward, cx);
                ports.hosts()
            });
            cx.notify();
        }))
    }

    fn table(
        &self,
        title: &'static str,
        what: &'static str,
        rows: &[(&Server, &Port)],
        cx: &Context<Self>,
    ) -> Option<Div> {
        let last = rows.len().checked_sub(1)?;
        let names = ["On", what, "Port there", "On this computer"].into_iter();
        let header = COLUMNS.into_iter().zip(names).map(|(share, name)| cell(share).child(name));
        let rows = rows.iter().enumerate();
        let rows = rows.map(|(i, (server, port))| self.row(server, port, i == last, cx));
        Some(
            div()
                .flex()
                .flex_none()
                .flex_col()
                .mt(px(20.))
                .child(section(title).mb_1())
                .child(table_header(header))
                .children(rows),
        )
    }

    /// The page of one server.
    fn one(&self, key: &str, cx: &Context<Self>) -> Div {
        let server = self.ports.read(cx).server(key);
        let name = server.map_or("Server".into(), |server| server.name.clone());
        let can_look = server.is_some_and(|s| s.link.is_connected() && !s.finding);
        let look = button("look", "Look again")
            .icon(Icon::Sync)
            .enabled(can_look)
            .on_click(self.find(key, cx))
            .into_any_element();
        let header = page_header(
            format!("{name} ports"),
            "Switch a port on to use it at localhost, as if it ran on this computer. Only you \
             can reach it.",
            [look],
        );
        let page = div().size_full().flex().flex_col().child(header);
        if let Some(login) = self.shown_login(cx) {
            return page.child(div().flex_1().min_h_0().child(login));
        }
        let Some(server) = server else { return page };
        let add = button("add", "Add port")
            .height(36.)
            .on_click(cx.listener(|this, _, window, cx| this.add(window, cx)));
        page.child(
            div()
                .flex()
                .flex_none()
                .gap_2()
                .px(px(MARGIN))
                .child(
                    div()
                        .debug_selector(|| "Search".into())
                        .flex_1()
                        .min_w_0()
                        .child(self.field.clone()),
                )
                .child(add),
        )
        .children(self.error(cx).map(|e| e.px(px(MARGIN)).pt_2()))
        .child(self.ports_of(server, cx))
        .children(self.lost(server, cx))
    }

    /// What matches the text in the field.
    fn ports_of(&self, server: &Server, cx: &Context<Self>) -> Stateful<Div> {
        let query = self.field.read(cx).text().trim().to_lowercase();
        let matching = server.ports.iter().filter(|port| port.matches(&query));
        let (containers, own): (Vec<_>, Vec<_>) = matching
            .map(|port| (server, port))
            .partition(|(_, port)| port.forward.container().is_some());
        let nothing = if !containers.is_empty() || !own.is_empty() {
            None
        } else if server.listed && !query.is_empty() && !server.ports.is_empty() {
            let more = "Press Enter to open the port you typed.";
            Some(empty_message("Nothing listed matches.", more))
        } else if server.listed {
            Some(empty_message("No open ports were found.", "You can still type one."))
        } else {
            self.slow.then(|| quiet_text("Looking for ports ..."))
        };
        page_body("ports")
            .children(nothing.map(|d| d.mt(px(20.))))
            .children(self.table("Containers", "Container", &containers, cx))
            .children(self.table("Listening on the server", "Program", &own, cx))
    }

    /// Asks a server for its ports, connecting first if needed.
    fn find(
        &self,
        key: &str,
        cx: &Context<Self>,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        let key = key.to_string();
        cx.listener(move |this, _, window, cx| {
            this.ports.update(cx, |ports, cx| ports.find(&key, window, cx))
        })
    }

    fn lost(&self, server: &Server, cx: &Context<Self>) -> Option<Div> {
        let Server { key, name, link, .. } = server;
        let words = LostWords {
            lost: format!("Connection to {name} lost. Trying again ...").into(),
            meanwhile: "Open ports keep their numbers and work again once it is back.".into(),
            given_up: format!("Not connected to {name}").into(),
        };
        let id = SharedString::from(format!("again-{key}"));
        lost_message(id, link, words, self.find(key, cx))
    }

    fn error(&self, cx: &App) -> Option<Div> {
        let error = self.error.clone().or_else(|| self.ports.read(cx).error.clone());
        error.map(error_text)
    }

    /// The page of all servers.
    fn all(&self, window: &Window, cx: &Context<Self>) -> Div {
        let servers = &self.ports.read(cx).servers;
        let ports = servers.iter().flat_map(|server| server.ports.iter().map(move |p| (server, p)));
        let (now, before): (Vec<_>, Vec<_>) = ports
            .filter(|(server, port)| port.on || self.is_saved(server, port))
            .partition(|(server, port)| self.was_on(server, port));
        let empty = (now.is_empty() && before.is_empty()).then(|| {
            empty_message(
                "Choose Open a port and a server.",
                "Ports you use are listed here, to switch them on again.",
            )
            .mt(px(20.))
        });
        let lost = servers.iter().filter(|server| server.ports.count() > 0);
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(page_header(
                "Open ports",
                "Everything from your servers that is now available on this computer.",
                [self.open_button(window, cx)],
            ))
            .children(self.error(cx).map(|e| e.px(px(MARGIN))))
            .child(
                page_body("ports")
                    .children(empty)
                    .children(self.table("Open now", "What", &now, cx))
                    .children(self.table("Used before", "What", &before, cx)),
            )
            .children(lost.filter_map(|server| self.lost(server, cx)))
    }

    fn is_saved(&self, server: &Server, port: &Port) -> bool {
        let host = self.hosts.iter().find(|host| host.id == server.key);
        host.is_some_and(|host| {
            host.forwards.iter().any(|f| f.destination() == port.forward.destination())
        })
    }

    /// When the page was opened.
    fn was_on(&self, server: &Server, port: &Port) -> bool {
        self.now.iter().any(|(key, forward)| {
            *key == server.key && forward.destination() == port.forward.destination()
        })
    }

    fn open_button(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let menu = self.servers.as_ref().map(|menu| {
            hanging(popover().w(px(340.)).child(menu.clone()), 38., true, menu, window)
        });
        let open = button("open", "Open a port")
            .icon(Icon::Plus)
            .icon_after(Icon::Down)
            .open(menu.is_some())
            .on_click(cx.listener(|this, _, window, cx| this.offer_servers(window, cx)));
        div().relative().flex_none().child(open).children(menu).into_any_element()
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "escape" && self.changing.is_some() {
            self.stop_change(window, cx);
            cx.stop_propagation();
        } else if event.keystroke.key == "escape" && self.field.focus_handle(cx).is_focused(window)
        {
            self.field.update(cx, |field, cx| field.set_text("", cx));
            self.focus.focus(window, cx);
            cx.stop_propagation();
        }
    }
}

/// Of a part of a row.
fn row_id(part: &str, server: &Server, port: &Port) -> SharedString {
    let (host, number) = port.forward.destination();
    format!("{part}-{}-{host}-{number}", server.key).into()
}

impl Render for PortsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (page, asked) = match &self.only {
            Some(key) => (self.one(key, cx), None),
            // Asked by a port that was switched on here.
            None => (self.all(window, cx), self.shown_login(cx)),
        };
        div()
            .size_full()
            .relative()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .child(page)
            .children(asked.map(|login| dialog(100., dialog_page(login))))
    }
}

impl PageView for Entity<PortsView> {
    fn focus(&self, cx: &App) -> FocusHandle {
        self.focus_handle(cx)
    }

    fn draw(&self, _: Room, _: &mut App) -> AnyElement {
        in_panel(self)
    }
}

impl ToolView for Entity<PortsView> {
    fn left(&self, cx: &mut App) {
        let ports = self.read(cx).ports.clone();
        ports.update(cx, |ports, cx| ports.leave(cx));
    }
}

impl ServerView for Entity<PortsView> {
    fn id(&self) -> EntityId {
        self.entity_id()
    }

    fn state(&self, cx: &App) -> ServerState {
        let view = self.read(cx);
        let (ports, key) = (view.ports.read(cx), view.only.as_deref().unwrap_or_default());
        let count = ports.count(Some(key));
        let fact = if count > 0 { format!("{count} open") } else { String::new() };
        ServerState {
            status: ports.status(key),
            needs_you: ports.needs_you(key, cx),
            fact: Fact::Text(fact.into()),
        }
    }

    fn closed(&self, cx: &mut App) {
        let view = self.read(cx);
        if let Some(key) = view.only.clone() {
            view.ports.clone().update(cx, |ports, cx| ports.close(&key, cx));
        }
    }
}
